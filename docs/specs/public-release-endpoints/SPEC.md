# 公开仓库 Release 外链与 API

> 翻译能力已退役：公开 API 中的 `translated` 字段、`content=translated`、翻译 hydration、翻译 selector 与翻译管理计数由 [翻译能力退役与二态阅读模型](../translation-retirement/SPEC.md) 分阶段取代；原文、润色与公开 Release 读取契约继续有效。

## 背景 / 问题陈述

第三方应用需要直接链接到 OctoRill 页面查看公开仓库更新记录，也需要通过 REST API 获取指定公开仓库的 Release 列表、详情与润色内容；翻译能力已退役。

## 目标 / 非目标

### Goals

- 提供未登录可访问的公开 Release 列表页与详情页。
- 提供未登录 REST API：公开仓库 Release 列表与 tag 详情。
- GitHub public repo 默认可通过 `/:owner/:repo/releases` 访问，不需要用户发布。
- 当前 GitHub viewer-owned personal private repo 可由拥有者登录后显式发布，发布后复用同一个公开 Release 落地页 `/:owner/:repo/releases`；取消发布后匿名访问不得继续暴露该私有仓库内容。
- `/public/:owner/:repo/releases` 作为旧列表路径兼容入口，必须 replace 跳转到 `/:owner/:repo/releases`。
- 未登录用户访问旧 `/:owner/:repo/releases/tag/:tag` 路径时必须通过 SPA replace 跳转到 `/public/:owner/:repo/releases/tag/:tag`；已登录用户仍进入 Dashboard Release 详情。
- 公开 Release 页面页脚展示当前 OctoRill 前端加载版本，并链接到 OctoRill 自身 public-only Release 详情页，登录态不得把该链接切到 Dashboard。
- 首次访问先登记仓库 usage；若本地已有近期刷新且带真实 privacy proof 的公开仓库 metadata 与非草稿 Release 缓存，则直接复用共享缓存返回 ready；若只有近期公开 metadata 但尚无 Release 缓存，则回填 `repo_id` 并返回可重试 pending 响应；若本地无法确认近期公开 metadata，则返回 metadata pending。
- 公开端点与登录用户视图复用同一份仓库级 `repo_releases` 主数据。
- 公开列表页支持 URL 高亮深链：离散模式使用重复的 `highlight=tag:<tag_name>|id:<release_id>`，范围模式使用 `highlight_start` 与 `highlight_end` typed selector 表示当前时间倒序列表中的闭区间；两种模式互斥，端点允许反写，重复目标按同一 Release 去重。
- 单个 URL 最多包含 20 个离散目标。后端一次解析 tag / ID 并返回最多 30 条推荐数据，包含全部已解析目标、连续 segment、内部 gap、双向 cursor、精确命中数与当前 active 序号；前端不得从第一页逐页探测目标。
- `highlight_active` 表示当前导航目标。页面默认聚焦时间线上较新的目标，通过 replace 更新 active URL；显式导航后刷新或详情返回仍定位同一目标。
- 列表 API 支持仅用于无 cursor 目标窗口查询的内部 `focus=id:<release_id>` 或 `focus=tag:<tag>`，供深链首载或同仓库尚未加载目标的显式选择使用；它必须独立于 highlight 参数解析，保证目标周边窗口和分页 cursor 可直接返回。分页请求不得继续携带 focus，未知目标沿用 `release_not_found_or_not_cached`。
- 公开列表统一使用动态高度 window virtualization。内部 gap 接近视口时按方向自动请求并逐步填满，prepend、gap 合并及内容 lane 高度变化必须保持当前阅读锚点。
- 公开 Release 阅读器在 `lg` 及以上视口展示左侧版本目录与右侧详情时间线；窄于 `lg` 时保留单栏公开列表或详情阅读路径，不以横向滚动压缩双栏内容。
- 版本目录与详情时间线呈现同一仓库、同一时间倒序 Release 序列并以同一 `release_id` 对应。两栏各自虚拟化和懒加载可见窗口，但不得建立独立顺序、重复数据缓存或彼此无关的分页序列。
- 同一仓库的无 tag 列表入口与显式 tag 链接属于同一公开 Release 阅读会话。目录选择、详情标题激活及浏览器后退/前进在这些 URL 间切换时，阅读器与当前布局中的滚动列表保持挂载，保留已加载时间线、阅读模式和滚动锚点；已加载目标由现有数据直接定位，不以整块骨架屏或冗余的 `focus` 目标窗口请求重新开始阅读。没有新 document 请求不足以证明该连续性。
- 目录明确选择尚未加载的目标时，立即进入目标 tag URL，保持现有阅读器可见并异步取得目标窗口；数据到达后并入共享序列，再完成同一定位事务。请求失败时保留目标 URL 和已有阅读内容，在阅读器内给出目标加载错误与重试入口；过时响应不得覆盖后续用户选择。
- 仅在首次进入仓库且没有可展示的时间线数据时显示初始骨架。桌面列表与 tag 直达共用与就绪态一致的双栏轮廓：左侧为接近视口高度的目录行，右侧为不同正文高度的多张详情卡片占位；移动端保持对应的单栏轮廓。标题带、阅读器占位与就绪态应保持稳定的空间关系，不以单卡详情或纵向列表骨架冒充桌面阅读器。
- `阅读当前版本` 是目录选中项、详情时间线焦点和显式版本链接的唯一语义。无 tag 的 `/:owner/:repo/releases` 是从最新 Release 开始的稳定浏览入口；首次加载和自然阅读不得改写它。目录的明确选择进入 `/public/:owner/:repo/releases/tag/:tag`；在显式版本链接内，详情时间线的自然阅读可以 replace 当前 tag，使可分享 URL 保持对应当前版本而不累积滚动历史。
- 阅读当前版本的变化由路由变更、目录的明确选择和详情滚动事件驱动；虚拟列表的测量/加载完成只能继续收敛已经由这些事件启动的定位事务，不得自行创建新的选中项或滚动事务。详情时间线优先选择视口内从上到下第一张完整展示的卡片；不存在完整卡片时，选择经过可视区域约 30% 阅读线的卡片。程序化定位期间，目标卡片在落定前不得被经过视口的中间卡片替换为当前版本。
- 页面级原文和润色切换是用户事件；lane 重渲染造成动态高度重测时，必须以当前阅读版本的稳定 `release_id` 作为详情滚动锚点，保护该卡片继续挂载并在测量稳定前保持其相对视口位置，不得因前方卡片高度变化而把当前版本推出视口。
- 目录必须以最小必要滚动将阅读当前版本保持在可见范围。目录项是可访问的版本链接，选中状态不得只靠颜色表达；键盘焦点、粘性标题或焦点动画不得遮挡可操作项。
- 详情卡片的指针进入、键盘焦点和标题激活都必须把该 Release 作为当前阅读版本，并通过同一协调路径更新目录选中项；目录项尚未挂载或不在可视区域时，按稳定 `release_id` 索引挂载并以最小必要滚动露出它。指针悬浮只同步阅读状态，不改写 URL；标题激活继续使用 SPA 导航并保留该目录聚焦事务。滚轮、按下、键盘、卡片进入/聚焦和标题激活等真实用户事件优先于进行中的程序化事务，必须先取消旧动画/重试再传播当前事件；浏览器重挂载造成的静态指针重排不得覆盖明确的导航目标。
- 当 URL 或目录明确选择一个版本时，详情时间线必须先将目标卡片载入并定位。目标卡片已完整处于可用阅读区域时不得改变当前位置；仅在目标不可见或部分可见时按最近距离滚动至完整展示，不居中、不固定顶对齐，也不强制露出前一张卡片的 `3lh`。
- 每次 URL 或目录触发的程序化详情定位在目标卡片上播放约三秒的克制焦点提示：仅使用不改变布局的轮廓、阴影或透明度过渡，并且一次只提示一个卡片。自然滚动只更新目录选中态，不反复播放卡片动画。上述真实用户输入可中断程序化滚动；`prefers-reduced-motion` 下直接呈现最终焦点状态，不播放动画。
- 既有 `highlight`、`highlight_start`、`highlight_end` 与 `highlight_active` 仍表达高亮上下文和导航进度，不得将版本目录或详情时间线过滤成高亮集合。tag 深链的首载必须取得目标周边的时间线窗口，避免任一栏从第一页逐页探测目标。
- 公开列表与公开详情默认展示润色；首屏同时携带原文回退；翻译内容随翻译退役不再读取。
- 公开列表页顶栏使用移动端 28px、桌面端 32px 的 OctoRill 品牌字标。页面级仓库身份使用 owner/avatar 加仓库名，并与 lane selector 置于同一弹性标题带内：宽度足够时同行，无法同时容纳时 selector 整块换至下一行。列表卡片不重复展示仓库身份、card-level lane 或 GitHub 操作，阅读模式仅由页面级 selector 控制。
- 公开 Release 列表仅在页面具有已认证用户会话、该用户 PAT 已配置并校验有效、且反应刷新接口确认该 Release 对当前用户可操作时显示表情反应。匿名访问不得请求 PAT 状态或反应数据；缺失、失效或切换失败的 PAT，以及不在当前用户 release 可见范围内的公开记录，都不得显示可操作的反应按钮。
- 管理后台展示公开端点登记仓库、访问统计、同步状态、共享缓存数据量，并允许删除登记记录。

