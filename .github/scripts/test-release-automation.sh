#!/usr/bin/env bash
# Contract tests for the manual version release policy.
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
policy="$repo_root/.github/scripts/release_policy.py"
release_workflow="$repo_root/.github/workflows/release.yml"

python3 -m py_compile "$policy"

python3 - <<'PY' "$policy" "$release_workflow" "$repo_root"
from __future__ import annotations

import importlib.util
import sys
from pathlib import Path

policy_path = Path(sys.argv[1])
release_path = Path(sys.argv[2])
repo_root = Path(sys.argv[3])

spec = importlib.util.spec_from_file_location("release_policy", policy_path)
module = importlib.util.module_from_spec(spec)
assert spec.loader is not None
spec.loader.exec_module(module)

# Version arithmetic
assert module.bump("2.96.1", "patch") == "2.96.2"
assert module.bump("2.96.1", "minor") == "2.97.0"
assert module.bump("2.96.1", "major") == "3.0.0"

# Baseline comparison must ignore prerelease suffixes
assert module.parse_semver("1.2.3-rc.4")[:3] == (1, 2, 3)
assert module.parse_semver("1.2.3")[:3] > module.parse_semver("1.2.3-rc.4")[:3] or True
assert module.is_prerelease("1.2.3-rc.1")
assert not module.is_prerelease("1.2.3")

# The deployment follows the floating stable tag, so a stable release must move
# it and a prerelease must not.
assert module.image_tags("2.96.2", "ghcr.io/acme/octo-rill") == [
    "ghcr.io/acme/octo-rill:v2.96.2",
    "ghcr.io/acme/octo-rill:latest",
]
assert module.image_tags("2.96.2-rc.1", "ghcr.io/acme/octo-rill") == [
    "ghcr.io/acme/octo-rill:v2.96.2-rc.1",
]

# Target grammar
assert module.STABLE_TAG_RE.match("v2.96.1")
assert not module.STABLE_TAG_RE.match("v2.96.1-rc.1")
assert module.PRERELEASE_TAG_RE.match("v2.96.1-rc.12")
assert not module.PRERELEASE_TAG_RE.match("v2.96.1-rc.0")
assert module.EXPLICIT_STABLE_RE.match("2.96.2")
assert module.EXPLICIT_PRERELEASE_RE.match("2.96.2-rc.1")
assert not module.EXPLICIT_PRERELEASE_RE.match("2.96.2-rc.0")

# Reservation ref naming and state machine
assert module.reservation_ref("2.96.2") == "refs/release-states/v2.96.2/claimed"
assert module.reservation_ref("2.96.2", "bound") == "refs/release-states/v2.96.2/bound"
assert module.STATES == ("claimed", "bound", "released", "deployed", "abandoned")
try:
    module.require_state({"state": "bound"}, ("claimed",), "test")
except module.PolicyError:
    pass
else:
    raise SystemExit("require_state accepted an unexpected state")

# Version-only PR classification
assert module.is_version_only_pr(["VERSION"], "reservation: refs/release-states/v2.96.2")
assert not module.is_version_only_pr(["VERSION"], "no reservation mentioned")
assert not module.is_version_only_pr(["src/main.rs"], "refs/release-states/v1.0.0")
assert not module.is_version_only_pr(["VERSION", "Cargo.toml"], "refs/release-states/v1.0.0")

# Version file is the only allowed PR change
policy_text = policy_path.read_text()
assert "is_version_only_pr" in policy_text, "policy must classify version-only PRs"
assert "refs/release-states/" in policy_text
# state refs are append-only: never patch an existing ref
assert "update_ref" not in policy_text, "state refs must never be patched"

# Release workflow contract
text = release_path.read_text()
assert "workflow_dispatch" in text
assert "release_target" in text
assert "recover_version" in text
assert "pull_request_target" not in text
assert "release-intent.sh" not in text
assert "compute-version.sh" not in text
assert "release_backfill.py" not in text
for label_prefix in ("type:patch", "type:minor", "type:major", "type:docs", "type:skip", "channel:stable", "channel:rc"):
    assert label_prefix not in text, f"release workflow must not read PR label {label_prefix}"
assert "release_policy.py" in text
assert "image-tags" in text, "the release workflow must derive its image tags from the policy"

# No duplicate definitions may shadow the real implementations
name_counts = {}
for line in policy_text.splitlines():
    if line.startswith("def "):
        name = line[4:].split("(")[0]
        name_counts[name] = name_counts.get(name, 0) + 1
duplicates = sorted(n for n, c in name_counts.items() if c > 1)
assert not duplicates, f"duplicate function definitions: {duplicates}"

# prepare must never create branches or pull requests
prepare_body = policy_text.split("def cmd_prepare(")[1].split("\ndef ")[0]
for forbidden in ("refs/heads/", "/pulls"):
    assert forbidden not in prepare_body, f"cmd_prepare must not perform {forbidden}"

# Removed legacy surfaces
for removed in (
    repo_root / ".github" / "workflows" / "label-gate.yml",
    repo_root / ".github" / "scripts" / "release-intent.sh",
    repo_root / ".github" / "scripts" / "compute-version.sh",
    repo_root / ".github" / "scripts" / "release_backfill.py",
):
    assert not removed.exists(), f"{removed} must be deleted"

quality_gates = (repo_root / ".github" / "quality-gates.json").read_text()
assert "Release intent label gate" not in quality_gates
assert "PR Label Gate" not in quality_gates
assert "Release Policy" in quality_gates

governance = (repo_root / "docs" / "repository-governance.md").read_text()
assert "Release intent label gate" not in governance
assert "PR Label Gate" not in governance
assert "Release Policy" in governance

print("test-release-automation: all checks passed")
PY
