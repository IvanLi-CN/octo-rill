# Repository governance

This document defines the repository-level workflow and GitHub configuration for OctoRill maintainers.

## Protected branch

`main` is the production branch. It represents the source used for releases, GitHub Pages assembly, and deployment-oriented automation.

The `Main Branch Quality Gate` ruleset protects `main` with these guarantees:

- every production change reaches `main` through a pull request;
- every merged commit is signed and verifiable;
- each pull request is tested against the latest `main`;
- every release is driven by an explicit `release_target` or `recover_version` dispatch input;
- the review policy gate records whether the author or an eligible reviewer satisfies review requirements;
- GitHub can update `main` through the pull request merge path after the required gates pass.

## Required checks

`.github/quality-gates.json` is the machine-readable source for required checks. The GitHub ruleset mirrors that file.

Required pull request checks:

- `Release Policy`
- `Rust Source Quality`
- `Lint & Checks`
- `Backend Tests`
- `Frontend E2E`
- `Worktree Bootstrap Smoke (ubuntu-latest)`
- `Worktree Bootstrap Smoke (macos-latest)`
- `Build (Release)`

The expected workflow owners are:

- `Release Policy` owns `Release Policy` and validates version-only pull requests against their reservation;
- `Rust Source Quality` owns the Rust source-quality check;
- `CI Pipeline` owns lint, backend, frontend, worktree bootstrap, and release build checks;

## Test responsibility by delivery stage

The repository separates low-latency commit feedback from complete delivery evidence. The policy below is adopted and implemented in the checked-in hook configuration.

| Stage | Responsibility | Boundary |
| --- | --- | --- |
| Ordinary `git commit` | `pre-commit` formats Rust and stages fixes, runs web lint when applicable, and `commit-msg` runs the existing commitlint. | No `cargo test`, no Clippy, and no full-test `pre-push` hook. |
| Explicit local validation | A developer may run `scripts/check-rust-source-quality.sh`, targeted tests, locked all-features tests, and applicable web lint/build/Storybook/E2E. | These checks run only when explicitly requested; a successful commit does not claim they ran. |
| Topic branch push without a PR | No new complete-test workflow is required. | Do not add a topic-branch push workflow solely to compensate for removing commit-time full tests. |
| Push updating a PR | The existing PR synchronization trigger starts the complete CI gate for the new PR head. | The gate is bound to the latest head SHA. |
| PR or merge group | Required checks run through the existing PR/merge-group workflows. | Hook, workflow, and documentation changes use the same gate as product changes. |
| `main` push after merge | CI runs again for the merged target SHA. | This is the release precondition; it is not a replacement for the PR gate. |
| Release | `release.yml` waits for successful CI for the same target SHA before release metadata, GitHub Release, or Docker image publication. | A release must stop when that CI or a release-specific step fails. |

The complete CI gate currently consists of `Release Policy`, `Rust Source Quality`, `Lint & Checks`, `Backend Tests`, `Frontend E2E`, both `Worktree Bootstrap Smoke` checks, and `Build (Release)`. Docker smoke, browser E2E, cross-platform bootstrap, and controlled performance acceptance are heavy validations owned by CI or `$shared-testbox`; none is an implicit ordinary-commit or local pre-push responsibility.

Hosted Ubuntu jobs use the explicit `ubuntu-24.04` label. The Ubuntu worktree smoke job keeps the historical `Worktree Bootstrap Smoke (ubuntu-latest)` status context so the existing required-check ruleset remains unchanged while the runner image is pinned ahead of the Ubuntu 26.04 `ubuntu-latest` migration.

All JavaScript-action workflows set `FORCE_JAVASCRIPT_ACTIONS_TO_NODE24=true`. The PR quality-gate surfaces retain a small set of legacy action tags (`checkout@v4`, `cache@v4`, and `upload-artifact@v4`) because the trusted `main`-branch contract checker must validate the candidate before this PR can update that checker; the checked-in contract accepts those tags only as this transition-compatible set. Other action surfaces use the current Node 24-compatible majors.

There is no path-based exemption for workflow, hook, governance, or documentation changes. They affect repository delivery behavior and therefore use the same PR gate. Any change to CI job ownership or required-check names must update `.github/quality-gates.json`, its contract fixtures, and the live GitHub ruleset together.

## Failure handling

- A fast hook failure blocks the commit. Fix the reported issue and retry; `--no-verify` is not a normal recovery path.
- A failed explicit local check is reported as incomplete local validation. It does not require an automatic rollback and must not be represented as passing evidence.
- A failed PR or merge-group required check blocks merge. Code failures require a new fix and head SHA; a confirmed infrastructure failure may be retried on the same SHA.
- A failed `main` push CI blocks release automation. No release image or publication should proceed until the target SHA has successful CI, either through the normal flow or an explicitly authorized backfill.
- A release-specific Docker build, publication, or metadata failure stops delivery. Preserve the failure evidence and diagnose the release step before retrying through the existing release workflow.
- An emergency hook bypass requires explicit owner authorization and never bypasses PR or `main` CI.

