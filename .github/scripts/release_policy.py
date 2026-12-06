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
import urllib.error
import urllib.parse
import urllib.request
from dataclasses import dataclass
from datetime import datetime, timezone
from typing import Any

API_VERSION = "2022-11-28"
RESERVATION_REF_PREFIX = "refs/release-reservations/"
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

    def update_ref(self, full_ref: str, sha: str, previous: str) -> None:
        ref = full_ref.removeprefix("refs/")
        status, _ = self._request(
            "PATCH",
            f"/repos/{self.repo}/git/refs/{ref}",
            body={"sha": sha, "force": False},
            allow=(422,),
        )
        if status == 422:
            raise PolicyError(f"reservation ref {ref} moved; refusing non fast-forward update")

    def pull_requests_for_commit(self, sha: str) -> list[dict[str, Any]]:
        _, payload = self._request(
            "GET", f"/repos/{self.repo}/commits/{sha}/pulls?per_page=100"
        )
        return payload or []


# --------------------------------------------------------------------------
# Reservation
# --------------------------------------------------------------------------


def reservation_ref(version: str) -> str:
    return f"{RESERVATION_REF_PREFIX}v{version}"


def read_reservation(client: GitHub, version: str) -> dict[str, Any] | None:
    ref = reservation_ref(version)
    payload = client.get_ref(ref)
    if payload is None:
        return None
    sha = str(payload["object"]["sha"])
    raw = client.read_file(sha, RESERVATION_PATH)
    if raw is None:
        raise PolicyError(f"reservation {ref} is missing {RESERVATION_PATH}")
    data = json.loads(raw)
    if not isinstance(data, dict):
        raise PolicyError(f"reservation {ref} must decode to an object")
    data["_ref"] = ref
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
    client.create_ref(reservation_ref(version), commit)

    write_output("reservation_ref", reservation_ref(version))
    write_output("reservation_commit", commit)
    print(f"release_policy: reserved v{version} at {reservation_ref(version)}")
    return 0


def cmd_record_state(args: argparse.Namespace) -> int:
    client = GitHub(args.api_root, args.repo, args.token)
    version = args.version.strip()
    reservation = read_reservation(client, version)
    if reservation is None:
        raise PolicyError(f"no reservation for version {version}")

    current_state = str(reservation.get("state"))
    if current_state in TERMINAL_STATES:
        raise PolicyError(f"reservation for {version} is terminal ({current_state})")

    new_state = args.state.strip()
    if new_state not in STATES:
        raise PolicyError(f"invalid state {new_state!r}")
    if new_state == "abandoned":
        if reservation.get("merge_sha"):
            raise PolicyError("cannot abandon a merged identity")
        if reservation.get("artifact_digest") or reservation.get("release_url"):
            raise PolicyError("cannot abandon a published identity")
    if new_state == "bound" and not args.merge_sha:
        raise PolicyError("bound state requires --merge-sha")
    if new_state == "released" and not (args.artifact_digest and args.release_url):
        raise PolicyError("released state requires --artifact-digest and --release-url")
    if new_state == "deployed" and not args.deploy_receipt:
        raise PolicyError("deployed state requires --deploy-receipt")

    updated = dict(reservation)
    updated.pop("_ref", None)
    updated.pop("_commit", None)
    updated["state"] = new_state
    updated["updated_at"] = now_rfc3339()
    updated["attempts"] = int(updated.get("attempts") or 0) + 1
    if args.merge_sha:
        updated["merge_sha"] = args.merge_sha
    if args.artifact_digest:
        updated["artifact_digest"] = args.artifact_digest
    if args.release_url:
        updated["release_url"] = args.release_url
    if args.deploy_receipt:
        updated["deploy_receipt"] = args.deploy_receipt
    if args.compatibility:
        updated["compatibility"] = json.loads(args.compatibility)

    content = json.dumps(updated, indent=2, sort_keys=True) + "\n"
    parent = str(reservation["_commit"])
    commit = client.commit_files(
        parent, f"release: {version} -> {new_state}", RESERVATION_PATH, content
    )
    client.update_ref(reservation_ref(version), commit, parent)

    write_output("reservation_commit", commit)
    write_output("state", new_state)
    print(f"release_policy: {version} -> {new_state}")
    return 0


def is_version_only_pr(changed_files: list[str], body: str) -> bool:
    """A release PR changes only VERSION and declares its reservation."""
    if changed_files != ["VERSION"]:
        return False
    return "refs/release-reservations/" in body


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


def cmd_read(args: argparse.Namespace) -> int:
    client = GitHub(args.api_root, args.repo, args.token)
    reservation = read_reservation(client, args.version.strip())
    if reservation is None:
        raise PolicyError(f"no reservation for version {args.version}")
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

    merge_base_check = reservation.get("source_sha")
    if merge_base_check and pull["base"]["sha"] != merge_base_check:
        raise PolicyError(
            "pull request base moved since reservation; rebase and re-run the policy check"
        )

    write_output("version_only", "true")
    write_output("version", version)
    write_output("reservation_commit", str(reservation["_commit"]))
    print(f"release_policy: version-only PR #{args.pr_number} validated for v{version}")
    return 0