### Non-goals

- 不为首次访问做请求内 GitHub 拉取。
- 不开放未由拥有者显式发布的私有仓库或用户私有 viewer 状态。
- 不开放组织私有仓库发布。
- 不新增 `/repo/:owner/:repo`。
- 不复制 Release 主数据到 public-only 表。
- 删除公开登记记录时不清理仍被登录用户视图或其他公开登记使用的共享缓存。
- 不新增 `zh-CN` 以外的语言。

## Related ADRs

None

## 接口契约

- `GET /api/public/repos/{owner}/{repo}/releases`
  - Query: `content=original|polished|all`, `include_original=true|false`, `lang=zh-CN`, optional `source=page`, `limit`, `cursor`, `until_cursor`, `direction=older|newer`。
  - 阶段 A 兼容：`content=translated` 仍被接受但返回空翻译内容；阶段 B 移除该值。
  - 离散高亮使用重复的 `highlight=tag:<tag_name>|id:<release_id>`；范围使用 `highlight_start=<selector>&highlight_end=<selector>`；可选 `highlight_active=<selector>`。
  - typed selector 的 `tag:` 值按仓库内精确 tag 匹配，`id:` 值必须为正整数。离散与范围冲突、格式错误、超过 20 个目标或范围端点缺失时不返回 400，而是返回普通最新列表与 `highlight.status=invalid`。
  - `200`: 返回共享缓存列表；高亮响应额外包含 `highlight`、`segments`、`gaps`、`previous_cursor`，列表项包含 `is_highlighted` / `is_active_highlight`。首屏完整项目最多 30 条。
  - 离散目标部分缺失时 `highlight.status=partial`，仍返回已解析目标；范围任一端点缺失时退回普通列表。`highlight.total` 与 `highlight.active_index` 使用页面时间顺序。
  - `202`: 返回 `status=pending_sync`、`reason`、`retry_after_seconds`，并设置 `Retry-After`。
  - `400 unsupported_language`: 非 `zh-CN` 语言。

