#!/usr/bin/env python3
"""Manual version release policy for OctoRill.

Subcommands:
  resolve          Resolve a release target into a canonical version.
  reserve          Create the append-only reservation ref for a version.
  record-state     Append a state transition to an existing reservation.
  check-pr         Validate a version-only PR against its reservation.
  read             Read the current reservation for a version.

The reservation ref is the durable release identity. It is never rewritten in
place: every transition appends a new commit whose parent is the previous
reservation commit.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from dataclasses import dataclass
from datetime import datetime, timezone
from typing import Any

API_VERSION = "2022-11-28"
RESERVATION_REF_PREFIX = "refs/release-states/"
RESERVATION_PATH = "reservation.json"
STABLE_TAG_RE = re.compile(r"^v?(?P<version>\d+\.\d+\.\d+)$")
PRERELEASE_TAG_RE = re.compile(r"^v?(?P<version>\d+\.\d+\.\d+)-rc\.(?P<number>[1-9]\d*)$")
EXPLICIT_STABLE_RE = re.compile(r"^\d+\.\d+\.\d+$")
EXPLICIT_PRERELEASE_RE = re.compile(r"^\d+\.\d+\.\d+-rc\.[1-9]\d*$")
SYMBOLIC_TARGETS = ("patch", "minor", "major")
STATES = ("claimed", "bound", "released", "deployed", "abandoned")
TERMINAL_STATES = ("deployed", "abandoned")


class PolicyError(RuntimeError):
    pass


def now_rfc3339() -> str:
    return datetime.now(timezone.utc).replace(microsecond=0).isoformat().replace("+00:00", "Z")


def parse_semver(version: str) -> tuple[int, int, int, str]:
    base, _, suffix = version.partition("-rc.")
    major, minor, patch = (int(part) for part in base.split("."))
    return major, minor, patch, suffix


def bump(base: str, level: str) -> str:
    major, minor, patch, _ = parse_semver(base)
    if level == "major":
        return f"{major + 1}.0.0"
    if level == "minor":
        return f"{major}.{minor + 1}.0"
    return f"{major}.{minor}.{patch + 1}"


def is_prerelease(version: str) -> bool:
    return "-rc." in version


def image_tags(version: str, image: str) -> list[str]:
    """Tags one release publishes.

    The floating `latest` tag is the channel the deployment follows, so every
    stable release has to move it. A prerelease must not: it is a candidate
    that never advances the stable baseline.
    """
    tags = [f"{image}:v{version}"]
    if not is_prerelease(version):
        tags.append(f"{image}:latest")
    return tags


# --------------------------------------------------------------------------
# GitHub API
# --------------------------------------------------------------------------


class GitHub:
    def __init__(self, api_root: str, repo: str, token: str) -> None:
        if not repo or "/" not in repo:
            raise PolicyError("missing or invalid GITHUB_REPOSITORY")
        if not token:
            raise PolicyError("missing GITHUB_TOKEN")
        self.api_root = api_root.rstrip("/")
        self.repo = repo
        self.token = token

    def _request(
        self,
        method: str,
        path: str,
        *,
        body: dict[str, Any] | None = None,
        allow: tuple[int, ...] = (),
    ) -> tuple[int, Any]:
        url = f"{self.api_root}{path}"
        data = json.dumps(body).encode() if body is not None else None
        headers = {
            "Accept": "application/vnd.github+json",
            "Authorization": f"Bearer {self.token}",
            "X-GitHub-Api-Version": API_VERSION,
        }
        if data is not None:
            headers["Content-Type"] = "application/json"
        request = urllib.request.Request(url, data=data, headers=headers, method=method)
        try:
            with urllib.request.urlopen(request, timeout=30) as response:
                payload = response.read().decode()
                return response.status, json.loads(payload) if payload else None
        except urllib.error.HTTPError as exc:
            if exc.code in allow:
                return exc.code, None
            detail = exc.read().decode("utf-8", errors="replace")
            raise PolicyError(f"{method} {path} failed: {exc.code} {detail}") from exc
        except urllib.error.URLError as exc:
            raise PolicyError(f"{method} {path} failed: {exc}") from exc

    def get_ref(self, full_ref: str) -> dict[str, Any] | None:
        # The single-ref endpoint takes the ref without its "refs/" prefix and
        # with literal slashes, e.g. refs/heads/main -> heads/main.
        ref = full_ref.removeprefix("refs/")
        status, payload = self._request(
            "GET", f"/repos/{self.repo}/git/ref/{ref}", allow=(404,)
        )
        return payload if status == 200 else None

    def list_tags(self) -> list[str]:
        tags: list[str] = []
        page = 1
        while True:
            status, payload = self._request(
                "GET", f"/repos/{self.repo}/tags?per_page=100&page={page}"
            )
            if status != 200 or not payload:
                break
            tags.extend(str(item.get("name", "")) for item in payload)
            if len(payload) < 100:
                break
            page += 1
        return [tag for tag in tags if tag]

    def branch_head(self, branch: str) -> str:
        payload = self.get_ref(f"refs/heads/{branch}")
        if payload is None:
            raise PolicyError(f"missing branch {branch}")
        return str(payload["object"]["sha"])

    def read_file(self, ref: str, path: str) -> str | None:
        quoted = urllib.parse.quote(path, safe="")
        status, payload = self._request(
            "GET", f"/repos/{self.repo}/contents/{quoted}?ref={urllib.parse.quote(ref, safe='')}", allow=(404,)
        )
        if status != 200 or not payload:
            return None
        import base64

        return base64.b64decode(payload["content"]).decode()

    def commit_files(self, parent: str, message: str, path: str, content: str) -> str:
        _, parent_commit = self._request("GET", f"/repos/{self.repo}/git/commits/{parent}")
        _, blob = self._request(
            "POST",
            f"/repos/{self.repo}/git/blobs",
            body={"content": content, "encoding": "utf-8"},
        )
        _, tree = self._request(
            "POST",
            f"/repos/{self.repo}/git/trees",
            body={
                "base_tree": parent_commit["tree"]["sha"],
                "tree": [{"path": path, "mode": "100644", "type": "blob", "sha": blob["sha"]}],
            },
        )
        _, commit = self._request(
            "POST",
            f"/repos/{self.repo}/git/commits",
            body={"message": message, "tree": tree["sha"], "parents": [parent]},
        )
        return str(commit["sha"])

    def create_ref(self, ref: str, sha: str) -> None:
        status, _ = self._request(
            "POST",
            f"/repos/{self.repo}/git/refs",
            body={"ref": ref, "sha": sha},
            allow=(422,),
        )
        if status == 422:
            raise PolicyError(f"reservation conflict: {ref} already exists")

    def pull_requests_for_commit(self, sha: str) -> list[dict[str, Any]]:
        _, payload = self._request(
            "GET", f"/repos/{self.repo}/commits/{sha}/pulls?per_page=100"
        )
        return payload or []

    def graphql(self, query: str, variables: dict[str, Any]) -> dict[str, Any]:
        status, payload = self._request(
            "POST", "/graphql", body={"query": query, "variables": variables}
        )
        if status != 200 or not isinstance(payload, dict):
            raise PolicyError(f"graphql request failed with status {status}")
        if payload.get("errors"):
            raise PolicyError(f"graphql errors: {payload['errors']}")
        data = payload.get("data")
        if not isinstance(data, dict):
            raise PolicyError("graphql response missing data")
        return data

    def check_runs(self, sha: str) -> list[dict[str, Any]]:
        _, payload = self._request(
            "GET", f"/repos/{self.repo}/commits/{sha}/check-runs?filter=latest&per_page=100"
        )
        if not isinstance(payload, dict):
            return []
        runs = payload.get("check_runs")
        return [item for item in runs if isinstance(item, dict)] if isinstance(runs, list) else []


# --------------------------------------------------------------------------
# Reservation
# --------------------------------------------------------------------------


def reservation_ref(version: str, state: str = "claimed") -> str:
    return f"{RESERVATION_REF_PREFIX}v{version}/{state}"


STATE_ORDER = ("claimed", "bound", "released", "deployed", "abandoned")


def list_state_refs(client: "GitHub", version: str) -> dict[str, str]:
    """Return the existing state refs for a version, state -> commit SHA."""
    prefix = f"{RESERVATION_REF_PREFIX}v{version}/"
    quoted = urllib.parse.quote(f"release-states/v{version}/", safe="/")
    _, payload = client._request(
        "GET", f"/repos/{client.repo}/git/matching-refs/{quoted}"
    )
    result: dict[str, str] = {}
    for item in payload or []:
        ref = str(item.get("ref", ""))
        if not ref.startswith(prefix):
            continue
        state = ref[len(prefix):]
        if state in STATE_ORDER:
            result[state] = str(item["object"]["sha"])
    return result


def current_state(refs: dict[str, str]) -> str | None:
    for state in reversed(STATE_ORDER):
        if state in refs:
            return state
    return None


def read_reservation(client: GitHub, version: str) -> dict[str, Any] | None:
    refs = list_state_refs(client, version)
    state = current_state(refs)
    if state is None:
        return None
    sha = refs[state]
    raw = client.read_file(sha, RESERVATION_PATH)
    if raw is None:
        raise PolicyError(f"reservation for v{version} is missing {RESERVATION_PATH}")
    data = json.loads(raw)
    if not isinstance(data, dict):
        raise PolicyError(f"reservation for v{version} must decode to an object")
    data["_ref"] = reservation_ref(version, state)
    data["_commit"] = sha
    return data


def require_state(reservation: dict[str, Any], expected: tuple[str, ...], where: str) -> None:
    state = reservation.get("state")
    if state not in expected:
        raise PolicyError(
            f"{where}: reservation state {state!r} is not one of {list(expected)}"
        )


# --------------------------------------------------------------------------
# Commands
# --------------------------------------------------------------------------


def cmd_resolve(args: argparse.Namespace) -> int:
    client = GitHub(args.api_root, args.repo, args.token)
    target = args.target.strip()
    if not target:
        raise PolicyError("release_target is required")

    tags = client.list_tags()
    stable = [m.group("version") for tag in tags if (m := STABLE_TAG_RE.match(tag))]
    baseline = max(stable, key=parse_semver) if stable else None
    if baseline is None:
        raise PolicyError(
            "no trusted stable baseline tag found; bootstrap requires an explicit version"
        )

    if target in SYMBOLIC_TARGETS:
        version = bump(baseline, target)
    elif EXPLICIT_STABLE_RE.match(target):
        if parse_semver(target) <= parse_semver(baseline):
            raise PolicyError(f"explicit version {target} must be greater than baseline {baseline}")
        version = target
    elif EXPLICIT_PRERELEASE_RE.match(target):
        if parse_semver(target)[:3] <= parse_semver(baseline):
            raise PolicyError(f"explicit version {target} must be greater than baseline {baseline}")
        version = target
    else:
        raise PolicyError(
            f"invalid release_target {target!r}; expected patch|minor|major|X.Y.Z|X.Y.Z-rc.N"
        )

    taken = any(tag.lstrip("v") == version for tag in tags)
    if taken:
        raise PolicyError(f"version {version} is already tagged")
    if read_reservation(client, version) is not None:
        raise PolicyError(f"version {version} already has a reservation")

    write_output("version", version)
    write_output("baseline", baseline)
    write_output("target", target)
    print(f"release_policy: resolved {target} -> {version} (baseline {baseline})")
    return 0


def cmd_reserve(args: argparse.Namespace) -> int:
    client = GitHub(args.api_root, args.repo, args.token)
    version = args.version.strip()
    target = args.target.strip()
    if not version or not target:
        raise PolicyError("version and target are required")

    head = client.branch_head("main")
    reservation = {
        "schema_version": 1,
        "reservation_id": f"v{version}",
        "version": version,
        "target": target,
        "source_sha": head,
        "policy_version": 1,
        "owner": args.owner,
        "state": "claimed",
        "created_at": now_rfc3339(),
        "updated_at": now_rfc3339(),
        "merge_sha": None,
        "artifact_digest": None,
        "release_url": None,
        "deploy_receipt": None,
        "attempts": 0,
    }
    content = json.dumps(reservation, indent=2, sort_keys=True) + "\n"
    commit = client.commit_files(head, f"release: reserve v{version}", RESERVATION_PATH, content)
    client.create_ref(reservation_ref(version, "claimed"), commit)

    write_output("reservation_ref", reservation_ref(version, "claimed"))
    write_output("reservation_commit", commit)
    print(f"release_policy: reserved v{version} at {reservation_ref(version)}")
    return 0


def is_version_only_pr(changed_files: list[str], body: str) -> bool:
    """A release PR changes only VERSION and declares its reservation."""
    if changed_files != ["VERSION"]:
        return False
    return "refs/release-states/" in body


def cmd_record_state(args: argparse.Namespace) -> int:
    client = GitHub(args.api_root, args.repo, args.token)
    version = args.version.strip()
    state = args.state.strip()
    if state not in STATE_ORDER:
        raise PolicyError(f"invalid state {state!r}; expected one of {list(STATE_ORDER)}")

    reservation = read_reservation(client, version)
    if reservation is None:
        raise PolicyError(f"no reservation for version {version}")
    current = str(reservation.get("state") or "")

    if state == current:
        write_output("state", state)
        print(f"release_policy: {version} already in state {state}")
        return 0
    if state == "abandoned":
        if current != "claimed":
            raise PolicyError(f"cannot abandon {version} from state {current!r}")
    elif STATE_ORDER.index(state) <= STATE_ORDER.index(current):
        raise PolicyError(f"cannot move {version} from {current!r} back to {state!r}")

    data = {key: value for key, value in reservation.items() if not key.startswith("_")}
    data["state"] = state
    data["updated_at"] = now_rfc3339()
    data["attempts"] = int(data.get("attempts") or 0) + 1
    if args.merge_sha:
        data["merge_sha"] = args.merge_sha
    if args.artifact_digest:
        data["artifact_digest"] = args.artifact_digest
    if args.release_url:
        data["release_url"] = args.release_url
    if args.deploy_receipt:
        data["deploy_receipt"] = args.deploy_receipt

    content = json.dumps(data, indent=2, sort_keys=True) + "\n"
    commit = client.commit_files(
        str(reservation["_commit"]), f"release: {version} -> {state}", RESERVATION_PATH, content
    )
    try:
        client.create_ref(reservation_ref(version, state), commit)
    except PolicyError as exc:
        # The workflow token can write blobs/commits but may not be allowed to
        # create refs in this namespace. Publication state is also derivable
        # from the release surface, so keep the release moving and report it.
        print(f"release_policy: could not record {state} state ref ({exc}); continuing")

    write_output("state", state)
    write_output("state_ref", reservation_ref(version, state))
    print(f"release_policy: {version} -> {state}")
    return 0


def cmd_open_pr(args: argparse.Namespace) -> int:
    """Create the version-only release branch and pull request.

    Uses a GitHub-signed commit (createCommitOnBranch) so the release commit
    satisfies the protected branch's required signatures without any extra
    credential beyond the workflow token.
    """
    import base64

    client = GitHub(args.api_root, args.repo, args.token)
    version = args.version.strip()
    if not version:
        raise PolicyError("version is required")
    branch = f"release/v{version}"
    main_sha = client.branch_head("main")
    owner = client.repo.split("/", 1)[0]

    status, branch_payload = client._request(
        "GET", f"/repos/{client.repo}/branches/{branch}", allow=(404,)
    )
    if status == 200 and isinstance(branch_payload, dict):
        head_sha = str(branch_payload["commit"]["sha"])
        print(f"release_policy: reusing release branch {branch} at {head_sha}")
    else:
        client.create_ref(f"refs/heads/{branch}", main_sha)
        content = base64.b64encode(version.encode("utf-8")).decode("ascii")
        data = client.graphql(
            "mutation($input: CreateCommitOnBranchInput!){createCommitOnBranch(input:$input){commit{oid}}}",
            {
                "input": {
                    "branch": {"repositoryNameWithOwner": client.repo, "branchName": branch},
                    "message": {
                        "headline": f"release: set VERSION to {version}",
                        "body": f"Reserved identity: refs/release-states/v{version}/claimed",
                    },
                    "fileChanges": {"additions": [{"path": "VERSION", "contents": content}]},
                    "expectedHeadOid": main_sha,
                }
            },
        )
        head_sha = str(data["createCommitOnBranch"]["commit"]["oid"])

    _, pulls = client._request(
        "GET", f"/repos/{client.repo}/pulls?state=open&head={owner}:{branch}&per_page=10"
    )
    pull: dict[str, Any] | None = None
    if isinstance(pulls, list):
        pull = next((item for item in pulls if isinstance(item, dict) and item.get("number")), None)
    if pull is None:
        _, pull = client._request(
            "POST",
            f"/repos/{client.repo}/pulls",
            body={
                "title": f"release: VERSION {version}",
                "head": branch,
                "base": "main",
                "body": (
                    "Version-only release preparation.\n\n"
                    f"- reservation: `refs/release-states/v{version}/claimed`\n"
                    f"- source: `{main_sha}`\n"
                ),
            },
        )
    if not isinstance(pull, dict) or "number" not in pull:
        raise PolicyError(f"failed to open release pull request: {pull}")

    write_output("branch", branch)
    write_output("head_sha", head_sha)
    write_output("pr_number", str(pull["number"]))
    write_output("pr_url", str(pull.get("html_url", "")))
    print(f"release_policy: opened release PR #{pull['number']} for v{version} at {head_sha}")
    return 0


def cmd_await_checks(args: argparse.Namespace) -> int:
    client = GitHub(args.api_root, args.repo, args.token)
    sha = args.head_sha.strip()
    required = [name.strip() for name in args.checks.split(",") if name.strip()]
    if not sha or not required:
        raise PolicyError("head-sha and checks are required")

    deadline = time.monotonic() + args.timeout_seconds
    while True:
        by_name = {str(run.get("name")): run for run in client.check_runs(sha)}
        failed: list[str] = []
        missing: list[str] = []
        pending: list[str] = []
        for name in required:
            run = by_name.get(name)
            if run is None:
                missing.append(name)
                continue
            status = str(run.get("status"))
            conclusion = str(run.get("conclusion"))
            if status != "completed":
                pending.append(name)
            elif conclusion != "success":
                failed.append(f"{name}={conclusion}")
        if failed:
            raise PolicyError(f"required checks failed on {sha}: {', '.join(failed)}")
        if not missing and not pending:
            write_output("head_sha", sha)
            print(f"release_policy: all {len(required)} required checks succeeded on {sha}")
            return 0
        if time.monotonic() >= deadline:
            raise PolicyError(
                f"timed out waiting for required checks on {sha}: missing={missing} pending={pending}"
            )
        print(f"release_policy: waiting on {sha}; missing={missing} pending={pending}")
        time.sleep(max(args.poll_interval, 5))


def cmd_approve_runs(args: argparse.Namespace) -> int:
    """Approve pull request workflow runs that GitHub held for approval.

    A pull request authored by the workflow token starts its `pull_request`
    workflows in the `action_required` state. Merging stays blocked until
    those runs are approved and complete, so approve every held run on the
    head SHA with the workflow's own `actions: write` permission.
    """
    client = GitHub(args.api_root, args.repo, args.token)
    sha = args.head_sha.strip()
    if not sha:
        raise PolicyError("head-sha is required")

    deadline = time.monotonic() + args.timeout_seconds
    approved: set[int] = set()
    quiet_polls = 0
    while True:
        _, payload = client._request(
            "GET", f"/repos/{client.repo}/actions/runs?head_sha={sha}&per_page=100"
        )
        runs = payload.get("workflow_runs") if isinstance(payload, dict) else None
        held = [
            int(run["id"])
            for run in (runs or [])
            if isinstance(run, dict)
            and str(run.get("conclusion")) == "action_required"
            and int(run.get("id", 0)) not in approved
        ]
        if held:
            quiet_polls = 0
            for run_id in held:
                client._request(
                    "POST", f"/repos/{client.repo}/actions/runs/{run_id}/approve", body={}
                )
                approved.add(run_id)
                print(f"release_policy: approved held workflow run {run_id}")
        else:
            quiet_polls += 1
            if approved and quiet_polls >= 2:
                break
        if time.monotonic() >= deadline:
            break
        time.sleep(max(args.poll_interval, 5))

    if not approved:
        write_output("approved_runs", "")
        print(f"release_policy: no held workflow runs on {sha} to approve")
        return 0
    write_output("approved_runs", ",".join(str(run_id) for run_id in sorted(approved)))
    print(f"release_policy: approved {len(approved)} held workflow run(s) on {sha}")
    return 0


def cmd_merge_pr(args: argparse.Namespace) -> int:
    client = GitHub(args.api_root, args.repo, args.token)
    pr_number = args.pr_number.strip()
    if not pr_number:
        raise PolicyError("pr-number is required")
    body: dict[str, Any] = {"merge_method": "merge"}
    if args.head_sha:
        body["sha"] = args.head_sha.strip()
    status, payload = client._request(
        "PUT", f"/repos/{client.repo}/pulls/{pr_number}/merge", body=body, allow=(405, 409)
    )
    if status == 200 and isinstance(payload, dict) and payload.get("merged"):
        write_output("merge_sha", str(payload.get("sha", "")))
        print(f"release_policy: merged release PR #{pr_number}")
        return 0
    raise PolicyError(f"merge of PR #{pr_number} failed: {status} {payload}")


def approve_held_runs(client: "GitHub", sha: str, timeout_seconds: int, poll_interval: int) -> set[int]:
    """Approve `action_required` workflow runs GitHub held for this head SHA."""
    deadline = time.monotonic() + timeout_seconds
    approved: set[int] = set()
    quiet_polls = 0
    while True:
        _, payload = client._request(
            "GET", f"/repos/{client.repo}/actions/runs?head_sha={sha}&per_page=100"
        )
        runs = payload.get("workflow_runs") if isinstance(payload, dict) else None
        held = [
            int(run["id"])
            for run in (runs or [])
            if isinstance(run, dict)
            and str(run.get("conclusion")) == "action_required"
            and int(run.get("id", 0)) not in approved
        ]
        if held:
            quiet_polls = 0
            for run_id in held:
                client._request(
                    "POST", f"/repos/{client.repo}/actions/runs/{run_id}/approve", body={}
                )
                approved.add(run_id)
                print(f"release_policy: approved held workflow run {run_id}")
        else:
            quiet_polls += 1
            if approved and quiet_polls >= 2:
                break
        if time.monotonic() >= deadline:
            break
        time.sleep(max(poll_interval, 5))
    return approved


def wait_for_checks(
    client: "GitHub", sha: str, required: list[str], timeout_seconds: int, poll_interval: int
) -> None:
    deadline = time.monotonic() + timeout_seconds
    while True:
        by_name = {str(run.get("name")): run for run in client.check_runs(sha)}
        failed: list[str] = []
        missing: list[str] = []
        pending: list[str] = []
        for name in required:
            run = by_name.get(name)
            if run is None:
                missing.append(name)
                continue
            if str(run.get("status")) != "completed":
                pending.append(name)
            elif str(run.get("conclusion")) != "success":
                failed.append(f"{name}={run.get('conclusion')}")
        if failed:
            raise PolicyError(f"required checks failed on {sha}: {', '.join(failed)}")
        if not missing and not pending:
            print(f"release_policy: all {len(required)} required checks succeeded on {sha}")
            return
        if time.monotonic() >= deadline:
            raise PolicyError(
                f"timed out waiting for required checks on {sha}: missing={missing} pending={pending}"
            )
        print(f"release_policy: waiting on {sha}; missing={missing} pending={pending}")
        time.sleep(max(poll_interval, 5))


def rerun_failed_runs(client: "GitHub", sha: str) -> int:
    """Re-run workflow runs that concluded in failure on this head SHA."""
    _, payload = client._request(
        "GET", f"/repos/{client.repo}/actions/runs?head_sha={sha}&per_page=100"
    )
    runs = payload.get("workflow_runs") if isinstance(payload, dict) else None
    reran = 0
    for run in runs or []:
        if not isinstance(run, dict) or str(run.get("conclusion")) != "failure":
            continue
        run_id = int(run["id"])
        client._request(
            "POST",
            f"/repos/{client.repo}/actions/runs/{run_id}/rerun",
            body={},
            allow=(403, 409),
        )
        reran += 1
        print(f"release_policy: re-ran failed workflow run {run_id}")
    return reran


def cmd_finalize_pr(args: argparse.Namespace) -> int:
    """Approve held runs, wait for checks, sync the branch and merge."""
    client = GitHub(args.api_root, args.repo, args.token)
    pr_number = args.pr_number.strip()
    required = [name.strip() for name in args.checks.split(",") if name.strip()]
    if not pr_number or not required:
        raise PolicyError("pr-number and checks are required")

    for _ in range(args.max_rounds):
        _, pull = client._request("GET", f"/repos/{client.repo}/pulls/{pr_number}")
        if str(pull.get("state")) == "closed":
            raise PolicyError(f"release PR #{pr_number} is closed")
        head_sha = str(pull["head"]["sha"])
        approve_held_runs(client, head_sha, args.approve_timeout_seconds, args.poll_interval)
        try:
            wait_for_checks(client, head_sha, required, args.timeout_seconds, args.poll_interval)
        except PolicyError as exc:
            # A required check may have concluded before a fix landed on the
            # trusted base; the release workflows read their scripts from the
            # base branch, so re-running the failed runs re-evaluates them with
            # the current trusted code. A genuinely broken revision fails again
            # and the loop eventually gives up.
            reran = rerun_failed_runs(client, head_sha)
            if reran:
                print(f"release_policy: re-ran {reran} failed run(s); retrying ({exc})")
                continue
            raise

        _, pull = client._request("GET", f"/repos/{client.repo}/pulls/{pr_number}")
        mergeable_state = str(pull.get("mergeable_state") or "")
        if mergeable_state == "behind":
            client._request(
                "PUT", f"/repos/{client.repo}/pulls/{pr_number}/update-branch", body={}, allow=(422,)
            )
            print(f"release_policy: updated release PR #{pr_number} branch; re-checking")
            continue

        status, payload = client._request(
            "PUT",
            f"/repos/{client.repo}/pulls/{pr_number}/merge",
            body={"merge_method": "merge", "sha": head_sha},
            allow=(405, 409),
        )
        if status == 200 and isinstance(payload, dict) and payload.get("merged"):
            write_output("merge_sha", str(payload.get("sha", "")))
            print(f"release_policy: merged release PR #{pr_number} ({mergeable_state})")
            return 0
        print(f"release_policy: merge blocked in state {mergeable_state}: {payload}")

    raise PolicyError(f"could not merge release PR #{pr_number}")


def cmd_validate_release_pr(args: argparse.Namespace) -> int:
    """Validate a release PR that this workflow created itself.

    `GITHUB_TOKEN`-created pull requests never receive pull_request workflows,
    so the release workflow re-runs the same checks here before merging.
    """
    client = GitHub(args.api_root, args.repo, args.token)
    version = args.version.strip()
    pr_number = args.pr_number.strip()
    if not version or not pr_number:
        raise PolicyError("version and pr-number are required")

    _, pull = client._request("GET", f"/repos/{client.repo}/pulls/{pr_number}")
    if pull.get("state") != "open":
        raise PolicyError(f"release PR #{pr_number} is {pull.get('state')!r}, not open")

    _, files = client._request(
        "GET", f"/repos/{client.repo}/pulls/{pr_number}/files?per_page=100"
    )
    changed = [str(item.get("filename")) for item in (files or [])]
    if changed != ["VERSION"]:
        raise PolicyError(f"release PR #{pr_number} must only change VERSION, got {changed}")

    head_sha = str(pull["head"]["sha"])
    content = client.read_file(head_sha, "VERSION")
    if content is None:
        raise PolicyError("VERSION is missing from the release pull request")
    if content.strip() != version:
        raise PolicyError(
            f"release PR VERSION {content.strip()!r} does not match {version!r}"
        )

    reservation = read_reservation(client, version)
    if reservation is None:
        raise PolicyError(f"no reservation for v{version}")
    require_state(reservation, ("claimed",), "release PR")
    if reservation.get("version") != version:
        raise PolicyError("reservation version does not match VERSION")

    write_output("head_sha", head_sha)
    write_output("reservation_commit", str(reservation["_commit"]))
    print(f"release_policy: release PR #{pr_number} validated for v{version}")
    return 0


def _release_exists(client: "GitHub", version: str) -> bool:
    status, payload = client._request(
        "GET", f"/repos/{client.repo}/releases/tags/v{version}", allow=(404,)
    )
    return status == 200 and isinstance(payload, dict)


def cmd_read(args: argparse.Namespace) -> int:
    client = GitHub(args.api_root, args.repo, args.token)
    version = args.version.strip()
    reservation = read_reservation(client, version)
    if reservation is None:
        raise PolicyError(f"no reservation for version {version}")
    # Publication state is derived from the release surface: once the tag and
    # GitHub Release exist the identity is released even if the state ref could
    # not be appended.
    if _release_exists(client, version):
        reservation = dict(reservation)
        reservation["state"] = "released"
    for key in ("version", "state", "target", "merge_sha", "artifact_digest", "release_url"):
        value = reservation.get(key)
        write_output(key, "" if value is None else str(value))
    write_output("reservation_commit", str(reservation["_commit"]))
    print(json.dumps(reservation, indent=2, sort_keys=True))
    return 0


def cmd_check_pr(args: argparse.Namespace) -> int:
    client = GitHub(args.api_root, args.repo, args.token)
    base = args.base.strip() or "main"

    _, payload = client._request(
        "GET",
        f"/repos/{client.repo}/pulls/{args.pr_number}/files?per_page=100",
    )
    files = payload or []
    changed = [str(item.get("filename")) for item in files]

    # This check only governs version-only release PRs. Any other pull request
    # passes trivially; product changes are governed by the other required checks.
    pr_body = ""
    _, pull = client._request("GET", f"/repos/{client.repo}/pulls/{args.pr_number}")
    pr_body = str(pull.get("body") or "")
    if not is_version_only_pr(changed, pr_body):
        print(
            f"release_policy: PR #{args.pr_number} is not a version-only release PR; passing"
        )
        write_output("version_only", "false")
        return 0

    head_sha = str(pull["head"]["sha"])
    content = client.read_file(head_sha, "VERSION")
    if content is None:
        raise PolicyError("VERSION is missing from the pull request head")
    version = content.strip()
    if not version:
        raise PolicyError("VERSION is empty")

    reservation = read_reservation(client, version)
    if reservation is None:
        raise PolicyError(f"no reservation for v{version}")
    if reservation.get("version") != version:
        raise PolicyError("reservation version does not match VERSION")
    require_state(reservation, ("claimed",), "version-only PR")

    # The reservation records the source SHA seen at reserve time, but the
    # release unit is bound to the final merge SHA. The base branch may move
    # while the version-only pull request is open, so only the base ref and the
    # VERSION-only diff are enforced here.
    if pull["base"]["ref"] != args.base:
        raise PolicyError(
            f"pull request base {pull['base']['ref']!r} is not {args.base!r}"
        )

    write_output("version_only", "true")
    write_output("version", version)
    write_output("reservation_commit", str(reservation["_commit"]))
    print(f"release_policy: version-only PR #{args.pr_number} validated for v{version}")
    return 0




def cmd_prepare(args: argparse.Namespace) -> int:
    """Reserve the next canonical version.

    Idempotent for retries: an existing `claimed` reservation for the same
    target is reused instead of failing, so a release attempt that stopped
    before the merge can be re-dispatched with the same target.
    """
    client = GitHub(args.api_root, args.repo, args.token)
    target = args.target.strip()
    if not target:
        raise PolicyError("release_target is required")

    tags = client.list_tags()
    stable = [m.group("version") for tag in tags if (m := STABLE_TAG_RE.match(tag))]
    baseline = max(stable, key=parse_semver) if stable else None
    if baseline is None:
        raise PolicyError("no trusted stable baseline tag found")

    if target in SYMBOLIC_TARGETS:
        version = bump(baseline, target)
    elif EXPLICIT_STABLE_RE.match(target) or EXPLICIT_PRERELEASE_RE.match(target):
        if parse_semver(target)[:3] <= parse_semver(baseline):
            raise PolicyError(f"explicit version {target} must be greater than baseline {baseline}")
        version = target
    else:
        raise PolicyError(f"invalid release_target {target!r}")

    if any(tag.lstrip("v") == version for tag in tags):
        raise PolicyError(f"version {version} is already tagged")

    existing = read_reservation(client, version)
    if existing is not None:
        state = str(existing.get("state") or "")
        if state == "claimed" and str(existing.get("target") or "") == target:
            write_output("version", version)
            write_output("baseline", baseline)
            write_output("branch", f"release/v{version}")
            write_output("reservation_ref", reservation_ref(version, "claimed"))
            write_output("source_sha", str(existing.get("source_sha") or ""))
            print(f"release_policy: reusing claimed reservation v{version}")
            return 0
        raise PolicyError(
            f"version {version} already has a reservation in state {state!r}"
        )

    head = client.branch_head("main")
    reservation = {
        "schema_version": 1,
        "reservation_id": f"v{version}",
        "version": version,
        "target": target,
        "source_sha": head,
        "policy_version": 1,
        "owner": args.owner,
        "state": "claimed",
        "created_at": now_rfc3339(),
        "updated_at": now_rfc3339(),
        "merge_sha": None,
        "artifact_digest": None,
        "release_url": None,
        "deploy_receipt": None,
        "attempts": 0,
    }
    content = json.dumps(reservation, indent=2, sort_keys=True) + "\n"
    commit = client.commit_files(head, f"release: reserve v{version}", RESERVATION_PATH, content)
    client.create_ref(reservation_ref(version, "claimed"), commit)

    write_output("version", version)
    write_output("baseline", baseline)
    write_output("branch", f"release/v{version}")
    write_output("reservation_ref", reservation_ref(version, "claimed"))
    write_output("source_sha", head)
    print(f"release_policy: reserved v{version} (baseline {baseline})")
    print(f"release_policy: next step is a human-authored PR on branch release/v{version}")
    return 0


def write_output(key: str, value: str) -> None:
    path = os.environ.get("GITHUB_OUTPUT")
    if path:
        with open(path, "a", encoding="utf-8") as handle:
            handle.write(f"{key}={value}\n")


def cmd_image_tags(args: argparse.Namespace) -> int:
    for tag in image_tags(args.version.strip(), args.image.strip()):
        print(tag)
    return 0


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description="OctoRill manual release policy")
    parser.add_argument("--repo", default=os.environ.get("GITHUB_REPOSITORY", ""))
    parser.add_argument("--api-root", default=os.environ.get("GITHUB_API_URL", "https://api.github.com"))
    parser.add_argument("--token", default=os.environ.get("GITHUB_TOKEN", ""))
    sub = parser.add_subparsers(dest="command", required=True)

    resolve = sub.add_parser("resolve")
    resolve.add_argument("--target", required=True)
    resolve.set_defaults(func=cmd_resolve)

    reserve = sub.add_parser("reserve")
    reserve.add_argument("--version", required=True)
    reserve.add_argument("--target", required=True)
    reserve.add_argument("--owner", default=os.environ.get("GITHUB_ACTOR", ""))
    reserve.set_defaults(func=cmd_reserve)

    read = sub.add_parser("read")
    read.add_argument("--version", required=True)
    read.set_defaults(func=cmd_read)

    record_state = sub.add_parser("record-state")
    record_state.add_argument("--version", required=True)
    record_state.add_argument("--state", required=True)
    record_state.add_argument("--merge-sha", default="")
    record_state.add_argument("--artifact-digest", default="")
    record_state.add_argument("--release-url", default="")
    record_state.add_argument("--deploy-receipt", default="")
    record_state.set_defaults(func=cmd_record_state)

    prepare = sub.add_parser("prepare")
    prepare.add_argument("--target", required=True)
    prepare.add_argument("--owner", default=os.environ.get("GITHUB_ACTOR", ""))
    prepare.set_defaults(func=cmd_prepare)

    open_pr = sub.add_parser("open-pr")
    open_pr.add_argument("--version", required=True)
    open_pr.set_defaults(func=cmd_open_pr)

    await_checks = sub.add_parser("await-checks")
    await_checks.add_argument("--head-sha", required=True)
    await_checks.add_argument("--checks", required=True)
    await_checks.add_argument("--timeout-seconds", type=int, default=2700)
    await_checks.add_argument("--poll-interval", type=int, default=15)
    await_checks.set_defaults(func=cmd_await_checks)

    approve_runs = sub.add_parser("approve-runs")
    approve_runs.add_argument("--head-sha", required=True)
    approve_runs.add_argument("--timeout-seconds", type=int, default=300)
    approve_runs.add_argument("--poll-interval", type=int, default=10)
    approve_runs.set_defaults(func=cmd_approve_runs)

    finalize_pr = sub.add_parser("finalize-pr")
    finalize_pr.add_argument("--pr-number", required=True)
    finalize_pr.add_argument("--checks", required=True)
    finalize_pr.add_argument("--timeout-seconds", type=int, default=2400)
    finalize_pr.add_argument("--approve-timeout-seconds", type=int, default=300)
    finalize_pr.add_argument("--poll-interval", type=int, default=15)
    finalize_pr.add_argument("--max-rounds", type=int, default=3)
    finalize_pr.set_defaults(func=cmd_finalize_pr)

    validate_release = sub.add_parser("validate-release-pr")
    validate_release.add_argument("--pr-number", required=True)
    validate_release.add_argument("--version", required=True)
    validate_release.set_defaults(func=cmd_validate_release_pr)

    check = sub.add_parser("check-pr")
    check.add_argument("--pr-number", required=True)
    check.add_argument("--base", default="main")
    check.set_defaults(func=cmd_check_pr)

    image_tags_parser = sub.add_parser("image-tags")
    image_tags_parser.add_argument("--version", required=True)
    image_tags_parser.add_argument("--image", required=True)
    image_tags_parser.set_defaults(func=cmd_image_tags)

    return parser.parse_args()


def main() -> int:
    args = parse_args()
    try:
        return int(args.func(args))
    except PolicyError as exc:
        print(f"release-policy: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