def cmd_prepare(args: argparse.Namespace) -> int:
    """Reserve the next canonical version.

    This step only writes the reservation and prints the resulting branch and
    pull request instructions for a human. It never opens a pull request,
    because a GITHUB_TOKEN-authored pull request receives no checks and cannot
    satisfy the branch ruleset.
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
        raise PolicyError(
            f"version {version} already has a reservation in state {existing.get('state')!r}"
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
    client.create_ref(reservation_ref(version), commit)

    write_output("version", version)
    write_output("baseline", baseline)
    write_output("branch", f"release/v{version}")
    write_output("reservation_ref", reservation_ref(version))
    write_output("source_sha", head)
    print(f"release_policy: reserved v{version} (baseline {baseline})")
    print(f"release_policy: next step is a human-authored PR on branch release/v{version}")
    return 0


def is_version_only_pr(changed_files: list[str], body: str) -> bool:
    """A release PR changes only VERSION and declares its reservation."""
    if changed_files != ["VERSION"]:
        return False
    return "refs/release-reservations/" in body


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


def cmd_read(args: argparse.Namespace) -> int:
    client = GitHub(args.api_root, args.repo, args.token)
    reservation = read_reservation(client, args.version.strip())
    if reservation is None:
        raise PolicyError(f"no reservation for version {args.version}")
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

    merge_base_check = reservation.get("source_sha")
    if merge_base_check and pull["base"]["sha"] != merge_base_check:
        raise PolicyError(
            "pull request base moved since reservation; rebase and re-run the policy check"
        )

    write_output("version_only", "true")
    write_output("version", version)
    write_output("reservation_commit", str(reservation["_commit"]))
    print(f"release_policy: version-only PR #{args.pr_number} validated for v{version}")
    return 0




def cmd_prepare(args: argparse.Namespace) -> int:
    """Resolve, reserve, and open the version-only pull request."""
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
    if read_reservation(client, version) is not None:
        raise PolicyError(f"version {version} already has a reservation")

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
    reservation_commit = client.commit_files(
        head, f"release: reserve v{version}", RESERVATION_PATH, content
    )
    client.create_ref(reservation_ref(version), reservation_commit)

    branch = f"release/v{version}"
    version_commit = client.commit_files(
        head, f"release: v{version}\n\nSigned-off-by: {args.owner} <{args.owner}@users.noreply.github.com>",
        "VERSION", f"{version}\n",
    )
    status, _ = client._request(
        "POST",
        f"/repos/{client.repo}/git/refs",
        body={"ref": f"refs/heads/{branch}", "sha": version_commit},
        allow=(422,),
    )
    if status == 422:
        raise PolicyError(f"branch {branch} already exists")

    owner, _, repo = client.repo.partition("/")
    status, pull = client._request(
        "POST",
        f"/repos/{client.repo}/pulls",
        body={
            "head": branch,
            "base": "main",
            "title": f"release: v{version}",
            "body": "\n".join(
                [
                    f"- release_target: `{target}`",
                    f"- canonical_version: `{version}`",
                    f"- reservation: `{reservation_ref(version)}`",
                    f"- owner: `{args.owner}`",
                    "",
                    "This pull request only updates `VERSION`.",
                ]
            ),
        },
        allow=(422,),
    )
    if status == 422 or not pull:
        raise PolicyError(f"failed to open release PR for {branch}")

    write_output("version", version)
    write_output("baseline", baseline)
    write_output("pr_number", str(pull["number"]))
    write_output("pr_url", str(pull.get("html_url", "")))
    write_output("reservation_ref", reservation_ref(version))
    print(f"release_policy: prepared v{version} as PR #{pull['number']}")
    return 0


# --------------------------------------------------------------------------


def write_output(key: str, value: str) -> None:
    path = os.environ.get("GITHUB_OUTPUT")
    if path:
        with open(path, "a", encoding="utf-8") as handle:
            handle.write(f"{key}={value}\n")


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

    record = sub.add_parser("record-state")
    record.add_argument("--version", required=True)
    record.add_argument("--state", required=True)
    record.add_argument("--merge-sha", default="")
    record.add_argument("--artifact-digest", default="")
    record.add_argument("--release-url", default="")
    record.add_argument("--deploy-receipt", default="")
    record.add_argument("--compatibility", default="")
    record.set_defaults(func=cmd_record_state)

    read = sub.add_parser("read")
    read.add_argument("--version", required=True)
    read.set_defaults(func=cmd_read)

    prepare = sub.add_parser("prepare")
    prepare.add_argument("--target", required=True)
    prepare.add_argument("--owner", default=os.environ.get("GITHUB_ACTOR", ""))
    prepare.set_defaults(func=cmd_prepare)

    validate_release = sub.add_parser("validate-release-pr")
    validate_release.add_argument("--pr-number", required=True)
    validate_release.add_argument("--version", required=True)
    validate_release.set_defaults(func=cmd_validate_release_pr)

    check = sub.add_parser("check-pr")
    check.add_argument("--pr-number", required=True)
    check.add_argument("--base", default="main")
    check.set_defaults(func=cmd_check_pr)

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