- `GET /api/public/repos/{owner}/{repo}/releases/tag/{tag}`
  - Query 同列表接口。
  - `200`: 返回共享缓存详情。
  - `202`: 仓库登记或同步尚未完成。
  - `404 release_not_found_or_not_cached`: 仓库已有同步结果但指定 tag 未命中。

- `GET /api/public/repos/{owner}/{repo}/releases/content`
  - Query: `release_ids=<comma-separated ids>`，最多 30 个；`content=polished`，`lang=zh-CN`。
  - 阶段 A 兼容：`content=translated` 返回空翻译内容；阶段 B 移除该值。
  - 只读取当前公开访问上下文中的本地共享缓存，用于虚拟视口 lane hydration；不得触发 GitHub 或 LLM 请求。

- 已认证的公开 Release 列表可调用既有反应接口：
  - 先读取 `GET /api/reaction-token/status`，仅 `configured=true` 且 `check.state=valid` 时启用表情反应。
  - 启用后调用 `POST /api/feed/reactions/refresh` 批量读取当前列表反应，每批最多 100 个 `release_id`；只有响应中返回的 Release 才显示按钮，并通过 `POST /api/release/reactions/toggle` 更新单条记录。列表分页、补 gap 或高亮窗口在请求途中改变时，已发出的有效响应仍按 `release_id` 合并，不能因列表更新而永久丢失控件；非 PAT 的瞬态批次失败独立重试至多三次，且不丢弃同轮已成功的批次。请求必须绑定当前认证会话，用户切换后不得合并旧会话的刷新或切换响应。
  - 以上接口不属于匿名公开页面加载路径；`pat_required`、`pat_invalid` 或 `not_found` 必须隐藏对应反应控件。

- `GET /api/repos/{owner}/{repo}/public-release`
  - 登录会话 required。
  - 返回当前仓库公开 Release 页状态、canonical `public_path`、是否可发布/取消发布。
  - GitHub public repo 返回 `publication_state=github_public`；viewer-owned private repo 未发布返回 `private_owner_unpublished`。

- `POST /api/repos/{owner}/{repo}/public-release`
  - 登录会话 required。
  - 仅允许当前 viewer-owned personal private repo。
  - 创建或更新 `private_owner_published` usage，并按需触发 Release 同步。

- `DELETE /api/repos/{owner}/{repo}/public-release`
  - 登录会话 required。
  - 仅允许当前 viewer-owned personal private repo。
  - 删除 `private_owner_published` usage；共享缓存只在无其他公开 usage、登录用户可见性或 brief 引用时清理。

- `GET /api/admin/public-release-repos`
  - 管理员会话 required。
  - 返回登记仓库、访问计数、同步状态、release 数量、润色 ready/missing 数量。

- `DELETE /api/admin/public-release-repos/{usage_id}`
  - 管理员会话 required。
  - 删除登记记录与统计。
  - 若该 `repo_id` 不再被其他公开登记或登录用户 release 可见性使用，同步清理对应 `repo_releases` 与 release AI 缓存，并在响应中返回 `cache_cleanup`。

## 数据契约

- `public_repo_release_usage` 只保存登记、统计、`repo_id` 映射、同步状态和错误，并通过 `access_kind` 区分 `github_public` 与 `private_owner_published`。
- `private_owner_published` usage 必须记录发布者与发布时间；匿名公开 API 只有在该 usage 存在且未撤销时才可读取私有 repo 的共享 `repo_releases`。
- Release 主数据只写入并读取 `repo_releases`。
- `release_id` 直接复用 `repo_releases.release_id`；selector 解析结果包含原 selector、解析后的 `release_id` / `tag_name` 与时间线 ordinal。
- 普通列表保持既有首载与 cursor 兼容。高亮首载返回按时间顺序扁平化的 `items`，并用 `segments` 描述连续片段、用 `gaps` 描述片段间边界 cursor 与剩余记录数；`until_cursor` 限制内部 gap 请求不得越过相邻 segment。
- 双栏阅读器复用公开 Release 列表的 target-centered window、双向 cursor 和内部 gap 契约；tag 深链不得只读取单条详情后再由任一栏另行分页探测周边 Release。
- 全局 `sync.subscriptions` 将已登记公开仓库纳入现有 repo release queue；没有用户 token 候选时可对公开仓库使用匿名 GitHub REST fallback。