## Implementation verification

The hook migration is implemented in `lefthook.yml`, and the resulting delivery contract is verified as follows:

1. The checked-in hook removes only the `pre-commit` Clippy and Rust all-features test commands. Rust format auto-staging, web lint, commitlint, parallel execution, and hook installation behavior remain unchanged, and there is no `pre-push` hook.
2. `scripts/check-rust-source-quality.sh` passes locally and the source checker baseline contains only reviewed legacy suppressions. The Rust full suite, full Playwright, Docker, and Compose remain explicit or CI-owned validations.
3. Static checks confirm that the hook has no `cargo test` or `cargo clippy` command and no `pre-push` section.
4. Open a PR and require every current required check to pass for the latest head SHA. Confirm that hook, workflow, and documentation changes are covered without a path exemption.
5. After merge, confirm that `main` push CI succeeds for the merged SHA and that `release.yml` waits for that same SHA before any release publication step.
6. If a quick check fails, repair the quick-check change. If PR CI fails, distinguish code failures from transient infrastructure failures before retrying. If `main` CI or release fails, stop publication and continue only through the existing repair or authorized backfill path.

The migration may be reverted or repaired if it causes a quick-hook regression. Restoring full tests to ordinary `pre-commit` is not the default rollback because it recreates the policy violation; any exception requires a new owner decision.

## Controlled CI performance acceptance

`CI Pipeline` exposes a manual `workflow_dispatch` boolean input named
`ci_performance_acceptance`. It defaults to `false`; only an explicitly enabled
dispatch runs the acceptance path. Normal pull request, merge-group, and
`main` push triggers remain unchanged, including the `Build (Release)` required
check name.

The acceptance driver uses two owner-prepared refs whose commit SHAs are
resolved immediately before dispatch. The control ref contains the dispatch
input change and the verified E2E stabilization file shared by both arms; the
candidate ref is derived from control and contains the approved CI workflow,
contract-checker, offline-fixture, driver, test, and documentation paths. The
driver verifies the shared file blob is identical, then rejects mutable or
unexpected refs, retries, concurrent runs, unexpected SHAs, failed required
jobs, and candidate runs without a successful Docker runtime smoke step.

Each pair is dispatched serially in alternating control/candidate order for ten
pairs. It records the workflow run, jobs, and terminal timestamps as JSON. The
candidate passes only when all ten runs succeed, candidate median wall-clock is
at most 720 seconds, nearest-rank P90 is at most 840 seconds, and candidate
median is at most 75% of control median. The measurement interval is
`run_started_at` through `updated_at`; median uses the average of sorted values
five and six, and P90 uses sorted value nine.

Preparing/pushing the temporary control ref, dispatching the acceptance runs,
and deleting temporary refs are separately authorized operational actions. They
must use synthetic credentials and temporary SQLite only; no production data,
secrets, or external services are permitted.

## Pull request workflow

Feature work starts on a topic branch and lands through a pull request targeting `main`.

Before merge, maintainers confirm:

- the pull request is ready for review;
- the branch is current with `main`;
- required checks are successful for the latest head commit;
- review policy has passed;
- documentation reflects stable project truth when the change affects product behavior, architecture, operations, or repository workflow.

## Release automation

Release automation runs only from `workflow_dispatch` and never from a `main` push.

The dispatcher supplies exactly one input:

- `release_target` (`patch`, `minor`, `major`, `X.Y.Z`, or `X.Y.Z-rc.N`) for a new release;
- `recover_version` to retry an existing reservation identity.

The workflow never reads pull request labels, PR counts, or merge order to choose a version. It resolves the target against the highest stable `vX.Y.Z` tag, writes a durable reservation under `refs/release-states/`, opens a `VERSION`-only pull request, approves the held `pull_request` runs so the required checks execute for that exact head, merges it through the normal PR gate, builds and pushes one image, records the digest, creates the GitHub Release, and ends in the `released` state. Deployment is owner-attested and outside this workflow.

## Review policy

Review enforcement is owned by the native `main` ruleset, not by a workflow check. The ruleset keeps `required_approving_review_count` at `0` and relies on the required status checks plus required signatures, so a workflow-token-authored release pull request is not blocked on an approval it cannot obtain.

If native required reviews are introduced later, exempt actors must be modelled as ruleset bypass actors; do not reintroduce a workflow-backed review gate.

## Maintaining the ruleset

When GitHub repository settings change, maintainers update the project truth in this order:

1. Update `.github/quality-gates.json`.
2. Update workflow files under `.github/workflows/` when check ownership changes.
3. Update this document.
4. Run the quality-gate contract checks through the normal CI path.

The GitHub ruleset and `.github/quality-gates.json` describe the same policy from two angles: GitHub enforces the live repository rules, and the JSON file keeps the intended policy reviewable in code.
