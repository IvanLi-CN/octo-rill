# DB / Runtime Contracts

## `admin_runtime_settings`

- 新增列：`llm_models_json TEXT NOT NULL DEFAULT '[]'`
- 存储格式：JSON string array，顺序即路由优先级。
- 首次 seed / 旧实例 backfill：若该列为空数组，则使用当前 `AI_MODEL` 写入单元素列表。

## LLM route health state

- `llm_model_health` 按规范化路由标识持久化连续失败计数与模型退避：
  - `relevant_failure_count`
  - `window_started_at`（保留兼容列，不再参与计数）
  - `cooldown_until`
- `empty_content`、瞬态、限流与 HTTP 401/403 凭证拒绝计入连续失败；其他配置错误不触发退避。
- 连续失败第 1–3 次各退避 10 秒，第 4 次起按 1、2、4、8、16 分钟翻倍，最长 30 分钟；任一成功清零计数并清除退避。
- 读取健康状态时 MUST 把未来 `cooldown_until` 裁剪到 `now + 30 分钟`，使旧版本的 24 小时停放行最多再阻塞 30 分钟；后续失败、成功或保存会写回当前策略的值。
- 服务重启时从该表重新加载，数据库是健康状态真相源。

## LLM call recovery fields

- `llm_calls` 记录安全 `failure_class`、最终命中路由、回退次数、恢复安排时间与恢复尝试次数。
- `llm_call_events` 记录每次尝试和路由切换；原始上游错误不进入对外分类字段。

## Translation recovery fields

- `translation_work_items` 记录 `failure_class`、`retry_count`、`next_retry_at` 与 24 小时 `retry_expires_at`。
- 只对具备结构化失败分类的可恢复项自动恢复；历史未分类失败保持失败，仅允许人工重试。

## Legacy Translation `model_profile`

- 仍由本主题管理的旧 `translation_work_items.model_profile` 与 `translation_batches.model_profile` 记录稳定的有序模型列表画像。
- 不再使用“本次实际命中的单个模型”作为 profile，避免 failover 造成缓存键分叉。
- 此画像不定义全局 `content_work_items` 或 `content_result_projections` 的身份；其模型无关合同由 [全局翻译与润色工作模型](../../global-translation-and-polish/contracts/db.md) 拥有。