## 验收标准

- Given 未登录用户首次访问公开列表页
  When 仓库尚未缓存
  Then 页面展示等待同步状态并自动重试。

- Given 未登录用户访问 GitHub public repo 的 `/:owner/:repo/releases`
  When 该 repo 尚未由任何用户手动发布
  Then 仍按公开仓库默认流程登记 usage，并返回 ready 或可重试 pending。

- Given 未登录用户访问未发布的 private owner repo `/:owner/:repo/releases`
  When 服务端无法找到有效 `private_owner_published` usage
  Then 不得返回该私有仓库 Release 内容。

- Given private owner repo 已发布
  When 未登录用户访问 `/:owner/:repo/releases`
  Then 可读取同一份共享 `repo_releases` 列表或 pending sync 状态。

- Given private owner repo 取消发布
  When 未登录用户再次访问 `/:owner/:repo/releases`
  Then 不再暴露该私有仓库内容。

- Given 用户访问 `/public/:owner/:repo/releases`
  When 前端路由加载
  Then replace 跳转到 `/:owner/:repo/releases`；`/public/:owner/:repo/releases/tag/:tag` 详情路径不被该跳转拦截。

- Given 未登录用户通过旧 `/:owner/:repo/releases/tag/:tag` 路径打开 Release
  When 路由确认当前访问者未认证
  Then SPA replace 到 `/public/:owner/:repo/releases/tag/:tag`，保留 highlight 与 demo 查询参数且不发起第二次 document 请求；已登录用户继续进入 Dashboard Release 详情。

- Given 未登录用户在移动端访问公开 Release 列表或详情页
  When 页脚可见
  Then 页脚展示 `Version <loadedVersion>`，有效版本号链接到 `/public/IvanLi-CN/octo-rill/releases/tag/<loadedVersion>`，且页面无横向溢出。

- Given 已登录用户点击页脚版本号
  When 跳转到 OctoRill 自身 Release 详情
  Then 页面必须使用 public-only URL 与公开 REST API，不进入 Dashboard release detail。

- Given 第三方调用公开 API 且仓库尚未缓存
  When 请求到达服务端
  Then 响应为 `202 Accepted`，包含 `Retry-After` 与 pending JSON。

- Given 第三方首次调用公开 API 且本地已有近期可信公开仓库 metadata 与共享 Release 缓存
  When 请求到达服务端
  Then 响应为 `200 OK`，并将公开 usage 回填到已知 `repo_id`。

- Given 公开仓库同步完成
  When 未登录页面/API 与登录用户视图读取同一 Release
  Then 内容来自同一条 `repo_releases.release_id` 记录。

- Given 用户打开带重复 typed `highlight` 的公开 Release URL
  When tag 与 ID 目标部分存在、重复或部分缺失
  Then 后端一次解析并按时间排序去重，返回已解析目标、未解析 selector、推荐 segments 与高亮标记，前端不得遍历普通分页寻找目标。

- Given 用户打开带 typed `highlight_start` 与 `highlight_end` 的公开 Release URL
  When 两端存在且书写顺序相反或范围超过窗口上限
  Then 后端按当前时间倒序归一化为含首尾闭区间，返回精确总数与最多 30 条窗口；后续 cursor 请求继续返回连续数据并保持高亮。

- Given 高亮窗口已经渲染
  When active 目标高度不超过可用视口
  Then 页面完整展示 active 卡片，并在不牺牲 active 完整性的前提下尽量容纳更多相邻高亮卡；超高卡片按顶部对齐。

- Given 虚拟列表发生 older/newer 追加、内部 gap 填充或 lane 高度变化
  When 数据与测量结果合并
  Then 高亮上下文不丢失，当前锚点无明显跳动，虚拟 DOM 只保留视口与 overscan 行，移动端没有横向溢出。

- Given 用户以 `lg` 或更宽视口打开公开 Release 列表或 tag 详情链接
  When 数据就绪
  Then 页面在一个阅读器中显示左侧版本目录和右侧详情时间线；两栏按同一时间倒序 Release 序列对应，但各自只渲染视口与 overscan 项。

- Given 用户以窄于 `lg` 的视口打开同一公开 Release 页面
  When 页面渲染
  Then 页面保留单栏列表或详情阅读路径，没有双栏横向挤压或横向滚动。

- Given 用户首次进入无缓存的公开列表或 tag 链接
  When 首批 Release 请求仍未完成
  Then 桌面端显示与实际阅读器宽度、高度和双栏比例相符的目录与多卡片骨架；窄于 `lg` 时显示单栏骨架，两种入口不因是否有 tag 而切换到不同布局。

- Given 同一仓库的公开列表或 tag 阅读器已经就绪
  When 用户从目录点击已加载版本、从详情标题激活版本，或在浏览器历史中返回相邻的列表/tag URL
  Then URL 按导航语义更新，原阅读器和当前布局中的滚动列表 DOM 保持挂载，已加载时间线、阅读模式及滚动锚点连续；切换期间不出现初始骨架，已加载目标不再发起冗余的 `focus` 目标窗口请求，并按既有定位规则完成聚焦。

