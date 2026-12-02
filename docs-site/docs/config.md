---
title: 配置参考
description: OctoRill 运行时、AI 与文档预览相关配置项。
---

# 配置参考

## 加载顺序

应用启动时先读 `.env.local`，再读 `.env`。个人密钥与本地覆盖值应写在 `.env.local`。

## 核心运行时

- `OCTORILL_BIND_ADDR`：后端监听地址。默认 `127.0.0.1:58090`。
- Docker image 默认将它覆盖为 `0.0.0.0:3000` 并暴露 container port `3000`；本地开发不要为了模拟 Docker 而改变 loopback 默认值。
- `OCTORILL_PUBLIC_BASE_URL`：前端、OAuth 与 Passkey RP origin 共用的基础 URL。默认根据 `OCTORILL_BIND_ADDR` 推导；本地默认是 `http://127.0.0.1:58090`，模板里通常改成实际浏览器打开的前端地址（例如 `http://127.0.0.1:55174`）以便本地联调。Passkey 要求这里与浏览器实际访问的 origin 一致；生产环境必须是 HTTPS，本地可使用 `localhost` 或 `127.0.0.1` 这类 loopback origin。
- `OCTORILL_PUBLIC_METRICS_CORS_ORIGINS`：允许读取公开指标 API 的浏览器 origin，使用逗号分隔的裸 HTTP(S) origin。默认 `https://ivanli.cc,http://127.0.0.1:12620`；不允许通配符、路径或凭据。该配置只作用于公开指标接口，不改变其他接口的认证 CORS 策略。
- Session cookie 名不再提供运行时配置入口：根路径公网部署固定为 `octo_rill_sid`；本地多实例、非默认端口或非根路径部署会自动派生隔离后缀，避免不同实例互相覆盖登录态。
- `DATABASE_URL`：数据库连接串。默认 `sqlite:./.data/octo-rill.db`。
- `OCTORILL_TASK_LOG_DIR`：后台任务日志目录。默认 `.data/task-logs`。
- `RUST_LOG`：运行时日志级别入口。默认回退到 `info,tower_http=info`。容器 stdout 始终输出单行 JSON；开发环境的人类可读性建议通过 `docker logs ... | jq`、`lnav` 或包装脚本解决，而不是切换应用内文本模式。
- `OCTORILL_HTTP_SLOW_MS`：HTTP access log 慢请求阈值（毫秒）。默认 `1000`。
- `OCTORILL_UPSTREAM_SLOW_MS`：上游 HTTP / AI 调用慢请求阈值（毫秒）。默认 `2000`。
- `OCTORILL_SQLITE_WRITE_SLOW_MS`：SQLite 写路径慢操作阈值（毫秒）。默认 `250`。
- `OCTORILL_METRICS_ENABLED`：启用独立 Prometheus/OpenMetrics 采集入口；默认 `false`，关闭时不绑定 listener 或启动 sampler。
- `OCTORILL_METRICS_BIND`：独立 metrics listener 的 `ip:port`，默认 `127.0.0.1:58091`。
- `OCTORILL_METRICS_TOKEN_FILE`：启用 metrics 时必须提供的 Bearer token 文件路径；应用不会把 token 写入日志或指标。
- `OCTORILL_METRICS_SAMPLE_INTERVAL_SECONDS`：状态 sampler 周期，默认 5 秒，应用限制在 1 到 60 秒。
- `OCTORILL_TASK_WORKERS`：后台任务 worker 数量。默认 `4`，必须是正整数。
- `OCTORILL_ENCRYPTION_KEY_BASE64`：32 字节 base64 密钥。**必填**；用于本地敏感信息加密。
- `APP_DEFAULT_TIME_ZONE`：默认时区。未设置时会优先尝试系统时区，再回退到内置日报时区；必须是整点偏移的 IANA time zone。

服务提供 `/api/health` 和 `/api/version` 作为运行探针。健康检查返回 effective version；部署验证应同时确认数据库持久卷、静态前端和这两个端点，而不是只确认 Docker image build 成功。

## GitHub OAuth

下面三项缺一不可：

- `GITHUB_CLIENT_ID`
- `GITHUB_CLIENT_SECRET`
- `GITHUB_OAUTH_REDIRECT_URL`

本地默认 callback 通常是：

```text
http://127.0.0.1:58090/auth/github/callback
```

如果 OAuth App 上登记的 callback 与这里不一致，登录一定会失败。

## 登录会话持久化

