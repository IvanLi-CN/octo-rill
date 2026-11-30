# 公开指标 API 实施覆盖

## 当前状态

- Lifecycle: active
- Implementation: 部分落地；PostgreSQL 路由只返回仓库计数与固定值，当前值、趋势、缓存、限流与 CORS 待实现（见 Coverage Map）。
- Spec: [SPEC.md](./SPEC.md)
- History: [HISTORY.md](./HISTORY.md)

## Coverage Map

| Requirement | Intended implementation surface | Status |
| --- | --- | --- |
| REQ-PUBLIC-METRICS-001 | `src/postgres_server.rs::public_metrics`（路由 `/api/public/metrics/v1/octo-rill`） | implemented；字段集合已满足，其他需求未实现 |
| REQ-PUBLIC-METRICS-002 | effective-pool size and account-sync pressure aggregation | implemented；复用 `postgres_repo_governance::stats` |
| REQ-PUBLIC-METRICS-003 | freshness-code calculation in governance priority order | implemented；按治理优先级输出 0–4 |
| REQ-PUBLIC-METRICS-004 | hourly aggregate migration and partial trend query | pending；PostgreSQL 路由固定返回空 `trend`，样本表无写入者 |
| REQ-PUBLIC-METRICS-005 | process cache, singleflight refresh, timeout and stale fallback | pending |
| REQ-PUBLIC-METRICS-006 | ETag, conditional response and cache headers | pending |
| REQ-PUBLIC-METRICS-007 | separate public router and per-IP limit | pending；公开路由仍经过共享 session layer，无限流 |
| REQ-PUBLIC-METRICS-008 | isolated CORS and environment configuration | pending；公开路由仍继承登录 CORS（含 credentials） |

## Verification Coverage

Focused Rust tests cover the public field set, metrics, freshness order, partial warm-up, 12-point ordering, exact 24-hour retention, concurrent refresh coalescing, migration-backed sampling, cold-start retryable errors, stale cache fallback, CORS, ETag, GET-only behavior, rate limiting and authenticated-router isolation. 这些用例属于已退役的 `src/public_metrics.rs`，不能作为 PostgreSQL 路由的现役证据。

- `cargo fmt --all -- --check`
- `bash ./scripts/check-rust-source-quality.sh` on `codex-testbox` (pass)
- `cargo check --locked` on `codex-testbox`
- `cargo test --locked public_metrics -- --nocapture`（`13 passed`；该模块已随 SQLite 运行时退役，当前仅在历史记录中有效）
- `cd docs-site && bun run build`
- Ego Browser: owner-confirmed captures are persisted at `1440x900` and `393x852`; the locked base commit had no same-path image baseline.
- `git diff --check`

## Remaining Gaps

- 压力值口径变更为平均老化倍数，切换日之前的小时趋势不可与新值直接比较（见 `../repo-refresh-governance/HISTORY.md` 2026-11-30）。
- `REQ-PUBLIC-METRICS-004..008` 仍未实现：`trend` 固定为空、无 ETag/304/缓存头、无限流，且 CORS 未与登录接口隔离。Verification Coverage 中列出的 `cargo test public_metrics` 属于已退役的 `src/public_metrics.rs`。
- Remote CI/review convergence has not started.