- Given 用户从版本目录选择尚未加载的目标
  When 目标窗口请求仍在进行、失败或晚于另一项选择返回
  Then 目标 tag URL 立即生效，旧时间线持续可读；成功响应并入同一序列后定位，失败时在阅读器内提供目标错误和重试且保留 URL 与已有内容，过时响应不覆盖较新的选择。

- Given 用户打开 `/public/:owner/:repo/releases/tag/:tag`
  When 目标 Release 与其周边窗口加载完成
  Then 目录选中该版本，详情时间线以目标为阅读当前版本；目标已完整可见时当前位置保持不变，否则只按最近距离滚动到完整展示；目标卡片播放一次约三秒的焦点提示。

- Given 用户从版本目录明确选择一个版本
  When 路由与详情时间线更新
  Then 浏览器进入该版本的 public-only tag 链接，详情时间线定位其卡片并播放一次焦点提示；目录与详情不会在定位过程中因中间卡片短暂可见而选择其他版本。

- Given 用户从无 tag 的 `/:owner/:repo/releases` 浏览入口开始阅读
  When 初始最新 Release 载入或详情时间线发生自然滚动
  Then 目录选中阅读当前版本，但页面保持无 tag 的浏览入口 URL。

- Given 用户将指针悬浮在详情时间线中的 Release 卡片上
  When 该卡片已挂载
  Then 该 Release 成为阅读当前版本，目录对应项被按需挂载、最小滚动露出并以 `aria-current` 表达；悬浮不改写 URL。

- Given 用户聚焦详情卡片或点击其标题
  When 目录当前可视区域没有对应项，或对应项尚未被虚拟列表挂载
  Then 目录通过共享的 Release ID 顺序找到并露出对应项；标题点击保持 SPA 路由，不因父级用户交互取消而丢失目录聚焦。

- Given 用户正在显式 tag 链接的详情时间线中自然阅读另一张卡片
  When 可见性规则确定新的阅读当前版本
  Then 目录以最小必要滚动保持该版本可见，当前 tag 使用 replace 更新，且不产生额外的浏览历史项或三秒焦点动画。

- Given 详情时间线中没有完整展示的卡片
  When 一张卡片经过可视区域约 30% 的阅读线
  Then 该卡片成为阅读当前版本；若存在完整展示的卡片，则以最上方完整卡片优先。

- Given 版本目录和详情时间线需要继续加载 older、newer 或内部 gap 数据
  When 任一虚拟视口接近其已加载边界
  Then 页面通过共享的 Release ID 序列扩展对应窗口，保持当前阅读版本和两栏的阅读锚点，不重复从第一页探测目标。

- Given URL 或目录触发程序化详情定位
  When 用户开启减少动态效果，或在定位/动画期间滚轮、按下、聚焦卡片、点击标题或使用键盘
  Then 减少动态效果时直接呈现最终焦点状态；用户输入立即中断未完成的程序化移动，且页面继续保持可操作。

- Given 公开 Release 列表已加载
  When 宽度足以容纳仓库标题与页面级 lane selector
  Then 标题带展示 owner/avatar 与仓库名，两者和 selector 位于同一行，桌面端顶栏 OctoRill 字标高度为 32px。

- Given 公开 Release 列表在 390px 移动视口渲染
  When 标题与 selector 无法同时容纳
  Then selector 整块显示在标题下方，仓库名最多显示两行并在必要时使用保留尾部的中间省略，字标高度为 28px，页面没有横向溢出。

- Given 公开 Release 列表已加载多条记录
  When 用户阅读页面级标题带与任一 Release 卡片
  Then 仓库身份、lane selector 与 GitHub 外链只在标题带或顶栏出现；卡片仅呈现 Release 标题、时间与对应内容。

- Given 用户在公开 Release 列表切换页面级 lane
  When 列表卡片在虚拟视口内重渲染
  Then 所有卡片同步使用该 lane，卡片自身不提供局部 lane 覆盖。

- Given 未登录用户，或已登录但未配置/未通过校验的 PAT，访问公开 Release 列表
  When 列表渲染完成
  Then 页面不显示表情反应；未登录路径不得请求 PAT 状态或反应刷新接口。

- Given 已登录用户且其 PAT 已配置并校验有效，访问公开 Release 列表
  When PAT 状态确认后
  Then 仅对反应刷新接口确认可操作的卡片显示表情反应，批量刷新按至多 100 个 Release 分段，并可独立提交反应切换。

- Given 已登录用户打开一个不在其 release 可见范围内的公开仓库链接
  When PAT 有效但反应刷新接口不返回该 Release
  Then 页面不得显示该记录的表情反应，避免提供会返回 `not_found` 的操作。

- Given 管理员删除公开登记记录
  When 下一轮全局同步运行
  Then 该仓库不再因公开 usage 被纳入同步；若无其他公开登记或登录用户视图使用，则共享 Release 与 AI 缓存被清理，否则缓存保留。

## Visual Evidence

本功能的视觉证据只覆盖用户和管理员能看见的界面状态：首次访问等待、公开列表桌面端、公开列表移动端、公开详情移动端极端文本、管理后台登记与删除确认。REST API 的状态码、`Retry-After`、缓存复用和清理策略由自动化测试覆盖，不纳入截图证据。