- OctoRill 的 session cookie 默认采用 **30 天不活跃滑动过期**：只要用户在 30 天窗口内继续访问，后端就会通过节流 touch 持续续期 cookie 与服务端 session，避免把 SQLite 写放大到每个请求。
- 浏览器关闭再打开、服务重启、容器重建都不会主动清空登录态；真正前提是 SQLite 数据库持久化，且部署时不要重置 `OCTORILL_ENCRYPTION_KEY_BASE64`。
- 公开部署建议至少固定以下两个值，避免升级后“看起来像掉登录”：
  - `DATABASE_URL` 指向持久卷
  - `OCTORILL_ENCRYPTION_KEY_BASE64` 固定不变

## LinuxDO 绑定（可选）

下面三项要么同时为空，要么同时填写：

- `LINUXDO_CLIENT_ID`
- `LINUXDO_CLIENT_SECRET`
- `LINUXDO_OAUTH_REDIRECT_URL`

本地默认 callback 通常是：

```text
http://127.0.0.1:58090/auth/linuxdo/callback
```

如果只填了一部分，后端会直接报错并拒绝启动。公网部署时，`LINUXDO_OAUTH_REDIRECT_URL` 必须和 LinuxDO Connect 后台登记的 callback 完全一致。

## AI、润色与日报

这些配置是可选项；不填写时，核心登录和浏览链路仍可运行，但润色、要点整理和部分日报能力不可用或降级。

- `AI_API_KEY`：开启 AI 能力的开关；为空时后端不会初始化 AI provider。
- `AI_BASE_URL`：AI provider base URL。默认 `https://api.openai.com/v1/`。
- `AI_MODEL`：初始模型 ID。默认 `gpt-4o-mini`。首次启动会用它 seed 管理后台的模型路由列表；后续应在管理员页面维护多个模型与顺序。
- `AI_MAX_CONCURRENCY`：单进程内同时在途的上游 LLM 请求数。默认 `1`。
- `AI_DAILY_AT_LOCAL`：自动出报时刻种子值，本地时间格式 `HH:MM`。默认 `06:00`。它会在首次启动时 seed 管理后台的全局日报出报时间；后续以管理员保存到运行时配置的值为准。它只影响任务每天几点触发；日报内容窗口始终按配置时区解释为“昨天 `00:00 -> 24:00`”。

对 OpenAI-compatible 网关，`AI_MODEL` 必须和 `/v1/models` 返回值一致；大小写通常也要一致。若后台模型列表为空，运行时也会回退到这个值。

## 运行时覆盖与管理员设置

某些值在首次启动后可以被管理员页面持久化覆盖：

- LLM 并发上限
- 内容处理 worker 数量
- 可选的模型输入长度上限
- 全局日报自动出报时间

一旦管理员在任务中心保存这些设置，后续重启会优先使用数据库中的持久化值，而不是初次启动时的 env/default 种子。

## 运行时日志与排障

- OctoRill 正式运行日志采用 `JSON Only` 单行 stdout，适合 Docker / 容器日志收集。
- HTTP 响应会接受并回传 `X-Request-Id`；若请求未携带，服务端会生成并回传。
- 默认只记录慢请求与错误请求的 `http.access` 日志；快速 `2xx` 不会产生 access log 噪音。
- 容器 stdout 只保留排障必要元数据，例如 `request_id`、`task_id`、`user_id`、`repo_id`、`operation`、`attempt`、`elapsed_ms`、`error_chain`。
- 日志不会记录 request / response body、`Authorization`、Cookie、OAuth / AI token、email、login、完整 query string。
- 现有 `OCTORILL_TASK_LOG_DIR` 仍然负责任务级文件日志；它是补充通道，不替代容器 stdout 主合同。

## 文档站与 Storybook 相关变量

- `DOCS_PORT`：docs-site 本地 dev/preview 端口。默认 `50885`。
- `DOCS_BASE`：静态站部署基路径。GitHub Pages 项目页通常是 `/<repo>/`。
- `VITE_STORYBOOK_DEV_ORIGIN`：docs-site 本地跳转到 Storybook dev server 时使用的 origin。默认 `http://127.0.0.1:55176`。
- `VITE_DOCS_SITE_ORIGIN`：单独运行 Storybook dev server 时，返回 docs-site 的 origin。默认 `http://127.0.0.1:50885`。

## 前端常用端口

- App dev：`55174`
- App preview：`55175`
- Storybook dev：`55176`

## 兼容性与常见处理

- 旧版 SQLite 文件如果还在使用 NanoID 切换前的主键格式，通常需要重建数据库。
- 如果你修改了本地预览端口，记得同步检查 docs-site、Storybook 和 OAuth callback 的配置是否仍然对齐。
