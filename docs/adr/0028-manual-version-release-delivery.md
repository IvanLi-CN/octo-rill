# ADR 0028: 用 manual version release delivery 替换 PR label release

## Status

Proposed

## Context

OctoRill 当前用 `type:*`/`channel:*` PR label 驱动发版：`release.yml` 在 merge 后从 label 与 first-parent 顺序解析 target，`release_backfill.py` 选择最早的 pending PR。该模型属于 `PR label release`，不是 `manual-version-release-delivery`。后者要求 owner 单一 target、trusted baseline、reservation、version-only PR、digest-bound Release、显式 Deploy 与 same-identity recovery。

同时，`Release intent label gate` 自 2026-12-04 起 `startup_failure`，且是 required check；ruleset 没有 bypass actors，迁移被旧门禁锁死。没有门禁所有者授权，不能执行迁移。

## Decision

采用 `manual-version-release-delivery` 作为唯一发版合同：

- 单一 `release_target`：`patch|minor|major|X.Y.Z|X.Y.Z-rc.N`。
- trusted baseline 是最高 stable `vX.Y.Z` tag；初始 bootstrap 为 `v2.96.1`。
- 副作用前写 `refs/release-reservations/<version>`；append-only，CAS 创建。
- version-only PR 只改 `VERSION`，通过 `Release Policy` 后 merge。
- 构建一次 Docker image，先得到 digest，再创建 GitHub Release。
- Deploy 是 owner-attested；release workflow 不调用、不读取、不配置 Dockrev。
- SemVer change governance 是独立 compatibility 记录，informational，不做 target gate。
- 旧 `type:*`/`channel:*` 发布语义退役；label 只保留分类用途。

## Consequences

- 需要新的 release workflow/scripts、`VERSION` 文件、reservation ref 保护与 `Release Policy` check。
- 迁移被旧 required check 阻塞；门禁变更必须由授权主体执行，文档不分配操作。
- Deploy 不再是自动化证明，而是 owner attestation；这是为了不关联 Dockrev 的明确边界。
- compatibility 评估有可见记录，但不阻断 owner target；target 与 classification 不一致时记录理由。
- 旧 label release 的历史 tag/Release 保留；新流程从 `v2.96.1` 继续，不重写历史。

## Alternatives Rejected

- 保留 PR label release：target 来自 label 与 merge order，不满足 manual 合同。
- 自动化 Dockrev 部署：没有关联 Dockrev 的权限，且会新增认证面。
- 把 SemVer classification 做成 required release gate：违反 `semver-change-governance` 的边界。
- 在仓库中按版本保存 compatibility JSON：不稳定、污染工作树，且不是 release identity 的权威来源。