- source_type: `ui_demo`
  target_program: `mock-only`
  capture_scope: `browser-viewport`
  requested_viewport: `1440x1000`
  captured_viewport: `1440x1000`
  viewport_strategy: `browser-viewport-override`
  sensitive_exclusion: `N/A`
  submission_gate: `pending-owner-approval`
  story_id_or_title: `public-release-highlight-discrete`
  state: `public-release-header-layout-desktop`
  evidence_note: 验证 32px 顶栏 OctoRill 字标与右侧 GitHub 按钮保持平衡，owner/avatar 加仓库名和页面级原文/润色 selector 在同一标题行；列表卡片不重复展示仓库身份、lane 或 GitHub 操作。
  image:
  ![公开 Release 标题带桌面布局](./assets/public-release-header-layout-desktop.png)

- source_type: `ui_demo`
  target_program: `mock-only`
  capture_scope: `browser-viewport`
  requested_viewport: `390x844`
  captured_viewport: `390x844`
  viewport_strategy: `browser-viewport-override`
  sensitive_exclusion: `N/A`
  submission_gate: `pending-owner-approval`
  story_id_or_title: `public-release-highlight-range`
  state: `public-release-header-layout-mobile`
  evidence_note: 验证 28px 顶栏字标、owner/avatar 加仓库名和标题下方整块换行的页面级 lane selector 与内容简化后的 Release 卡片能在移动端共存，且无横向溢出。
  image:
  ![公开 Release 标题带移动布局](./assets/public-release-header-layout-mobile.png)

- source_type: `ui_demo`
  target_program: `mock-only`
  capture_scope: `browser-viewport`
  requested_viewport: `1440x1000`
  captured_viewport: `1440x1000`
  viewport_strategy: `browser-viewport-override`
  sensitive_exclusion: `N/A`
  submission_gate: `pending-owner-approval`
  story_id_or_title: `public-release-highlight-discrete` with `d_persona=member`
  state: `public-release-reactions-enabled-desktop`
  evidence_note: 验证已认证且 PAT 有效的 member 场景会在每张 Release 卡片底部显示 6 个表情反应；标题带仍保持唯一仓库身份和页面级 lane，桌面端无横向溢出。
  image:
  ![公开 Release 有效 PAT 表情反应桌面状态](./assets/public-release-reactions-member-desktop.png)

- source_type: `ui_demo`
  target_program: `mock-only`
  capture_scope: `browser-viewport`
  requested_viewport: `390x844`
  captured_viewport: `390x844`
  viewport_strategy: `browser-viewport-override`
  sensitive_exclusion: `N/A`
  submission_gate: `pending-owner-approval`
  story_id_or_title: `public-release-highlight-discrete` with `d_persona=member`
  state: `public-release-reactions-enabled-mobile`
  evidence_note: 验证 member 有效 PAT 场景在移动端持续显示反应，28px 字标、标题下方页面级 lane 与卡片内容无横向溢出。
  image:
  ![公开 Release 有效 PAT 表情反应移动状态](./assets/public-release-reactions-member-mobile.png)

- source_type: `storybook_canvas`
  target_program: `mock-only`
  capture_scope: `browser-viewport`
  requested_viewport: `1750x1216`
  viewport_strategy: `storybook-default`
  sensitive_exclusion: `N/A`
  submission_gate: `pending-owner-approval`
  story_id_or_title: `public-publicreleasepage--release-list`
  state: `release-list-desktop`
  evidence_note: 验证无高亮参数时普通 Release 卡片保持原有页面样式，首屏按时间倒序展示多条记录，没有额外的高亮包装样式。
  image:
  ![公开 Release 列表桌面状态](./assets/public-release-list-desktop.png)

- source_type: `storybook_canvas`
  target_program: `mock-only`
  capture_scope: `browser-viewport`
  requested_viewport: `1440x1000`
  viewport_strategy: `browser-resize-fallback`
  sensitive_exclusion: `N/A`
  submission_gate: `approved`
  story_id_or_title: `public-publicreleasepage--discrete-highlight`
  state: `discrete-highlight-desktop`
  evidence_note: 验证 URL 中三个 tag/ID 混合离散目标由同一个列表请求返回并同时进入视口；active 目标使用最强的轮廓与阴影，高亮组保持次一级描边，其余卡片通过更弱文字层级退后，右下导航精确显示 `2 / 3`。
  image:
  ![公开 Release 离散高亮桌面状态](./assets/public-release-highlight-discrete-desktop.png)

- source_type: `storybook_canvas`
  target_program: `mock-only`
  capture_scope: `browser-viewport`
  requested_viewport: `390x844`
  viewport_strategy: `browser-resize-fallback`
  sensitive_exclusion: `N/A`
  submission_gate: `approved`
  story_id_or_title: `public-publicreleasepage--small-range-highlight`
  state: `small-range-highlight-mobile`
  evidence_note: 验证短连续范围会在同一移动视口内保留多张高亮卡片；active 目标使用最强轮廓与阴影，相邻高亮卡保持次级描边，非高亮卡片文字与边界明显弱化，右下导航精确显示 `3 / 4`。
  image:
  ![公开 Release 短范围移动状态](./assets/public-release-highlight-small-range-mobile.png)

