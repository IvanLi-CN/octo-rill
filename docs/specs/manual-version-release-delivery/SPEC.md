# Manual version release delivery

## 背景

OctoRill 当前由 PR label release 驱动：`type:*` 与 `channel:*` 标签在合并后由 `release.yml` 解析为 bump/channel，`release_backfill.py` 按 first-parent 选择最早的 pending PR。该流程把 release target 从 label 与 merge order 推导出来，不属于 `manual-version-release-delivery` 的 target-only 合同。

本 SPEC 定义替换后的目标合同。它只描述目标状态、约束与验收，不分配迁移操作；迁移执行需要门禁所有者明确授权（见“迁移约束”）。

## 目标

- owner 在单一 `release_target` 字段中选择发布目标。
- 执行端从 trusted final baseline 解析 canonical version。
- 在不可逆副作用前写入 durable reservation。
- 通过只改 `VERSION` 的 PR 锁定 release identity，再 merge。
- 冻结构建输入、构建一次、记录 artifact digest，再创建 Release。
- Deploy 由 owner 在合同外执行；release workflow 只记录 owner attestation，不关联 Dockrev。
- 失败恢复复用同一 identity，不重新分配 successor。
- SemVer change governance 作为独立兼容性记录，不成为 target gate。

## 非目标

- 不从 PR label、PR 数量、merge order、diff 或文件名推导 release target。
- 不把 compatibility classification 变成 manual target、required check、release eligibility 或 durable release state。
- 不调用、读取或配置 Dockrev；不新增 Dockrev 凭证。
- 不直接写 `main`；不绕过 PR、required checks 或 signed-commit 规则。
- 不在仓库中创建按版本命名的文档或 JSON；release 状态只存在于 reservation ref 与 GitHub Release。
- 不提供 release queue/train；不把历史 backfill 当作发布入口。

## 术语

发布与交付术语见 `GLOSSARY.md` 的“发布与交付”节。关键术语：**Release target**、**Trusted baseline**、**Canonical version**、**Reservation**、**Version-only PR**、**Release identity**、**Artifact digest**、**Released**、**Deployed**、**Recovery**、**Compatibility assessment**。

## 合同

### Release target

`workflow_dispatch` 使用两个互斥输入：

- `release_target`：新发布。
- `recover_version`：同 identity 恢复。

`release_target` 只接受以下 grammar：

| 形式 | 含义 |
| - | - |
| `patch`、`minor`、`major` | symbolic target；由执行端从 trusted baseline 解析 stable final version |
| `X.Y.Z` | explicit stable final version；必须高于 baseline |
| `X.Y.Z-rc.N` | explicit prerelease；`N >= 1`；不推进 stable baseline |

`channel:*`、`type:*` 或其他 PR label 不再参与发布语义。label 可以继续用于分类，但 release workflow 不得读取它们来决定 target、版本或 channel。

owner target 是唯一版本来源。执行端不得因为 PR 数量、diff、兼容性分类或历史 impact 替换 owner 的 target；也不得在缺少 target 时默认 `patch`。

### Trusted baseline 与版本解析

- trusted baseline 是最高 stable `vX.Y.Z` tag，必须由发布工作流创建并指向 `main` 可达提交。
- 初始 bootstrap baseline 是 `v2.96.1`；它只用于第一次 manual release 的解析，不构成后续版本的 fallback。
- 不从 `Cargo.toml`、`VERSION`、merge order、最后一个 workflow artifact 或“下一个 pending PR”推导 baseline。
- 没有合格 baseline 时 fail closed；bootstrap 只能由 owner 明确批准的 baseline 记录建立。
- 同一 baseline 与同一 source 必须解析出同一 canonical version；reservation 前重新读取权威 tag，发现漂移即失败。

symbolic target 的解析：

- `patch`：`X.Y.(Z+1)`。
- `minor`：`X.(Y+1).0`。
- `major`：`(X+1).0.0`。

explicit target 必须大于 baseline；prerelease 必须匹配 `X.Y.Z-rc.N` 且 `N >= 1`。候选版本已被任何 tag、GitHub Release 或 reservation 占用时 fail closed；不得静默跳到下一个 patch。

### Reservation

在任何 version-only PR、tag、artifact 或 deploy 之前，创建：

```text
refs/release-states/<canonical-version>/<state>
```

该 ref 指向一个只包含 `reservation.json` 的 commit。创建必须是原子的：ref 已存在即冲突，不覆盖。

`reservation.json` 至少包含：

- `schema_version`
- `reservation_id`
- `version`
- `target`
- `source_sha`（受理 target 时的 `main` SHA）
- `policy_version`
- `owner`
- `state`
- `created_at`、`updated_at`
- `merge_sha`（`claimed` 时为空）
- `artifact_digest`（发布前为空）
- `release_url`（发布前为空）
- `deploy_receipt`（部署前为空）
- `compatibility`（可选；见 SemVer 节）

状态：

