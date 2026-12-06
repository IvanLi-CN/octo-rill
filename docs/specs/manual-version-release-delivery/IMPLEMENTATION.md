# Manual version release delivery — implementation

## 已实现

- `.github/scripts/release_policy.py`：`resolve`、`prepare`、`record-state`、`read`、`check-pr`。
- `.github/workflows/release-policy.yml`：`Release Policy` required check，从 trusted base 运行 `check-pr`。
- `.github/workflows/release.yml`：仅 `workflow_dispatch`，输入为 `release_target` 或 `recover_version`；不再监听 `push@main`，不读取 PR label。
- `.github/quality-gates.json`：`Release Policy` 取代 `Release intent label gate`。
- `refs/release-states/v<version>/<state>`：append-only 状态 ref，状态 `claimed → bound → released → deployed`；每次转移只新建 ref，从不 PATCH。

## 已删除

- `.github/workflows/label-gate.yml`
- `.github/scripts/release-intent.sh`
- `.github/scripts/compute-version.sh`
- `.github/scripts/release_backfill.py`
- `metadata_gate.py` 的 `label` 模式
- `PR Label Gate` 在契约检查器、`quality-gates.json`、fixtures 与测试中的全部引用

## 已验证

- `python3 .github/scripts/check_quality_gates_contract.py --repo-root . --profile final`
- `bash .github/scripts/test-quality-gates-contract.sh`
- `bash .github/scripts/test-inline-metadata-workflows.sh`
- `bash .github/scripts/test-release-automation.sh`
- `bash scripts/check-spec-lifecycle.sh`

## 剩余缺口

- `Release Policy` 尚未加入 GitHub ruleset；`Release intent label gate` 仍是 live required check。
- `refs/release-states/*` 的远端保护规则尚未建立（结构上已 append-only：从不 PATCH 已有 ref）。
- `record-deploy` 命令尚未实现；`deployed` 状态只能通过 `record-state` 手动写入。
- 首个 manual release 尚未执行。