- source_type: `storybook_canvas`
  target_program: `mock-only`
  capture_scope: `browser-viewport`
  requested_viewport: `390x844`
  viewport_strategy: `browser-resize-fallback`
  sensitive_exclusion: `N/A`
  submission_gate: `approved`
  story_id_or_title: `public-publicreleasepage--large-range-highlight`
  state: `large-range-highlight-mobile`
  evidence_note: 验证较长连续范围保留时间线滚动上下文，active 目标按显式 selector 锁定为 `8 / 12`；当前卡片使用最强轮廓与阴影，其余非高亮记录在同一视口内仍明显降权，移动端继续保持导航和无横向溢出。
  image:
  ![公开 Release 长范围移动状态](./assets/public-release-highlight-large-range-mobile.png)

- source_type: `storybook_canvas`
  target_program: `mock-only`
  capture_scope: `browser-viewport`
  requested_viewport: `1600x1400`
  viewport_strategy: `browser-resize-fallback`
  sensitive_exclusion: `N/A`
  submission_gate: `approved`
  story_id_or_title: `public-publicreleasepage--highlight-state-gallery`
  state: `highlight-state-gallery-desktop`
  evidence_note: 作为这轮唯一新增视觉证据，直接并排展示普通态、非高亮弱化态、高亮态与当前高亮态，用同一张卡片内容校对层级是否一眼可分。
  image:
  ![公开 Release 卡片高亮层级 Gallery](./assets/public-release-highlight-state-gallery-desktop.png)

- source_type: `storybook_canvas`
  target_program: `mock-only`
  capture_scope: `browser-viewport`
  requested_viewport: `390x844`
  viewport_strategy: `browser-resize-fallback`
  sensitive_exclusion: `N/A`
  submission_gate: `approved`
  story_id_or_title: `public-publicreleasepage--partial-range-highlight`
  state: `partial-range-highlight-mobile`
  evidence_note: 验证范围端点部分解析时页面退回普通最新列表，并以状态文案明确提示未找到的目标；移动端页头、lane 与首屏列表布局保持完整。
  image:
  ![公开 Release 部分解析移动状态](./assets/public-release-highlight-partial-mobile.png)

- source_type: `storybook_canvas`
  story_id_or_title: `public-publicreleasepage--pending-sync`
  state: `public-page-pending-sync-mobile`
  evidence_note: 验证 390px 移动端首次访问公开 Release 页面且仓库尚未缓存时，页面使用面向用户的中文等待文案，不暴露 API message 或 reason code；状态胶囊展示“同步排队中 · 约 60s 后重试”，并提供手动重试入口；页头 GitHub 入口使用外链图标并指向当前仓库 Releases 页面，页脚 GitHub 入口使用 GitHub 图标并指向当前仓库根路径，页脚贴在短内容页面底部。
  image:
  ![公开 Release 等待同步状态](./assets/public-release-evidence-pending-mobile-v8.png)

- source_type: `storybook_canvas`
  story_id_or_title: `public-publicreleasepage--owned-public-cache-ready`
  state: `public-owned-repo-cache-ready`
  evidence_note: 验证 public owned repo 在本地已具备可信公开 metadata 且共享 `repo_releases` 已缓存时，canonical `/:owner/:repo/releases` 首访直接展示 ready 列表；页面标题、卡片 repo identity 与 GitHub 跳转都指向 `IvanLi-CN/tuckmark`，且不会误落入“Release 数据同步中”等待卡。
  image:
  ![public owned repo 首访直接复用共享 Release 缓存](./assets/public-release-evidence-owned-public-ready-v1.png)

- source_type: `storybook_canvas`
  story_id_or_title: `public-publicreleasepage--release-list`
  state: `public-release-list-desktop`
  evidence_note: 验证桌面端公开列表页在标题带展示 owner/avatar、仓库名和页面级原文/润色切换器；卡片仅保留版本标题、发布时间/tag 与内容，不重复显示 repo identity、card-level lane 或 GitHub 操作。
  image:
  ![公开 Release 列表页桌面端](./assets/public-release-evidence-list-desktop-v8.png)

- source_type: `storybook_canvas`
  story_id_or_title: `public-publicreleasepage--release-list`
  state: `public-release-list-mobile`
  evidence_note: 验证 390px 移动端公开列表页中页面级 lane 切换器、内容简化后的 Release 卡片、正文展示和长内容继续滚动能在窄屏共存，且无横向溢出。
  image:
  ![公开 Release 列表页移动端](./assets/public-release-evidence-list-mobile-v8.png)

- source_type: `storybook_canvas`
  story_id_or_title: `public-publicreleasepage--long-repo-and-tag-detail`
  state: `public-release-detail-mobile-edge`
  evidence_note: 验证 390px 移动端公开详情页的最终布局：页头 LOGO 高度为 28px，右上角 GitHub 按钮使用外链图标打开仓库 Releases 页面；正文区把头像、项目名、时间/tag 作为仓库信息组，超长 repo full name 最多显示两行，必要时使用保留尾部的中间省略，超长 tag 仍按既有策略处理，仓库名与日期行无额外垂直空隙；右侧小尺寸原文/润色选择器固定尺寸且右端对齐，短内容时页脚贴底并保留指向仓库根路径的 GitHub 入口，全页无横向溢出。
  image:
  ![公开 Release 详情页移动端极端文本](./assets/public-release-evidence-detail-mobile-edge-v8.png)