| 状态 | 含义 | 允许的下一步 |
| - | - | - |
| `claimed` | 已预留版本与 target，尚未合并 version-only PR | `bound`、`abandoned` |
| `bound` | version-only PR 已合并，`merge_sha` 已确认 | `released` |
| `released` | GitHub Release 与 artifact digest 已发布 | `deployed` |
| `deployed` | owner 已提交部署 attestation | 终态 |
| `abandoned` | 在 merge 与任何 tag/artifact 之前显式放弃 | 终态 |

没有 `failed` 终态；错误记录在 reservation 的 `last_error`/`attempts` 中，重试保持同一状态与 identity。

reservation ref 是 append-only：更新与删除必须被规则禁止；保护规则由门禁所有者授权后建立。ref 是发布状态记录，不是工作树中的文档。

### Version-only PR

1. 受理 target，解析 canonical version，创建 reservation（`claimed`）。
2. 从 `main` 创建 `release/v<version>` 分支，只修改 `VERSION`：
   - stable：`X.Y.Z`
   - prerelease：`X.Y.Z-rc.N`
3. workflow 用 `GITHUB_TOKEN` 创建 `release/v<version>` 分支与 PR。
   - commit 通过 `createCommitOnBranch` 生成 GitHub 签名提交，满足 required signatures。
   - 不引入任何额外 secret、PAT 或 GitHub App。
   - `GITHUB_TOKEN` 创建的 PR 不触发 `pull_request` workflow（GitHub 硬限制）；因此 workflow 对 PR head **显式 dispatch** 其 required checks（`ci.yml`、`rust-source-quality.yml`、`release-policy.yml`），等它们在同一个 SHA 上真实跑完并通过后，再用 workflow token 合并。
   - required checks 只接受真实完成的结果；不伪造、不隐藏失败。
4. PR 只包含 `VERSION` 变更；body 包含 reservation ID、target、canonical version 与 compatibility 摘要。
5. 启用受保护的 auto-merge；required checks 通过后合并。
6. 合并后确认 exact merge SHA，将 reservation 更新为 `bound` 并写入 `merge_sha`。

`Release Policy` 是 version-only PR 的 required check，校验：

- target grammar 与 baseline。
- reservation 存在、状态为 `claimed`、version/target 匹配。
- diff 只修改 `VERSION`。
- commit 已签名。
- 不依赖 PR label 决定版本。

若 `main` 在准备期间移动，PR 必须更新并重新通过 checks；最终 merge SHA 是 identity。若无法 exact-head 合并，fail closed，不创建 successor。

### Merge identity 与冻结输入

合并后、构建前，冻结输入并记录 manifest：

- `merge_sha`
- `version`
- lockfiles
- `Dockerfile`
- build args
- base image digests（可得时）
- workflow revision

manifest 作为 GitHub Actions artifact/attestation 保存；后续构建只消费这份冻结输入，不重新解析变化中的远端状态。

### 构建、Release 与 artifact digest

- 只构建一次 Docker image：`ghcr.io/ivanli-cn/octo-rill:v<version>`。
- 记录 image digest；stable 可以额外推送 `latest`，但 release identity 使用 digest，不使用浮动 tag。
- **先得到 digest，再创建 GitHub Release**。
- tag `v<version>` 指向 `merge_sha`；Release body 包含 version、merge SHA、reservation ID、image digest、compatibility 摘要与 recovery 指令。
- SBOM/checksum 可选，作为 Release assets。
- Release identity = canonical version + merge SHA + reservation ID + image digest + Release URL。
- 发布完成后 reservation 进入 `released`。

### Deploy（owner-attested，不关联 Dockrev）

- release workflow 不调用、不读取、不配置 Dockrev；不持有 Dockrev 凭证。
- 发布完成后状态为 `released`。Deploy 是 owner-owned 的合同外阶段；本合同不分配部署操作，也不提供 Dockrev 集成。
- 如果 owner 选择提供部署 attestation，`record-deploy` workflow_dispatch 接受 `version`、`artifact_digest`、`evidence`（部署记录、时间、目标环境等），只校验 OctoRill 自己的 `/api/health` 版本与输入一致，不访问 Dockrev。
- 校验通过后 reservation 进入 `deployed`，写入 `deploy_receipt`；没有 attestation 时保持 `released`。
- 该阶段是 owner attestation，不是自动化部署证明；这是明确的合同边界。

### Recovery

`recover_version` 只用于同一 identity 的失败步骤重试：

- 读取 reservation；version、source/merge SHA、policy、artifact digest 必须匹配。
- 不重新计算 baseline、不分配 successor、不改 tag 指向、不改 channel。
- 已有完整 artifact 时复用；artifact 缺失时从冻结 manifest 重建。
- tag/Release 指向不同 SHA、reservation 状态不匹配或 ownership 未验证时 fail closed。
- `claimed` 但未合并：恢复 version-only PR；只有在 merge 与任何 tag/artifact 之前才允许 `abandoned`。
- 缺少合法 identity 的历史 merge 不得伪装成 recovery；需要新的显式 release boundary。

### SemVer change governance

SemVer governance 是独立兼容性合同，不是 manual target 的输入、required check、release eligibility 或 durable release state。

范围：

- `public_api`：公开 HTTP API 与文档化外部合同。
- `persistent_state`：会由后续程序读取的持久状态与 migration 合同；迁移实现由 `Persistent-state migrations` 负责。

