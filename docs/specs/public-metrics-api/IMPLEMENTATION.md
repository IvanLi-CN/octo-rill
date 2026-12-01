# 公开指标 API 实施覆盖

## 当前状态

- Lifecycle: active
- Implementation: 已落地；PostgreSQL 路由由独立匿名 router 提供当前值、小时趋势、5 分钟缓存、ETag/304、每 IP 限流与独立 CORS（见 Coverage Map）。
- Spec: [SPEC.md](./SPEC.md)
- History: [HISTORY.md](./HISTORY.md)

## Coverage Map

| Requirement | Intended implementation surface | Status |
| --- | --- | --- |
| REQ-PUBLIC-METRICS-001 | `src/postgres_public_metrics.rs::public_metrics`（路由 `/api/public/metrics/v1/octo-rill`） | implemented；独立匿名 router，响应仅含 `deduplicatedRepositories`、`pressure`、`freshness` |
| REQ-PUBLIC-METRICS-002 | `src/postgres_public_metrics.rs::aggregate` 复用 `postgres_repo_governance::{load_interval_minutes, load_pool, govern, stats}` | implemented；一次聚合同时产出当前值、趋势样本与 `freshness` |
| REQ-PUBLIC-METRICS-003 | `aggregate` 按治理优先级映射 `age_bucket` 到 0–4 | implemented；顺序来自 `load_pool` 的 `priority_rank` |
| REQ-PUBLIC-METRICS-004 | `store_hourly_sample` + `normalize_trend` + `migrations_pg/0015_application_tables.sql` 中已存在的 `public.public_metrics_hourly_snapshots` | implemented；按 UTC 小时 upsert 最新观测、最多 12 点、升序返回、保留 24 小时，不补零不插值 |
| REQ-PUBLIC-METRICS-005 | `PublicMetricsService::{snapshot, refreshed_snapshot, refresh}` 与 `spawn_refresh_worker` | implemented；5 分钟缓存、单飞刷新、3 秒预算、last-known-good 回退、首次失败 503 |
| REQ-PUBLIC-METRICS-006 | `CachedSnapshot` 的强 ETag、`if_none_match`、`CACHE_CONTROL` | implemented；60 秒新鲜 + 300 秒 stale-while-revalidate |
| REQ-PUBLIC-METRICS-007 | `router` 在 `serve_postgres` 中于 session/CORS layer 之后 merge；`client_ip` + `rate_limit` | implemented；GET only，HEAD 405 + `Allow: GET`，不经过 session middleware，每 IP 120 次/分钟；可信反代取 `X-Forwarded-For` 末项 |
| REQ-PUBLIC-METRICS-008 | `src/config.rs::parse_public_metrics_cors_origins` 与 `router` 内独立 `CorsLayer` | implemented；默认 `https://ivanli.cc,http://127.0.0.1:12620`，仅 GET 与 `If-None-Match`，无 credentials，不影响登录 CORS |

## Verification Coverage

PostgreSQL 相关行为只能在具备 PostgreSQL 的部署上做端到端验证；纯逻辑由 `src/postgres_public_metrics.rs` 与 `src/config.rs` 的单元测试覆盖。

- `cargo check --locked --bin octo-rill`（pass）
- `cargo fmt --all -- --check`（pass）
- `cargo test --locked --bin octo-rill metrics`：`public_metrics_if_none_match_accepts_strong_weak_and_wildcard`、`public_metrics_etag_is_strong_and_quoted`、`public_metrics_trend_orders_oldest_to_newest_and_trims_to_twelve`、`public_metrics_trend_keeps_partial_history_without_padding`、`public_metrics_rate_limit_window_resets_after_a_minute`、`public_metrics_cache_reuses_snapshot_within_the_ttl`、`public_metrics_cors_origins_default_to_the_documented_pair`、`public_metrics_cors_origins_accept_a_comma_separated_allowlist`、`public_metrics_cors_origins_reject_paths_credentials_and_wildcards`（pass）
- `cd docs-site && bun run build`（pass）
- `git diff --check`（pass）
- Ego Browser: owner-confirmed captures are persisted at `1440x900` and `393x852`; the locked base commit had no same-path image baseline.

PostgreSQL 未启用的环境无法验证的 SQL 面：小时样本 upsert/裁剪/窗口查询、事务提交后的缓存装配，以及真实 IP 连接信息下的限流与 CORS 响应头。

## Remaining Gaps

- 压力值口径变更为平均老化倍数，切换日之前的小时趋势不可与新值直接比较（见 `../repo-refresh-governance/HISTORY.md` 2026-11-30）。
- Remote CI/review convergence has not started.