- source_type: `storybook_canvas`
  story_id_or_title: `public-publicreleasepage--long-repo-and-tag-detail`
  state: `public-release-footer-version-link-mobile`
  evidence_note: 验证 390px 移动端公开详情页的页脚在超长 repo/tag 场景下仍展示 GitHub 入口与 `Version v2.29.0`，版本号链接到 OctoRill 自身 public-only Release 详情页，且全页无横向溢出。
  image:
  ![公开 Release 页脚版本详情链接](./assets/public-release-footer-version-link-mobile.png)

- source_type: `storybook_canvas`
  story_id_or_title: `admin-publicreleaserepomanagement--default`
  state: `admin-public-release-repos-delete-confirmation`
  evidence_note: 验证管理后台展示 ready/pending 登记仓库、API/页面访问统计、Release/润色数据量，并在删除前说明若无其他使用方会清理共享 Release 与 AI 缓存。
  image:
  ![管理后台公开端点仓库删除确认](./assets/public-release-evidence-admin-v1.png)

- source_type: `ui_demo`
  target_program: `mock-only`
  capture_scope: `browser-viewport`
  sensitive_exclusion: `N/A`
  submission_gate: `approved`
  route: `/public/IvanLi-CN/octo-rill/releases`
  final_url: `/IvanLi-CN/octo-rill/releases`
  viewport: `1440x1000`
  state: `legacy-public-release-route-redirect`
  evidence_note: 验证旧 `/public/:owner/:repo/releases` 列表路径不再进入前端 404，而是 replace 到 canonical `/:owner/:repo/releases` 并展示公开 Release 落地页；public-only tag 详情路由语义不受此截图覆盖，由路由测试覆盖。
  image:
  ![公开 Release 旧列表路径跳转到 canonical 落地页](./assets/public-release-legacy-redirect-browser-1440x1000.png)

- source_type: `ui_demo`
  target_program: `mock-only`
  capture_scope: `browser-viewport`
  requested_viewport: `1440x1000`
  captured_viewport: `1440x1000`
  viewport_strategy: `browser-viewport-override`
  sensitive_exclusion: `N/A`
  submission_gate: `approved`
  route: `/public/octo-demo/release-lab/releases/tag/v2.30.0?demo=public-release-ready&d_controls=hidden`
  state: `public-release-same-repo-hot-switch-desktop`
  evidence_note: 展示同仓库公开 tag 热切换后的目录与详情双栏布局及选中版本；跨路由 Playwright 和 MutationObserver 验证阅读器/滚动容器 DOM 连续、未插入初始骨架，且已加载目标未发出冗余 focus 请求。
  image:
  ![公开 Release 同仓库热切换桌面状态](./assets/public-release-reader-hot-desktop-1440x1000.png)

- source_type: `ui_demo`
  target_program: `mock-only`
  capture_scope: `browser-viewport`
  requested_viewport: `390x844`
  captured_viewport: `390x844`
  viewport_strategy: `browser-viewport-override`
  sensitive_exclusion: `N/A`
  submission_gate: `approved`
  route: `/public/octo-demo/release-lab/releases/tag/v2.30.0?demo=public-release-ready&d_controls=hidden`
  state: `public-release-same-repo-hot-switch-mobile`
  evidence_note: 展示热切换后的移动端单栏 Release 时间线与阅读模式标题带；浏览器验证页面无横向溢出，路由切换连续性由同仓库导航回归覆盖。
  image:
  ![公开 Release 同仓库热切换移动状态](./assets/public-release-reader-hot-mobile-390x844.png)

- source_type: `ui_demo`
  target_program: `mock-only`
  capture_scope: `browser-viewport`
  requested_viewport: `1440x1000`
  captured_viewport: `1440x1000`
  viewport_strategy: `browser-viewport-override`
  sensitive_exclusion: `N/A`
  submission_gate: `approved`
  route: `/public/octo-demo/release-lab/releases/tag/v2.30.0?demo=public-release-ready&d_controls=hidden`
  state: `public-release-cold-skeleton-desktop`
  evidence_note: 展示冷启动骨架与桌面就绪态一致的双栏比例、接近视口高度的版本目录和多张不同内容高度的详情占位。
  image:
  ![公开 Release 桌面端冷启动骨架](./assets/public-release-cold-skeleton-desktop-1440x1000.png)

- source_type: `ui_demo`
  target_program: `mock-only`
  capture_scope: `browser-viewport`
  requested_viewport: `390x844`
  captured_viewport: `390x844`
  viewport_strategy: `browser-viewport-override`
  sensitive_exclusion: `N/A`
  submission_gate: `approved`
  route: `/public/octo-demo/release-lab/releases/tag/v2.30.0?demo=public-release-ready&d_controls=hidden`
  state: `public-release-cold-skeleton-mobile`
  evidence_note: 展示移动端单栏冷启动卡片骨架与就绪阅读路径一致，视口内无横向溢出。
  image:
  ![公开 Release 移动端冷启动骨架](./assets/public-release-cold-skeleton-mobile-390x844.png)
