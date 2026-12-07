# Release 阅读内容与变更依据主题历史

## Lifecycle / Compatibility

- Lifecycle: active。
- 本主题维护跨 Release Feed、详情与日报的内容语义，不替代各视图的交互、时间窗口、快照与全局调度主题。
- `smart`、`release_smart` 等内部名称继续兼容，面向读者的能力名称保持“润色”。

## Replacements / Background

- 旧主题分别关注三态阅读、日报 Markdown 格式和全局任务模型，缺少对正文价值、变更依据与机器材料的共同约束。
- 本主题收口正文编辑与机器材料边界；额外来源区、相关链接流水账与提示式变更子要点不再构成目标内容合同。历史实现与已保存结果仍按各主题的实现文档记录。
- 私有差异依据与公开发布面的隔离属于长期安全边界，记录在 [ADR 0022](../../adr/0022-release-reading-private-evidence-boundary.md)。

## Related Changes

- 阅读输出写入放宽了不影响读者的差异：`reading.version` 按 tag 自身可派生的形式比对（原 tag、去掉一个前导 `v`、最后一个 `/` 或 `@` 分段、仓库或 npm scope 前缀之后的版本尾部、去掉 build 元数据、`x.y.0` 纯发布号的 `major.minor`）并保存 tag 原文，同号但不同标签的预发布、大小写差异（除开头一个 `v` 外不归一化）、日期片段、多出的分段与省略的词后缀记为 `output_contract_invalid`；`machine_materials` 由服务端从冻结证据派生，模型副本只保留 JSON 形状要求；仅版本号的标题按缺省发布。

## References

- [SPEC.md](./SPEC.md)
- [IMPLEMENTATION.md](./IMPLEMENTATION.md)
