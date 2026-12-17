---
title: 公开指标 API
description: 读取 OctoRill 仓库刷新治理指标。
---

# 公开指标 API

此只读接口提供 OctoRill 的仓库刷新治理统计。它不要求登录，也不接受 Cookie 或 API Key，可供外部网页读取。

## 请求

```http
GET /api/public/metrics/v1/octo-rill
```

请向 OctoRill 后端部署域名发出请求。接口只支持 `GET`，不支持 `HEAD`。浏览器调用时，页面 origin 必须在后端的 `OCTORILL_PUBLIC_METRICS_CORS_ORIGINS` allowlist 中。

## 响应

> 本文描述的行为均已启用：当前值与 `freshness` 按刷新池与逐仓同步账本输出，小时趋势、5 分钟缓存、`ETag`/`304`、每 IP 120 次限流、`HEAD` 405 与独立 CORS allowlist 均生效。唯一无法预置的是趋势历史：新部署只返回真实产生的小时样本，不会补零或插值。

```json
{
  "deduplicatedRepositories": {
    "value": 8,
    "trend": [7, 8, 8]
  },
  "pressure": {
    "value": 0.8,
    "trend": [1.1, 0.9, 0.8]
  },
  "freshness": [0, 0, 0, 0, 0, 1, 3, 4]
}
```

只有以上三个顶层字段会公开：

- `deduplicatedRepositories.value` 是刷新池中的去重仓库数，即活跃账号可见仓库的去重并集；`trend` 是该统计最近可用的小时趋势。刷新池也包含暂时无法读取的仓库（例如没有可用凭据且没有公开证据），它们不会从计数中消失，其真实老化状态仍反映在 `freshness` 的 `3` / `4` 中。
- `pressure.value` 是当前仓库刷新的平均老化倍数，定义为有成功记录仓库的 `avg(min(4, age_minutes / 目标周期))`；目标周期是服务端的账号同步周期，`1.0` 表示平均落后一个同步周期，取值 0.0–4.0；其 `trend` 是同口径小时趋势。
- `freshness` 是**逐仓库**的状态码数组，不是分桶计数：数组长度等于 `deduplicatedRepositories.value`，每个元素对应刷新池中的一个仓库，顺序为治理优先级，不附带仓库名称或标识。数值 `0` 表示最近成功刷新不超过 30 分钟（fresh），`1` 不超过 6 小时（warm），`2` 不超过 24 小时（aging），`3` 超过 24 小时（stale），`4` 表示没有成功刷新记录（missing）。`1` 与 `2` 会正常出现：只要有仓库最近一次成功刷新落在 30 分钟到 24 小时之间就会返回对应状态码。由于顺序按治理优先级排列，同一个仓库在不同请求中的位置可能变化；需要分桶计数时请自行统计数组。

## 趋势数据

服务第一次成功聚合时会立即返回当前统计，并记录第一个真实样本。服务每小时保留一个样本，最多返回最近 12 个 UTC 小时样本，按时间从旧到新排列；同一小时再次采样会更新为该小时最近的真实统计。

口径变更前的趋势点来自旧的预算压力口径（趋势点只包含仓库数与压力，不含分桶），不能与新口径直接拼接比较。

新部署或历史不足时，`trend` 会包含当前真实统计点及已有历史点，通常只有 1 到 12 个。服务不会补零、插值或伪造历史。趋势点会随服务持续运行逐步累积。

## 缓存与条件请求

响应带有 `ETag` 和 `Cache-Control`。后续请求可发送 `If-None-Match: <etag>`；数据未变化时返回 `304 Not Modified`。服务按需刷新并每 5 分钟后台刷新；刷新失败时继续返回最后一次成功数据。首次成功聚合前若刷新失败，返回 `503`、`Retry-After: 5` 与 `Cache-Control: no-store`，响应体为不含内部错误详情的 JSON 错误码：

```json
{"error":"metrics_unavailable"}
```

每个客户端 IP 每分钟最多请求 120 次；超限返回 `429` 和 `Retry-After`。经过本机或私网反代时按 `X-Forwarded-For` 最后一个有效地址计量；直接暴露的公网对端忽略该头。

## CORS 配置

默认允许 `https://ivanli.cc` 与本地 `http://127.0.0.1:12620`。自托管时可配置：

```dotenv
OCTORILL_PUBLIC_METRICS_CORS_ORIGINS=https://app.example.com,http://127.0.0.1:12620
```

这里只填写 origin，不带路径；接口不启用 credential CORS。该 allowlist 独立于 OctoRill 现有登录接口。