评估阶段：

- `planned`：实现前记录预期影响。
- `current`：release preparation 时复核。
- `verified`：测试或其他证据完成后确认。

每个 scope 分别记录：

- `impact`：`none`、`patch`、`minor` 或 `major`。
- `rationale`：为什么是该影响。
- `evidence`：测试、diff、migration 或 review 证据。

记录位置：

- 每个触及 public API 或 persistent state 的 PR，在 PR 描述写 `planned`/`current` 评估。
- release unit 的 `verified` 摘要写入 reservation 的 `compatibility` 字段。
- GitHub Release notes 引用该摘要。
- **不在仓库中创建按版本命名的 compatibility 文件；不创建 `docs/compatibility/`。**

执行边界：

- `Compatibility` 只做 informational 报告；不是 required check。
- owner target 仍是唯一版本来源；classification 不自动选择或阻断 target。
- owner target 低于 classification 时，记录 mismatch 与 owner 书面理由，发布继续。
- 该合同不改变 manual release 的 target、baseline、reservation 或 recovery。

### Failure notification

复用现有 `IvanLi-CN/oidrune/.github/workflows/notify.yml`，不新增 notifier/secret。失败 payload 至少包含：

- version、target
- source SHA、merge SHA
- reservation ID、state
- artifact digest
- release URL、run URL
- recovery 指令

成功发布由 release owner 向 owner 确认；不把 version/status/receipt 回写到 source PR。

## 状态机

```text
claimed --(version-only PR merged)--> bound --(Release + digest)--> released --(owner receipt)--> deployed
   |
   +--(before merge/tag/artifact)--> abandoned
```

- `claimed`、`bound`、`released` 的失败都在原状态重试；不创建 successor。
- `abandoned` 只能在 merge 与任何 tag/artifact 之前使用。
- 一旦存在 tag/Release/artifact，只能 recovery，不能 abandon。

## Quality gates 与权限边界

PR required checks：

- 现有 8 个 CI checks。
- 新增 `Release Policy`（version-only PR）。
- `Compatibility` 为 informational，不是 required check。

分支与 ref：

- `main`：PR-only、signed commits、禁止 direct push/force push/deletion。
- `refs/release-states/*`：append-only，禁止 update/delete；保护规则由门禁所有者授权后建立。
- `record-deploy`：owner-only；默认不增加 Deploy environment。
- 旧 `Release intent label gate`：在获得明确授权后从 required checks 与 workflow 中移除；当前仍是阻塞项。

## 迁移约束与当前阻塞

当前事实：

- `PR Label Gate` 自 2026-12-04 起 `startup_failure`，0 个 job。
- `Release intent label gate` 是 required check。
- ruleset 没有 bypass actors。
- 因此任何 PR 都无法在旧规则下合并，包括迁移 PR。

本 SPEC 只定义目标状态与约束，**不分配迁移操作**。迁移执行需要门禁所有者明确授权；在授权前，迁移保持 blocked。目标状态要求：

- 移除旧 label gate check 与 workflow。
- 加入 `Release Policy` required check。
- 保护 reservation refs。
- 用测试 PR 验证新 check 后再执行首次 manual release。

文档不修改 workflow、ruleset 或仓库权限。

## Owner prerequisites

- 门禁所有者对 ruleset 变更的明确授权。
- `Actions permissions` 的 `Allow GitHub Actions to create and approve pull requests` 开启：workflow 需要写 `GITHUB_TOKEN` 以创建 reservation ref。
- 不要求任何额外 secret、PAT 或 GitHub App。
- workflow 用 `GITHUB_TOKEN` 自动创建发版 PR，并对 PR head 显式 dispatch required checks；不依赖 workflow 版 review gate。
- 创建与保护 `refs/release-states/*` 的权限。
- 部署 attestation 的授权提交者（由 owner 指定，若采用该阶段）。
- SemVer governance 的 review/批准者。
- 不需要 Dockrev 凭证或 Dockrev API 访问。

## 验收

- Given baseline `v2.96.1` 与 target `patch`，When 受理发布，Then reservation 为 `v2.96.2`，version-only PR 只改 `VERSION`，合并后 reservation 为 `bound`。
- Given 并发两个 target，When 同时创建 reservation，Then 只有一个成功，另一个冲突失败，不产生 successor。
- Given 候选 tag/Release/reservation 已存在，When 解析同一版本，Then fail closed，不跳到下一个 patch。
- Given 已发布 artifact，When 执行 recovery，Then 复用同一 version/merge SHA/digest，不创建新版本。
- Given compatibility classification 为 `major` 而 owner target 为 `patch`，Then 记录 mismatch 与理由，发布不被 classification 阻断。
- Given 仓库工作树，Then 不存在按版本命名的 compatibility JSON 或 release 文档。

## 待确认

- bootstrap baseline `v2.96.1` 与首个 target 的 owner 选择。
- 门禁授权主体与执行顺序。
- `Compatibility` 采用 informational 还是 review-only（两者都不做 required check）。

这些是合同外的 owner 决策；在确认前不改变上述边界。
