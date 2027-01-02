# 产品传输契约

## 当前入口与目标边界

当前 Rust Backend 提供 [OnlyAlpha CLI](../cli.md)。[常驻宿主](../cli.md#常驻宿主与批处理)通过部署管道调用共享应用层。管道帧只用于可信本机进程间通信，不是 Web 或 Agent 的产品接口。已接入[回环 HTTP v1 与 OpenAPI 导出](../cli.md#本机-http-与契约导出)。同一监听器可启用 [MCP 工具](../cli.md#本机-mcp)。WebSocket 服务待接入。仓库现有 [contracts](../../contracts/) 中的资产 Schema 和插件 WIT 各自服务原有边界，不能用于推断产品路由。

按 [ADR 0157](../adr/0157-rust-backend-root-layout.md) 和[工作台设计](web-workbench.md)，以下是各入口的职责。具体路径、操作名、字段、状态码、限额和版本随真实服务发布。文档示例、内部操作名和历史测试输入均不能作为可调用接口。

| 入口 | 用途 | 契约来源 |
| --- | --- | --- |
| 版本化 HTTP | Web 和命令行客户端发出正式命令，查询原操作、任务、报告和快照 | Axum 实际路由、公开 DTO、认证要求、媒体类型和错误映射。Utoipa 导出 OpenAPI 3.1 |
| 版本化 WebSocket | 需要连续更新时传递行情、订阅控制、任务或账户变化提示。无交易命令 | Rust 双向公开消息类型与实际 Serde 编码。Utoipa 单独导出只含模型的 OpenAPI 文档，会话、顺序、覆盖位置与恢复规则随协议定义 |
| MCP | Agent 执行明确获准的研究操作 | 显式登记的工具及其输入输出，复用同一应用层业务操作、准入与授权。不得授予实盘权限 |

HTTP 和 WS 的 Web 客户端均由 Orval 从正式输入生成 TypeScript 类型与 Zod 模型。HTTP 同时生成 Fetch 请求函数。不得给 WS 伪造 HTTP 路由，或把 Worker 控制帧、检查点、数据库记录和交易所原始报文直接公开。生成代码不是第二份契约。

## 正式操作与查询

- 创建命令按认证主体、命令类型、原身份和精确意图核对。只有同一主体、同一命令类型、同一命令身份和同一意图的重复投递才归并到原事实。复用身份改变意图应报告冲突。用户明确发起的新一轮实验即使参数相同，也不能仅按参数合并。查询不触发新工作。结果未知时保留原身份，区分确定未受理的观察时点、仍在途、无权查询和读取失败。
- [手工回测](../manual-backtest-strategy-validation.md)的准备、确认启动、取消准备和取消已受理任务有不同的身份要求。准备可以先于 Run 独立存在。取消准备与确认竞争时，原 Run 已受理的返回必须能与取消记录区分。确认响应丢失后只查原受理，不能自动再发。适配器不能用一个布尔成功值吞掉这些差异。
- 任务查询区分原 Run、当前 Attempt、终态和正式发布。按[原子发布契约](../postgresql-job-publication.md)读取指定发布与成员，独立报告缺失、损坏、暂时读失败和不匹配。研究报告、统计和明细按精确身份只读，不接受文件路径。游标绑定排序、过滤、范围及固定版本。失效后重建基线。
- 受保护接口按操作核验主体、Source 和资源权限，覆盖查询、导出、命令、升级、订阅、恢复和实际投递。拒绝访问不得暴露其他主体的资源是否存在。认证失效返回可判别的协议错误，不将命令重定向到登录页。代理与认证续期不代发写请求。

## HTTP v1

[OpenAPI 原件](../../contracts/http/openapi.json)由实际路由导出。每个请求都需要一个 Bearer 凭据。只接受版本化路径和规定方法，不接受查询字符串、压缩正文或多个凭据。GET 正文必须为空。POST 须提供单一 `application/json`，可指明 UTF-8，限 1 MiB，读正文最多 5 秒。拒绝位置数组、未知字段、重复键及尾随内容。响应为 JSON，错误只有 `code` 字段。

| 结果 | 语义 |
| --- | --- |
| 200 | 以返回的准备、回执、状态或固定发布为准。取消记录只证明取消请求已记录 |
| 400、408、413、415 | 输入格式、读取超时、大小或媒体类型错误 |
| 401、403 | 未认证，或无权查证资源。不能据此断言资源存在 |
| 404、405、422 | 路径、方法或所请求的能力不可用。回测市场、标的与所选模型必须匹配 |
| 409 | 冲突、缺证、完整性或发布引用不符，按稳定错误码区分 |
| 503 | 暂不可用、超预算或结果未知。先查原命令，不自动重发 |

研究按原准备 ID 查回冻结状态，按创建命令 ID 查回原回执。观察窗为 UTC 纳秒左闭右开。报告请求固定 Run、发布指纹和成员名，`content` 保留该成员经核验的原始 JSON 文本。现货和 USD-M 线性永续回测统计按同一发布的尝试和完整账务复核，金额以定点字符串交付。可空字段显式传 null。提交与恢复步骤见[回测客户端](../cli.md#回测客户端)。

### 私有因子操作

下表各路径均使用 POST，位于 `/v1/factors/`。所有者使用独立的 `factor_owner` HTTP 凭据。提案服务使用 `factor_proposer`，可单独启用 MCP。普通 `observe`、`operate` 凭据无权调用。配置见[本机 HTTP](../cli.md#本机-http-与契约导出)。正文不能指定调用者、所有者或明文令牌。

| 路径 | 凭据 | 操作与查回 |
| --- | --- | --- |
| `grants`、`grants/revoke` | 所有者 | 授予指定服务有期限和额度的提案权，或按授权 ID 撤销 |
| `grants/lookup` | 所有者 | 传原命令 ID 和对应的 `action`（`GRANT` 或 `REVOKE`），查回授权指纹及当前撤销状态 |
| `proposals/bases` | 提案服务 | MCP `read_factor_bases`，按 `session_id` 读因子 ID 与四项编辑基线 |
| `proposals` | 提案服务 | MCP `stage_factor_proposal`，传原事件、候选和四项基线，返回登记命令与提案指纹 |
| `proposals/lookup` | 提案服务 | MCP `observe_factor_proposal`，按本授权的登记命令查回原指纹 |
| `proposals/review` | 所有者 | 按原登记命令复核原文、规范表达式、输入、事件与基线 |
| `confirmations`、`confirmations/lookup` | 所有者 | 按提案指纹确认草稿。查回只传原确认命令 ID |
| `publications`、`publications/lookup` | 所有者 | 发布须绑定原确认命令、因子 ID 和提案、草稿、展示指纹。查回同时传原发布和原确认命令 ID |

部署方在业务报文外安全分发 `oa-proposal-v1.<授权 UUID v4>.<32 个随机字节的小写十六进制>`。部署配置与授权请求中的摘要均取完整令牌文本的 SHA-256。所有者在授权请求中指定 `service_subject`、`credential_sha256`、`proposal_limit`（1 至 100）和未来的 `expires_at_unix_ms`（十进制字符串）。服务只能使用与其服务名和摘要一致的有效授权。提案登记与撤销按授权串行，基线和提案查回在交付前重新检查当前授权。撤销或到期阻止服务后续使用，已登记的提案仍可由本人复核。

每次写入使用独立的 `command_id`。响应丢失时按原命令查回，拒绝或缺证不能推断写入失败。确认和发布是两次人工决定，均不构建、执行研究或授予交易资格。基线和续版规则见[私有因子](../private-factor-authoring.md#在已发布因子上继续修订)。

### 因子构建申请

[构建申请和查询](../cli.md#申请构建与查回证书)只接受独立的 `factor_build` 凭据。HTTP 与 MCP 复用同一应用操作，均按当前主体重开原确认与发布。凭据不能发布、签发证书、提交作业或取得行情权限。只有独立 Builder 可以写入原[构建请求](../../database/postgres/migrations/0079_factor_build_requests.sql)。查询只读，申请在本次调用中执行，认证结果由独立读连接复核。

以原修订、精确请求参数和构建环境定位同一请求。默认参数与显式填写默认值分别保留原请求身份。返回的 `requested_parameters_fingerprint` 标识参数覆盖，`parameters_fingerprint` 标识生效值。修订或指定的工件不符返回 `CONFLICT`，没有独立认证用例时返回 `UNSUPPORTED_CERTIFICATION`。换工件须明确选择新的构建环境。

| state | 可证明的事实 |
| --- | --- |
| `NOT_OBSERVED` | 当前快照未见记录，可能仍有未提交的事务，不能推定未受理 |
| `BUILDING` | 已登记待认证请求，包含发布时登记的默认参数请求。不能由此推断有进程在执行 |
| `FAILED` | 同一环境下的认证失败已提交，`failure_code` 为 `FACTOR_CERTIFICATION_FAILED` |
| `READY` | 原程序、证书及构建证明均已核对，`certificate` 与 `validate_factor` 返回结构一致 |

只有 FAILED 返回非空失败码，只有 READY 返回非空证书。缺证、损坏、无权限或暂时读取失败均按接口错误交付。结果未知时只查原申请。

### 研究发布的只读分析

HTTP v1 与 MCP 使用相同的只读操作和结果结构。单项引用只含本人研究的 `run_id` 和 `publication_fingerprint`。每一份都须核对当前来源授权、同一成功尝试及全部四件原件，交付前再次查证。失权、缺证、读取失败或指纹不符时整次失败，不能省略某项后继续对照。

| HTTP POST | MCP 工具 | 请求和结果 |
| --- | --- | --- |
| `/v1/research/analysis` | `research_analysis` | 直接传单项引用。`TIME_SERIES_SIGNAL_ANALYSIS_V1` 返回 `publication`、开发段确定的 `boundaries` 和分段的 `samples` |
| `/v1/research/correlations` | `research_correlations` | `runs` 包含 2 至 8 项，Run 不重复。`TIME_SERIES_FACTOR_CORRELATIONS_V1` 按请求顺序返回 `publications`，在 `pairs` 中每两项对照一次，最多 28 对 |
| `/v1/research/decay` | `research_decay` | `runs` 含 2 至 8 份不同周期的研究。`TIME_SERIES_HORIZON_DECAY_V1` 返回最短周期的 `baseline_run_id` 和按周期升序的 `horizons` |
| `/v1/research/compare` | `compare_research` | `left`、`right` 各一个引用，Run 不重复。`TIME_SERIES_RESEARCH_COMPARISON_V1` 返回两份报告、有效参数、差异项与可比性 |

发布摘要标明因子、修订、参数与计算图指纹、标的、原行情窗口、预热行数及标签跨度。每对用 `left_run_id` 和 `right_run_id` 标识。标的、原窗口或有序来源修订与逐段范围不同，`input_differences` 依次列出适用的 `instrument_id`、`window`、`sources`，该对 `samples` 为空。可比时差异清单为空，按[单标的研究分析](../research.md#单标的研究分析)返回两段结果。时间、计数与精确数值为十进制字符串。分析不返回原始信号、标签或凭据，不产生新发布或准入资格。

多周期对照重复周期时拒绝请求，信号、定义或样本不匹配时返回冲突。版本对照保留两份完整摘要。两侧有效参数以规范 JSON 字符串交付，`changed_parameters` 列出变化、增加或删除的参数名。`definition_differences` 标明因子、修订、参数和图的变化。输入条件不一致时 `comparable=false`，`input_differences` 列出原因。两种查询的分段统计、可空值与 `change` 口径见[多周期与版本对照](../research.md#多周期与版本对照)。

### 组合查询与衔接

沿用研究发布逐项授权与原件复核。两项只读查询都需要 `components`，其中包含 2 至 8 个不同 Run 的引用。每项在 `run_id` 和 `publication_fingerprint` 外增加以下字段。

- `alias` 在本组合中唯一，区分大小写。首字符为 ASCII 字母或下划线，后续还可用数字，总长最多 32 个字符。
- `weight` 为规范十进制字符串，最多 18 位小数。正数省略正号，禁止尾零、指数与零权重。全部绝对值之和必须精确等于 1。

`POST /v1/research/blend` 或 MCP `research_blend` 返回 `method=TIME_SERIES_FACTOR_BLEND_V1`、`configuration_fingerprint`、组合报告 `combination` 和按别名升序排列的 `components`。每项含别名、权重、发布摘要 `publication` 及同样本分析 `analysis`。指纹为有序数组 `[method, entries]` 的规范 JSON 字节的 SHA-256，`entries` 为返回的成员逐项去除 `analysis`。仅改变请求顺序不改变指纹。标的、窗口、有序来源或预测周期不同或分段无交集时返回冲突。数值含义见[多因子组合与同样本对照](../research.md#多因子组合与同样本对照)。

`POST /v1/strategies/compare-blend` 或 MCP `compare_strategy_blend` 还需 `configuration_fingerprint`、`strategy_id` 和 `strategy_revision_fingerprint`。原配置与复算指纹不同则返回冲突。核对本人策略原修订后，`differences` 列出适用的 `market`（市场或标的不符）、`entry_point`（定时入口）、`configuration`（与策略冻结的组合不同）、`aliases`（别名集合不同）、`weights`（方向或数值不同）、`bindings`（因子、参数或图不符）。入口与别名一致时，`comparisons` 列出逐项核对结果。仅全部匹配时 `all_matched=true`，`handoff` 含原策略 ID、修订指纹和按别名固定的研究引用 `research`，否则为 null。检查不授予回测来源权限，不提交准备或执行命令，不替代回测后的逐分钟联合复核。

### 保存与查询组合版本

下表各接口均使用 POST，路径相对于 `/v1/research/blends/`。只处理当前主体的组合。保存前以原研究复算组合，读取时按当前凭据逐项复核原来源和发布。任一项缺证或无权访问，整次拒绝。

| 路径 | MCP 工具 | 权限 | 请求字段 |
| --- | --- | --- | --- |
| `save` | `save_research_blend` | `operate` | `command_id`、`blend_id`、`expected_revision_fingerprint`、`configuration_fingerprint`、原请求的 `components` |
| `observe` | `observe_research_blend` | `observe` | 原保存的 `command_id` |
| `inspect` | `inspect_research_blend` | `observe` | `blend_id`、`revision_fingerprint` |
| `history` | `research_blend_history` | `observe` | `blend_id`、`limit`、`cursor` |

组合 ID 形如 `private.blend.trend_1`，总长不超过 512 字节。前缀后的首字符为小写英文字母，各段由小写英文字母和数字组成，可用点、下划线或短横线分隔。首版父指纹显式传 null，续存时传当前最新修订指纹。原命令与原意图可重复查证，父版过时或同命令意图变化时拒绝。回执未知时先查原命令。

前三项返回同一版本结构，含命令、组合 ID、修订与父修订指纹、原配置指纹、市场、标的和按别名排序的权重与研究发布摘要。历史按父链从新到旧返回 `items`，每页 1 至 32 项。首次 `cursor` 为 null，后续传回 `next_cursor`。游标绑定空间、主体、来源权限、组合 ID、页长、最新修订和末项，版本追加或可见范围变化后从首页重新查询。

### 研究历史

`POST /v1/research/history` 与 MCP `research_history` 只列本人当前获准的时序研究。逐项核验原命令、冻结绑定、来源和当前尝试，返回 Run 快照及已有发布指纹，不读取报告成员。只保留输入且没有完整统计计划的旧回执仍按原命令查证。各项还含因子 ID、修订和有效参数指纹、标的、去预热后的观察窗、预测周期及入队时间。

按入队时间降序、Run ID 降序分页。每页 1 至 32 项。因子、修订、标的、状态采用精确筛选，UTC 纳秒窗口与观察窗按左闭右开区间相交。未筛选的字段显式传 null。游标绑定主体、空间、查询类型、过滤条件、页长和全部可见匹配项。匹配集或尝试发生变化时旧游标失效。[请求示例](../cli.md#查找研究历史和比较结果)。

### 目录授权

[只读目录](../cli.md#查询授权目录)由 HTTP v1 与 MCP 共用。每页按当前认证身份重新核验，部署管道没有这项查询权限。游标绑定存储空间、主体、操作、用途、页长、可见修订集合及上一页末项。可见集合改变或锚点消失后，原游标返回 `CONFLICT`，不续接旧页。空页只表示该范围内没有可列出的修订。授权核验、封存复核或发布复核失败时不得把错误转成空页。

- `RESEARCH` 只列当前凭据 `research_sources` 指定且已封存的 Bar 修订。同一主体的其他凭据不会扩大此范围。范围保留冻结的 Bar 构造身份和十进制 UTC 纳秒。
- `BACKTEST` 只列当前主体按原接入、修订、来源、环境和标的获准使用的录制分钟行情。按最新授权决定筛选，并在返回前重新核验原采集和封存。USD-M 永续同时要求成交柱、标记价、指数价和资金费四个来源均获授权并已封存。现货短段可组合，整体窗口仍在准备时校验。
- `POST /v1/market-data/bars` 和 MCP `read_market_bars` 按[目录所选用途与修订](../cli.md#分页查看封存行情)读取已收盘的 K 线。游标绑定语义库、主体、用途、原目录项、页长和偏移量。取数前和返回前核对该修订的当前权限，回测永续包含三类参考授权。每页复核整份封存与物理事实，页外缺柱、重复或错位也拒绝。只返回所选页的业务字段和事实 ID，不开放原始报文或安装文档。
- 因子与策略只列当前主体发布的不可变修订。逐项核对原发布记录及策略引用的因子，保留同一因子版本在不同别名上的绑定。目录不返回草稿、源码、安装配置或行情原件。列出修订不代表已取得 READY 证书、当前安装可用或获准启动任务。后续请求仍需独立通过原准入检查。
- `POST /v1/catalog/blends` 与 MCP `list_research_blends` 仅接受 `limit` 和 `cursor`。按组合 ID 升序列每个组合的最新修订。逐成员核对原研究受理、冻结输入、发布和当前来源权限，再按原版本查询规则复核本页。最新修订有成员失权时隐藏整个组合，不退回旧版。完整版本链仍使用 `research_blend_history`。

### 运行环境发现

`POST /v1/catalog/runtime` 与 MCP `discover_runtime` 仅返回 `runtime_generation_fingerprint` 和 `release_manifest_fingerprint`。按当前安装和激活记录复核可用代际。`purpose=RESEARCH` 只接受用途，清单字段为 null。`purpose=BACKTEST` 必须同时指定 `market` 与 `profile`，现货可选下一开盘或分钟模型，USD-M 仅支持永续分钟模型。指定代际和模型必须恰有一份可核验的已签发清单。映像不匹配、排空、缺证或多份候选时拒绝交付。发现不保留执行资源，后续准备仍复查当时的代际、清单和业务准入。

### 因子详情与研究范围

`POST /v1/factors/inspect` 与 MCP `inspect_factor` 属于只读操作。按当前主体、因子 ID 和精确修订重开原确认发布，返回目录项、父修订及[参数预检](../cli.md#预检因子参数)。参数声明和有效参数以精确 JSON 文本交付。`certification_supported` 复用当前构建器的认证用例选择规则。READY 状态由 `validate_factor` 独立查证。不返回源码、表达式或草稿，不构建程序，不确认或发布版本。

研究准备、按原请求查回、签发查重和受理共用 `Research`。行情由非空的 `sources` 数组指定，每项只含原修订指纹和精确范围。禁止在顶层传旧版单段字段。访问请求、回执和 Run 时按凭据逐段核对研究授权，取消也检查全部原修订。跨日观察、参数预热和抽样限制见[连续多段研究](../research-factor-input-preparation.md#连续多段研究)。

### 分钟策略编写与发布

`access=strategy_author` 是独立的策略作者凭据，限本人策略。使用 MCP 时还须显式启用 `mcp`。普通读写凭据、因子所有者、提案服务和构建凭据均无此权限。组合引用的每项研究来源须在该凭据的 `research_sources` 授权内。以下路径均为 POST，前缀为 `/v1/strategies/`。

| 路径 | MCP 工具 | 操作 |
| --- | --- | --- |
| `templates` | `list_strategy_templates` | 指定 `market`、`instrument_id`。`template_id` 显式传 null 时列出全目录，填入时返回对应模板及参数、所需资产、周期和组合要求 |
| `from-template` | `strategy_from_template` | 指定市场、标的、模板 ID、`factors` 和 `blend`。逐别名绑定本人因子确认和发布命令，或绑定有权限的组合修订。只返回可编辑计划 |
| `describe` | `describe_strategy` | 按入口、市场和标的查询参数类型、因子别名与组合要求 |
| `from-research` | `strategy_from_research` | 指定 `target`、`strategy_parameters` 和 `research`。从本人固定研究读取原参数和因子版本，生成经预检的可编辑计划，尚未保存 |
| `preview` | `preview_strategy` | 试装 `StrategyPlan`，核对本人因子原件、READY 和预热，返回定义指纹和预检指纹 |
| `drafts` | `save_strategy_draft` | 按原计划、预检指纹、策略 ID、命令 UUID 和双基线保存 |
| `drafts/lookup` | `observe_strategy_draft` | 按策略 ID 和原保存命令查询原草稿摘要、当前双指纹及是否仍可发布 |
| `drafts/list` | `list_strategy_drafts` | 本人从产品入口保存的当前草稿和发布状态，按 `limit`（1 至 32）、`cursor` 分页 |
| `drafts/current` | `current_strategy_draft` | 只传 `strategy_id`，取得当前 `status` 和可编辑的 `plan` |
| `publications/history` | `strategy_revision_history` | 按 `strategy_id`、`limit`（1 至 32）和 `cursor` 从最新发布沿父版本回查，返回定义指纹、入口、可编辑性和组合引用 |
| `publications/copy` | `copy_strategy_revision` | 按 `strategy_id` 和 `strategy_revision_fingerprint` 取得可重新预检的计划，不写草稿 |
| `publications/compare` | `compare_strategy_revisions` | 同一策略 ID 和 `left_revision_fingerprint`、`right_revision_fingerprint`。返回两份计划、目标与组合是否变化、参数名和因子别名差异 |
| `publications` | `publish_strategy_revision` | 指定策略 ID、新发布命令、原保存命令和草稿指纹，发布不可变版本 |
| `publications/lookup` | `observe_strategy_revision` | 使用原发布请求查回版本指纹和定义指纹 |

从研究生成计划时，每项研究传 `alias`、`run_id` 和 `publication_fingerprint`。单因子使用 `signal`，双均线使用 `fast`、`slow`，独立开平信号使用 `entry_signal`、`exit_signal`。条件策略使用条件引用的全部别名。多项研究输入须有相同的市场、标的、时间窗口及逐段行情修订。开平信号可引用同一份发布，两个别名分别配置方向和阈值。逐项核对当前授权、因子修订、实参和计算图。修改返回计划后重新调用 `preview_strategy`。历史列表的游标绑定主体、授权、策略 ID、最新版本和页长。发布新版本后从首页重新查询。只有 `editable` 为真时才能用原版本复制编辑。

编辑入口只返回在上述产品流程保存、能核对原市场和标的的计划。部署管道的原生回调没有作者目标，不能通过指纹猜测交易对。目录首次传 `cursor: null`，使用同一页大小取下一页，草稿保存或发布导致目录变化时重新从首页读取。找回后修改 `plan`，重新预检，使用当前草稿和修订指纹保存。复制到新 ID 时两个预期指纹均传 null。原保存或发布结果未知时，仍用原命令查回。目录、找回、复制及比较两侧均按当前凭据核对组合研究授权。

`target` 包含 `entry_point`、`market` 和 `instrument_id`。现货用 `BINANCE_SPOT`，可选 `moving_average_strategy`、`official_minute_spot_round_trip`、`threshold_spot_strategy`、`dual_spot_strategy`、`conditional_spot_strategy`、`weighted_spot_strategy`。永续用 `BINANCE_USDM` 和 `BTCUSDT-PERP.BINANCE`，可选 `moving_average_usdm_strategy`、`official_minute_usdm_day_long`、`threshold_usdm_strategy`、`dual_usdm_strategy`、`conditional_usdm_strategy`、`weighted_usdm_strategy`。策略数量、限价和信号时间见[分钟策略](../strategy.md)。`strategy_parameters` 中的固定数量和限价使用正的规范十进制字符串，如 `{"decimal":"0.003"}`，整分钟 UTC 纳秒使用 `{"integer":"1796140560000000000"}`。

两市使用同一组模板 ID。基础入口为 `average`、`threshold`、`dual` 和 `blend`。组合条件为 `ema_trend`、`macd_trend`、`reentry`、`breakout`，带保护配置的变体为 `ema_risk`、`macd_protected`、`reentry_atr`、`breakout_risk`。`ema_daily` 和 `macd_session` 演示[连续交易的开仓限制](../strategy.md#分钟回测策略)。`partial_profit` 和 `partial_trailing` 分别演示[两档止盈和减仓后移动保护](../manual-backtest-strategy-validation.md#分批止盈)。`partial_ladder` 和 `partial_staged` 分别演示三档止盈和分档保护。`fixed_risk_reward`、`atr_risk_reward`、`risk_ladder`、`risk_staged` 分别演示固定止损、ATR 止损、R 分档和按 R 激活保护。`risk_profit_lock`、`risk_trailing`、`risk_step_lock`、`risk_giveback` 演示[锁盈与浮盈回撤](../manual-backtest-strategy-validation.md#锁盈与浮盈回撤)。`risk_progress`、`risk_progress_staged`、`risk_stagnation`、`risk_partial_timeout` 演示[时间退出](../manual-backtest-strategy-validation.md#时间退出)。`reentry_cooldown`、`reentry_confirm`、`reentry_recovery`、`reentry_pullback` 演示[清仓后再入场](../manual-backtest-strategy-validation.md#清仓后再入场)。`size_after_stop`、`size_loss_ladder`、`size_win_restore`、`size_reentry_risk` 演示[清仓后调整开仓规模](../manual-backtest-strategy-validation.md#清仓后调整开仓规模)。`drawdown_size`、`drawdown_ladder`、`drawdown_restore`、`drawdown_loss_risk` 演示[账户权益回撤降仓](../manual-backtest-strategy-validation.md#账户权益回撤降仓)。`drawdown_pause`、`drawdown_probe`、`drawdown_probe_retry`、`drawdown_recovery` 演示[深度回撤暂停与试探恢复](../manual-backtest-strategy-validation.md#深度回撤暂停与试探恢复)。`drawdown_reduce`、`drawdown_exit`、`drawdown_reduce_exit`、`drawdown_exit_recovery` 演示[账户回撤减仓与清仓](../manual-backtest-strategy-validation.md#账户回撤减仓与清仓)。`drawdown_reduce_ladder`、`drawdown_reduce_jump`、`drawdown_reduce_ladder_exit`、`drawdown_reduce_mixed` 演示两档累计减仓、跳档、减仓后清仓及与止盈交错。`daily_loss_size`、`daily_drawdown_size`、`daily_loss_size_ladder`、`daily_drawdown_size_ladder`、`daily_size_restore`、`daily_size_mixed`、`daily_loss_size_recovery`、`daily_drawdown_size_recovery`、`daily_loss_size_staged_recovery`、`daily_drawdown_size_staged_recovery`、`daily_size_retrigger`、`daily_size_recovery_mixed` 演示[日内开仓缩量](../manual-backtest-strategy-validation.md#日内开仓缩量)。`daily_loss_reduce`、`daily_drawdown_reduce`、`daily_loss_reduce_ladder`、`daily_drawdown_reduce_ladder`、`daily_reduce_exit`、`daily_reduce_mixed` 演示[日内减仓](../manual-backtest-strategy-validation.md#日内减仓)、分档与清仓联动。`daily_loss_exit`、`daily_drawdown_exit`、`daily_risk_exit`、`daily_exit_recovery` 演示[日内清仓与恢复](../manual-backtest-strategy-validation.md#日内清仓与恢复)。各别名传 `factor_confirmation_command_id` 和 `factor_publication_command_id`。模板填入周期，收盘价须绑定可复核的 `$close`。计划仍须经原有预览、保存、发布和回测步骤。见[双市场样例](../manual-backtest-strategy-validation.md)。

`backtest_signals` 通过 `management.risk_progress` 返回每单位初始风险和持仓内 R 变化。`backtest_analysis` 的轮次风险返回同一对象，成交腿分别返回触发价、触发 R 与成交 R。`compare_backtests` 增加 `first_divergence.risk_progress_ns`。HTTP 与 MCP 复用同一份[复盘结果](../backtest_result.md)。

要求查询把现货 `target_quantity` 或永续 `quantity` 标为 `size`。四种互斥表示见[开仓规模](../strategy.md#分钟回测策略)。固定金额用 `{"notional":"200"}`，权益比例用 `{"equity_bps":"2000"}`，单笔风险用 `{"risk_bps":"10"}`，预览、保存、回读和研究转换共用该表示。两种版本比较都返回 `configuration_changes`，其中 `conditions` 按条款路径列出左右值，`management` 列出变更的保护与委托参数，缺项为 null。`size_changed`、`left_size`、`right_size` 保留数量单位与金额单位的区别。

固定限价采用 `required_parameters` 里的 `buy_limit`、`sell_limit`。相对限价用 `relative_limit_parameters` 的两个有符号整数同时替换这两项。例如 `"buy_offset_bps":{"integer":"20"}` 和 `"sell_offset_bps":{"integer":"-20"}` 在信号收盘价上分别加减 0.2%。同一份计划只能选一组。价格按[分钟策略规则](../strategy.md#分钟回测策略)取整。

[条件策略](../manual-backtest-strategy-validation.md#条件策略)要求 `strategy_parameters.conditions` 同时给出 `entry` 和 `exit`。查询要求时 `factor_aliases` 返回空数组，实际别名由条件确定。`requires_saved_blend` 为 false。每组允许一层 `ALL` 或 `ANY` 子组。外层可设 `confirm_bars` 和 `on_change`，只有开仓外层可设 `rearm_after_close`。条件组不接收脚本文本。预览时会检查冻结定义能否放入手工回测的 256 KiB 记录。

两档回撤减仓在 `strategy_parameters` 中使用整数基点。首档传 `drawdown_reduce_bps` 与 `drawdown_reduce_close_bps`，二档追加 `second_drawdown_reduce_bps` 与 `second_drawdown_reduce_close_bps`，分别指定触发回撤和相对同一基准仓位的累计卖出比例。

分批止盈在 `strategy_parameters` 中按整数形式提交，例如 `"partial_take_profit_bps":{"integer":"5"}` 和 `"partial_close_bps":{"integer":"5000"}`。可用 `second_partial_take_profit_bps` 和 `second_partial_close_bps` 追加第二档。可选终档 `take_profit_bps`、减仓后保护启动档位 `breakeven_after_partial` 与 `trailing_after_partial` 的约束见[分钟回测策略](../strategy.md#分钟回测策略)。

独立开平策略要求 `open_threshold`、`close_threshold` 两项十进制参数及 `entry_direction`、`exit_direction` 两项整数参数。每项方向单独指定，1 为严格大于，−1 为严格小于。分钟限价策略可单独提交 `max_pending_bars`、`cancel_on_reverse`、`take_profit_bps`、`stop_loss_bps`、`trailing_stop_bps`、`cooldown_bars`、`max_holding_bars`，按组合约束可设 `max_position_bps`、`breakeven_trigger_bps`、`breakeven_offset_bps`、`trailing_trigger_bps`，条件策略还支持 `stop_atr_milli` 和 `trailing_atr_milli`，均用带 `integer` 标签的整数文本。定义、触发顺序与缺省行为见[分钟回测策略](../strategy.md#分钟回测策略)。

开仓限制可选 `max_daily_entries`、`max_daily_loss_bps`、`max_daily_drawdown_bps`。`max_consecutive_losses` 与 `loss_cooldown_bars` 同时设置。`entry_start_minute` 与 `entry_end_minute` 同时设置，使用 UTC 日内分钟。七项都是带 `integer` 标签的整数文本。`exit_on_daily_loss` 与 `exit_on_daily_drawdown` 也用 `integer`，只接受 0、1，缺省为 0。启用时分别要求 `max_daily_loss_bps` 与 `max_daily_drawdown_bps`。

单因子阈值策略的 `factors` 只绑定 `signal`，可传本人因子修订的精确参数，`blend` 传 null。给定 ROC 的开仓阈值 `"open_threshold":{"decimal":"2"}` 和平仓阈值 `"close_threshold":{"decimal":"-1"}`，分别表示大于 2% 时开多、小于 −1% 时平多。可选的 `signal_direction` 取整数文本 `"1"` 或 `"-1"`。后者在低于开仓阈值时开多，高于平仓阈值时平多。阈值按[策略规则](../strategy.md#分钟回测策略)检查。

双均线的 `factors` 按 `fast`、`slow` 绑定，定时策略只绑定 `close`。每项均提供 `factor_confirmation_command_id`、`factor_publication_command_id` 和 `parameters`，`blend` 传 null。组合策略传 `factors: {}`，`blend` 只提供 `blend_id` 和 `revision_fingerprint`。服务复核原组合、研究发布及来源授权，沿用原请求中明确填写的参数与有符号权重。省略参数和显式填写相同默认值的构建请求保持各自身份。客户端不能覆盖成员、别名或权重。

两市场分钟双均线可分别绑定 SMA 或 EMA，快线周期至少为 2 且严格小于慢线周期。组合策略可按 `describe` 返回的 `optional_parameters` 同时提交 `open_threshold`、`close_threshold` 和 `signal_direction`。前两项为规范十进制，方向为 `{"integer":"1"}` 或 `{"integer":"-1"}`。比较方向和边界见[策略规则](../strategy.md#分钟回测策略)。

首次保存时 `expected_revision_fingerprint` 和 `expected_draft_fingerprint` 都传 null。改稿时按查询返回的当前双指纹保存。服务重做预检并核对 `preview_fingerprint`。内容、工件或基线变化后重新确认。响应丢失时先按原命令查询，禁止改用新命令盲目重发。产品接口不接收回调源码或内部工件，不返回原草稿正文。发布不会创建回测或启动交易。

### 研究与回测输入预检

普通 `observe` 或 `operate` 凭据可直接使用准备请求执行只读预检。不会预约、构建、冻结数据、写命令或创建作业。正式准备仍会重新核对全部证据和授权。

- `POST /v1/research/preflight` 与 MCP `preflight_research` 接受 `Research`。核对来源权限、逐段封印、因子修订及 READY、分钟网格、运行代际与抽样预算。返回图指纹、来源数、含预热总行数、预热行数、观察行数、两段行数和预测跨度。分段行数包含尾部尚无标签的观察。
- `POST /v1/backtests/preflight` 与 MCP `preflight_backtest` 接受 `Manual`。核对市场、标的、策略及构建、激活代际与签发清单、交易柱选择和永续参考数据授权。返回入口、定义指纹、模型、标的、分钟柱数量和预热行数。定时信号须严格落在窗口内部。行情正文、撮合、资金和执行结果仍需通过正式准备与回测核验。

### 策略详情与研究对照

`POST /v1/strategies/inspect` 与 MCP `inspect_strategy` 按本人 `strategy_id` 和 `strategy_revision_fingerprint` 查指定发布。核对原保存、发布和父修订链，按别名重新绑定原因子。返回父修订指纹（首版为 null）、入口、定义指纹和 `factors`。每项列出别名、因子 ID 与修订、精确有效参数 JSON 文本、参数指纹、计算图指纹、表达式摘要和预热行数。相同修订在不同别名上分别计算。权重组合策略还返回 `blend`，含 `blend_id`、`blend_revision_fingerprint`、`configuration_fingerprint` 和按别名列出的十进制字符串 `weights`。

`POST /v1/strategies/compare-research` 与 MCP `compare_strategy_research` 在相同策略选择上增加 `research` 数组。每个别名恰好对应一个 `alias`、`run_id`、`publication_fingerprint` 组成的对象，顺序不限。按当前主体和凭据核对每份研究的全部行情来源、指定 Run 的成功发布、原冻结绑定和完整成员。缺项、重复别名、无权访问、错发布或缺证时整次拒绝，不交付部分结论。

对证据完整的请求，返回原策略 ID、修订和 `comparisons`。每项回显别名与研究引用，`same_factor` 比较原因子发布身份（含修订及确认、发布命令），`same_parameters` 比较有效参数指纹，`same_graph` 比较计算图指纹。仅全部别名的三项均为真时 `all_matched` 为真。两个接口均使用 `observe` 权限。匹配范围不含研究市场、时间窗、样本表现或策略交易规则。[手工准备](../manual-backtest-strategy-validation.md#策略与因子)仍需独立授权和验证。

## 双市场分钟回测和研究

读取分钟回测的 `causal_evidence` 成员时，按[分钟因果证据 V2](../backtest_result.md#分钟回测结果与持有基准)解码 `body.input.bars` 和 `body.evidence.observations`。页内行的顺序和身份与原始时间轴一一对应。HTTP 和 MCP 的结果成员名称、授权和发布边界保持不变。

[一期第 5 步](../superpowers/plans/2026-12-09-backend-phase-one.md)沿用现有 HTTP、MCP 和回测 CLI。[HTTP 请求转换](../../src/http/dto.rs)在准备、推进、查回和确认时传递市场与 profile。保留旧现货请求的缺省下一开盘口径。新请求的 `market`、`profile` 必须按下表配对。与已接受准备不一致的确认返回冲突。

| 市场 | 标的 | 回测 profile | 状态 |
| --- | --- | --- | --- |
| `BINANCE_SPOT` | `BTCUSDT.BINANCE` | `BTC_SPOT_NEXT_OPEN_BACKTEST_V1` | 现有双均线、下一开盘撮合 |
| `BINANCE_SPOT` | 已授权的 Binance USDT 现货交易对 | `BTC_SPOT_MINUTE_BACKTEST_V1` | 按来源冻结限价规则 |
| `BINANCE_USDM` | `BTCUSDT-PERP.BINANCE` | `BTC_USDM_MINUTE_BACKTEST_V1` | 已批准的线性永续分钟模型 |

调用 `POST /v1/factors/validate` 核对精确参数的 READY 证书时，响应中的 `factor_revision_fingerprint` 和 `expression_sha256` 对应策略输入的修订和表达式绑定。对同一 SMA 修订，分别传入 `{"period":{"integer":"5"}}` 和 `{"period":{"integer":"20"}}` 作为 `parameters`，使用各自返回的绑定摘要。只读查询不会构建或发布因子。

分钟准备可指定 `initial_cash` 十进制字符串。通过 `strategy_id` 与 `strategy_revision_fingerprint` 选择已发布的定时策略、[双均线](../manual-backtest-strategy-validation.md#现货分钟双均线)、单因子阈值、[独立开平](../manual-backtest-strategy-validation.md#独立开平信号)、[条件策略](../manual-backtest-strategy-validation.md#条件策略)或[分钟权重组合](../manual-backtest-strategy-validation.md#分钟权重组合)。因子、周期和交易参数由所选策略修订冻结，请求不能覆盖。HTTP 的 `source` 使用单修订的三个身份字段，或使用[跨修订选择](../market_data_source.md#分段增量导入和跨修订读取)的 `parts`，两种输入互斥。各层 UTC 纳秒均传十进制字符串。服务端推导 `kind` 和一分钟 `bar_semantic`。跨修订时，统计响应的 `market_data_revision_fingerprint` 返回整份有序选择的回放摘要，原行情修订逐项留在作业规格中。

准备时明确选择市场和 profile，按[原准备](../manual-backtest-strategy-validation.md#双市场分钟模型)核对标的、策略修订、行情、规则、模拟配置、发布清单和 Runtime Generation。现货有两种撮合语义，不能仅凭市场或标的猜测 profile。未接入的能力明确拒绝，禁止退回下一开盘模型。

确认启动时，CLI、HTTP 和 MCP 向同一应用层传递明确的市场、原准备命令 ID、原预约的创建命令 ID 和最终准备指纹。应用层按认证主体重开准备原件，核对市场及其绑定的 profile，首次确认还须核验 READY 和原预约。重放也须核对完整意图后才能返回原回执。市场不得在请求转换时丢弃，原身份换市场或换准备须拒绝。答复丢失后按原提交身份只读查询。

两市场分别按[单标的研究窗口](../research-factor-input-preparation.md#两市场的整日研究)准备和提交。HTTP 与 MCP 对同一市场、同一主体的同一研究命令和意图只创建一个 Run。沿用 Bearer 的主体、读写权限、MCP 开关、研究行情修订范围及原业务授权，逐次核验。获准使用一个市场不自动获得另一市场的来源权限。校验已发布因子的 READY 证书不授予构建、签发或启动权限。

### 固定发布的回测统计

已知 Run 时直接查询其状态。只知道提交身份时，先由原回执定位 Run。结果查询固定 Run 和发布指纹。宿主按[正式发布](../postgresql-job-publication.md#接口与原子性)核对原冻结绑定、成功终态、唯一获胜 Attempt、清单和完整成员，按原市场与 profile 复核经济事实。重启后按相同身份冷读，不能重新执行策略、补签原件、重提作业或改读最新版本。未发布、已取消、失败或证据不完整时均无成功统计。

CLI、HTTP 和 MCP 交付同一份派生统计。随结果标明 Run、Attempt、发布指纹、冻结版本、市场、标的、样本范围和报告币种。按已确认成交逐笔计数，单独核对期初和期末现金、权益、净收益、最大回撤及分币种费用。现金余额不能替代权益，闭仓周期数不能替代成交笔数。收益和回撤沿用[账户与执行口径](../adr/0156-financial-performance-analytics.md)。金融数值按所属精度传十进制字符串。

现货的资金费和保证金明确标为不适用。永续的资金费按完整结算槽、截点仓位和入账事实核对，保证金来自原账户与风险记录。已证零保留为零，缺少适用项的必要证据须报告缺证，不能用零、空值或不适用补齐。[持有基准](../backtest_result.md#分钟回测结果与持有基准)单列为分析估算，不能计入策略的成交、账户或账本。客户端不得用行情或本地账户快照自行补算。

### 回测详情、成交、资金曲线与版本对比

以下各项是 HTTP v1 与 MCP 共用的 `observe` 查询。每次读取都核对当前主体与原来源授权。历史列表返回作业状态和已有发布引用；读取发布内容还要核对原发布和获胜尝试，并独立复核四份成员。发布引用由 `run_id` 和 `publication_fingerprint` 组成。查询不提交作业，不返回原始证据、策略源码或安装文档。原统计与 CLI 用法不变。

| HTTP POST | MCP | 请求与结果 |
| --- | --- | --- |
| `/v1/backtests/history` | `backtest_history` | 传筛选条件与分页字段。逐项返回本人有权查看的 Run 状态、排队时间、冻结策略版本、市场、执行模型、标的和样本窗口 |
| `/v1/backtests/details` | `backtest_details` | 传发布引用。返回原统计、执行模型、运行代际指纹、冻结策略修订、父修订、定义指纹、入口、交易参数，以及各别名绑定的因子修订、有效参数和摘要 |
| `/v1/backtests/trades` | `backtest_trades` | 发布引用加分页字段。按原记账顺序返回每笔成交，含执行序号与事务、成交和订单 ID、方向、数量、价格、流动性角色、成交时间、入账时间及分币种手续费 |
| `/v1/backtests/curve` | `backtest_curve` | 发布引用加分页字段。按收盘时间返回权益、历史最高权益、回撤、账户序号和对应的执行前缀 |
| `/v1/backtests/compare` | `compare_backtests` | `left`、`right` 各传一个发布引用。两侧均通过核验后返回两份详情、策略版本是否相同、交易参数和因子绑定的变化，以及输入差异和可比时的结果差额 |
| `/v1/backtests/analysis` | `backtest_analysis` | 发布引用加分页字段。返回原统计、全部闭仓周期的交易分析、未平仓信息和当页闭仓明细 |
| `/v1/backtests/positions` | `backtest_positions` | 发布引用加分页字段。按实际入账顺序返回成交、变动前后数量、带符号变动量和持仓周期序号 |
| `/v1/backtests/daily` | `backtest_daily` | 发布引用加分页字段。返回原统计、基准类型、全窗汇总和按 UTC 交易日分页的收益与基准对照 |
| `/v1/backtests/signals` | `backtest_signals` | 按回测发布和分页参数查看逐柱信号，无需研究发布。每行给出因子别名到精确值的映射、决策理由、目标、方向、委托、成交和未成交原因 |
| `/v1/backtests/research` | `backtest_research` | 发布引用加分页字段及 `research` 数组。逐别名核对研究和回测，列出样本统计及当页逐柱信号、订单和成交 |
| `/v1/backtests/comparison` | `backtest_comparison` | `runs` 按顺序传入 2 至 8 个不同 Run 的发布引用，加分页字段。返回各策略详情、完整窗口风险指标和当页逐时刻收盘曲线 |

历史查询的 `limit` 为 1 至 32。显式传入 `strategy_id`、`strategy_revision_fingerprint`、`market`、`state`、`start_ns` 和 `end_ns`，未筛选的字段填 null。各条件同时生效。市场取 `BINANCE_SPOT` 或 `BINANCE_USDM`，状态取 `QUEUED`、`RUNNING`、`CANCEL_REQUESTED`、`COMPLETED`、`FAILED` 或 `CANCELLED`。时间按非负 UTC 纳秒字符串传入，单端可空。筛选与指定左闭右开区间相交的样本，按排队时间、Run ID 依次降序返回。首次 `cursor` 为 null，后续只传回上页的 `next_cursor`。主体、筛选、页长或匹配的可见记录发生变化时，旧游标冲突，应从首页重新查询。历史查询不删除、不重跑，未取得发布指纹时仍可查看当前状态。

结果分页请求必须给出 `limit`（1 至 128）和 `cursor`。首次传 null，之后仅沿用同一有序发布引用、查询和页长返回的 `next_cursor`。当 `next_cursor` 为 null 时已读完。游标不授予权限。成交、逐柱信号和资金曲线响应携带 Run、发布指纹、Attempt、市场、标的、币种，以及十进制字符串 `total` 和从零起算的 `offset`。无成交返回空数组。时间按 UTC 纳秒字符串返回。成交的 `sequence` 是原执行序号，可能不连续。`nav` 是以报告币种计的收盘权益，回撤沿用原值和符号，未定义时显式返回 null。

可选的 `filter` 默认 `ALL`。按委托方向筛选用 `OPEN`（买入）或 `CLOSE`（卖出），按结果用 `FILLED`、`UNFILLED`（含在途冲突、现货限价规则阻断、被拒或到期）或 `NO_ORDER`（未触发）。改变筛选条件要从首页开始。`total` 是命中行数。`order_quantity` 取原意图或待撮合信号数量，`limit_price` 仅限价单有值。`wait_ns` 是信号收盘到成交入账的纳秒数，未成交时为 null。

开仓意图被限制拦截的行也属于 `NO_ORDER`。此时条件的 `entry.triggered` 可以为真，最终没有发出委托，故不增加 `summary.trigger_count`。

永续的开仓限制解除时，若已到资金费结算槽且尚未入账，Runtime 仍会拒绝新增敞口。信号以 `REJECTED` 和 `unfilled_reason=MEMORY_PERPETUAL_FUNDING_UNRESOLVED` 计入触发和未成交统计，无订单 ID 或成交，不进入委托数。减仓不受此限制。结算后重新评估当时的信号。

分钟信号的 `management.entry_control` 在启用开仓限制时提供日内开仓次数、日初和当日最高收盘权益、连亏次数及含当前柱的剩余暂停柱数。`active_rules`、`started_rules`、`ended_rules` 分列当前、开始和解除的原因。`paused_since_ns` 记录本次连续暂停的起点，最后一条限制解除时 `resumed` 为真。各事件的时刻取本行 `timestamp_ns`。普通冷却、信号和准入仍独立判断。

`ENTRY_RISK` 筛选规则开始、解除、拦截开仓和请求撤回买单的行。`ENTRY_BLOCKED` 只含实际开仓意图被拦截的行（`blocked`），这些行没有委托，不进入成交率分母。`ENTRY_RESUMED` 只含最后一条限制解除的行。发起风险撤单时 `cancel_requested` 为真，原买单的撤单原因是 `risk-entry-cancel`。

已受理的分钟限价单在原信号行带 `lifecycle`。按时间依次读取 `submitted_ns`、`accepted_ns`、`first_eligible_close_ns`、`cancel_requested_ns` 和 `terminal_ns`，可空项表示未发生。`waiting_bars` 从提交起按可撮合的完整分钟计数，撤单时截至申请，排除等待确认的时间。另有终态原因 `terminal_reason`、持仓周期 `cycle`、平仓决策原因 `exit_reason`。买单未成交时无持仓周期。可按 `CANCELLED`、`EXPIRED`、`REJECTED` 过滤终态，按 `PENDING_TIMEOUT`、`REVERSE_ENTRY` 过滤撤单，按 `STOP_LOSS`、`BREAKEVEN_STOP`、`PROFIT_LOCK`、`TRAILING_STOP`、`PROFIT_GIVEBACK`、`TAKE_PROFIT`、`MAX_HOLDING`、`SIGNAL_EXIT` 过滤平仓原因。`COOLDOWN` 筛选平仓后冷却的收盘行。更换条件从首页读取。

按 `PARTIAL_TAKE_PROFIT` 筛选全部分批止盈信号，`SECOND_PARTIAL_TAKE_PROFIT` 仅筛选卖至第二档的信号（含跳档）。按 `PARTIAL_EXIT_CANCEL` 找到因清仓冲突而撤回的原减仓委托，超时仍用 `PENDING_TIMEOUT`。持仓期间的 `management.partial_exit` 给出初始数量 `initial_quantity`、累计减仓量 `reduced_quantity` 和按序排列的 `stages`。各项含档位 `stage`、触发价 `trigger_price`、累计目标比例 `cumulative_close_bps` 和成交首次可见时刻 `filled_ns`。未达到时刻为 null，跳档成交时两档时刻相同。未配置首档或空仓时整个字段为空。闭仓和未闭仓详情的 `partial_exits` 见[交易归因](../backtest_result.md#订单和策略差异)。

分钟信号的 `management` 给出当时的收盘、权益、持仓量、成本、持仓柱数、峰值收盘、止损线、止盈线、移动止损线、当前柱处理后的剩余冷却柱数和目标名义金额。开仓时还可读取 `entry_atr`、`risk_budget`、`max_position_bps`、`planned_stop` 和 `planned_risk`，持仓时给出 `breakeven_stop` 和 `effective_stop`。`BREAKEVEN_STOP` 单独筛选保本退出。配合 `order_quantity` 核对实际委托量。无对应事实的字段为 null。`backtest_positions` 通过 `source_signal` 关联原信号。`backtest_analysis` 每个已平仓周期的 `attribution` 提供[逐轮归因](../backtest_result.md#订单和策略差异)。

`management.profit_lock` 和轮次 `risk.profit_lock` 记录生效的最高档 `stage`、锁盈价 `stop` 和两档首次激活时刻 `first_activated_ns`、`second_activated_ns`，没有生效的档位则整个对象为空。按 `PROFIT_LOCK` 筛选锁盈退出，按 `PROFIT_GIVEBACK` 筛选比例回撤退出，按 `TRAILING_STOP` 筛选基点、ATR 或 R 距离移动退出。锁盈线或档位的首次差异计入 `protection_ns`，浮盈回吐 `giveback_r` 和 `giveback_rate` 的差异计入 `risk_progress_ns`。见[复盘计算口径](../backtest_result.md)。

逐柱 `management.time_exit` 和逐轮 `risk.time_exit` 显示达标进度、最近新高、停滞计时和实际减仓后各档剩余期限。按 `PROGRESS_TIMEOUT`、`PROFIT_STAGNATION`、`PARTIAL_TIMEOUT` 分别筛选限时未达标、盈利停滞和余仓到期的退出信号。成交腿的 `time_trigger_ns`、`signal.signal_ns`、`trade.applied_ns` 分别对应触发、下单信号和成交入账。对比的 `first_divergence.time_exit_ns` 可先于实际交易差异。详见[分钟回测结果](../backtest_result.md#分钟回测结果与持有基准)。

逐柱 `management.reentry` 记录上一轮清仓原因、实际成交价、冷却及价格确认。`REENTRY_BLOCKED` 和 `REENTRY_RELEASED` 分别筛选冷却或价格受限的收盘与首次解除的收盘。信号确认和日内限制仍独立生效。对比结果用 `first_divergence.reentry_ns` 定位首次差异。

HTTP 与 MCP 在 `management.size_control.daily` 中返回[日内开仓缩量](../manual-backtest-strategy-validation.md#日内开仓缩量)的两类触线依据、档位、比例、跳档、是否最严、恢复线、所需与已确认根数、再次触发和换日解除标记。`loss_recovery`、`drawdown_recovery` 仅在退档收盘给出原档、目标档及权益依据。筛选值为 `DAILY_LOSS_SIZE`、`DAILY_DRAWDOWN_SIZE`、`DAILY_SIZE_JUMP`、`DAILY_SIZE_ACTIVE`、`DAILY_SIZE_CONFIRMING`、`DAILY_LOSS_SIZE_RECOVERED`、`DAILY_DRAWDOWN_SIZE_RECOVERED`、`DAILY_SIZE_RETRIGGERED` 和 `DAILY_SIZE_RESTORED`（仅换日）。首次差异见 `first_divergence.daily_size_ns`。

HTTP 与 MCP 通过 `management.size_control` 返回退出原因、连亏档位、适用比例和调整前后预算与数量。`SIZE_REDUCED`、`SIZE_RESTORED`、`SIZE_BELOW_MINIMUM` 分别筛选实际缩量、盈利恢复和缩量后不足最小交易量。两份发布的首次调仓差异见 `first_divergence.size_control_ns`。

启用[账户权益回撤降仓](../manual-backtest-strategy-validation.md#账户权益回撤降仓)的策略通过 `management.drawdown_control` 返回历史最高收盘权益、回撤、限制档位与恢复进度，关闭时为空。`DRAWDOWN_REDUCED`、`DRAWDOWN_RESTORED`、`DRAWDOWN_ACTIVE`、`EQUITY_NEW_HIGH` 分别按进入更深档、退档、仍受回撤限制、严格创新高筛选。相同输入的比较通过 `first_divergence.drawdown_control_ns` 定位首次生效档位、档位比例、确认计数或恢复事件差异。单纯的参数差异不提前计入。

`management.drawdown_control.pause` 返回最近一次深度回撤暂停和试探情况。`DRAWDOWN_PAUSED` 筛选仍暂停的各根，`DRAWDOWN_PROBE` 只筛选实际试探建仓首次可见的收盘，`DRAWDOWN_REPAUSED` 和 `DRAWDOWN_RESUMED` 分别只筛选再次暂停和解除本项限制的当根。其他限制仍独立生效。比较时 `first_divergence.drawdown_pause_ns` 给出最早的暂停、倒计时或解除差异，`drawdown_probe_ns` 给出最早的试探状态、受限比例、试探上限是否生效、次数或试探结果差异。见[回测结果](../backtest_result.md)。

`management.entry_control.daily_reduction` 给出日亏损和日内回撤的实仓基准及逐档触线、达标与成交证据。HTTP 和 MCP 共用[信号筛选与差异字段](../backtest_result.md#订单和策略差异)，同输入对比用 `daily_reduction_ns` 定位首次差异。

`management.entry_control.daily_exit` 给出[日内清仓依据与在途状态](../backtest_result.md)，无待处理日内清仓时为空。HTTP 和 MCP 的 `DAILY_LOSS_EXIT`、`DAILY_DRAWDOWN_EXIT` 分别选取日亏损和日内回撤清仓，`first_divergence.daily_exit_ns` 给出首次差异。

`management.drawdown_control.position` 记录本轮回撤减仓、清仓的触发时刻、目标余仓及可见减仓成交。`stage` 为最深触发档，`stages` 按触发档位列出各自目标、达标和实际成交，`jumped` 标识同一根跨过两档。`DRAWDOWN_REDUCE` 筛选任一档减仓决策，`SECOND_DRAWDOWN_REDUCE` 只筛二档，`DRAWDOWN_REDUCE_JUMP` 只筛跳档首次触线的收盘。`DRAWDOWN_EXIT` 按清仓决策筛选，成交另看订单终态和成交明细。`DRAWDOWN_BELOW_MINIMUM` 筛选减仓量或余仓不足交易下限的收盘。相同输入下 `first_divergence.drawdown_position_ns` 给出首次持仓保护状态或动作差异。

条件策略的信号行包含 `conditions`。其中 `entry` 与 `exit` 各自返回组合方式、整体 `matched` 和每项 `clause` 的 `left_value`、`right_value`、`previous_left`、`previous_right`、`matched`。子组保留层级。交叉比较额外返回前值。外层提供 `confirmed_bars`、`required_bars` 和 `triggered`，`waiting_for_reset` 标明平仓后是否仍需等条件失效。未就绪的匹配结果为 null。未触发时 `no_signal_reason` 区分 `INPUT_NOT_READY`、`ENTRY_NOT_MATCHED`、`EXIT_NOT_MATCHED`、`PENDING_ORDER`、`ENTRY_BLOCKED`（开仓意图被拦截）、`RISK_ENTRY_CANCEL`（本柱请求风险撤单）、`PARTIAL_BELOW_MINIMUM`（止盈卖量或余仓不足最小交易量或名义额）、`DRAWDOWN_BELOW_MINIMUM`（回撤减仓时卖量或余仓不足交易下限）、`PARTIAL_EXIT_CANCEL`（本柱请求撤回减仓委托以便清仓）、`COOLDOWN`、`REENTRY_RECOVERY`（止损后等待恢复）、`REENTRY_PULLBACK`（止盈后等待回踩）、`CONFIRMING`、`WAITING_FOR_RESET`、`WAITING_FOR_CHANGE`、`ATR_NOT_READY`、`INVALID_STOP_DISTANCE`、`SIZE_BELOW_STEP`、`SIZE_BELOW_MINIMUM` 和 `SIZE_OUT_OF_RANGE`。后三项分别表示原预算不足一个数量步长、缩量后低于交易下限、换算量超出目标精度。ATR 缺失或非正、初始止损距离不小于买入限价也会分别记录原因，均不创建委托。订单拒绝和未成交继续看 `unfilled_reason`。

`compare_backtests` 仅在 `same_inputs` 为真时给出 `first_divergence`。`sizing_ns` 和 `protection_ns` 定位首个仓位计算和保护线差异。`signal_ns`、`order_ns`、`terminal_ns`、`trade_ns`、`position_ns`、`fee_ns`、`nav_ns` 分别定位首次不同的回调、下单、终态、成交入账、持仓变化、手续费和收盘权益。相同项为 null。`first_divergence.signal` 在首个不同信号处给出 `left`、`right` 两侧因子、条件、决策原因、目标和委托摘要。`condition_ns` 和 `condition` 定位首次条件判定差异。`position` 给出首次实际持仓差异的入账时刻及两侧数量。`cycle` 按闭仓序号比较首个不同周期，给出开平时间、数量、成交笔数、费用和净盈亏，缺少的一侧为 null。金额差继续使用右侧减左侧。

`summary` 总是覆盖原发布的整个窗口。开平次数按实际成交方向统计，触发次数包括未成交的信号、已记录的在途冲突、现货限价规则阻断（`SPOT_LIMIT_RULES`）、永续规则拒绝（`EXECUTION_MARKET_LIMIT_RULES`）和已核实的开仓资金不足（`EXECUTION_RISK_DENIED`）。这些准入前的拒绝没有订单 ID。未触发的柱另计，不计入 `unfilled_reasons`。成交率、到期率以有订单 ID 的委托数为分母，保留至多 12 位小数并按半偶舍入。无委托时两项比率均为 null。

`backtest_signals` 从回测原件按发出信号的时刻读取，每根柱一行。因子预热时值为 null。按委托 ID 关联后续成交，成交时间可在下一页。策略的 `reason` 和 `unfilled_reason` 分开返回。已成交时后者为 null。无委托用 `NO_ORDER`，在途冲突保留 `CALLBACK_OPEN_ORDER_CONFLICT`，期末限价单到期用 `LIMIT_EXPIRED`，没有下一开盘用 `INPUT_EXHAUSTED`。下一开盘被拒时保留原件中的资金或规则拒绝码。

持仓和逐日报告都带原 `statistics`。持仓从第一轮开始编号，部分平仓沿用原编号。逐日报告的 `summary` 始终覆盖原样本，`items` 只列当页各日。首尾非完整交易日标记 `partial_day`。估值缺失时，相关日的基准权益及依赖它的收益率和超额收益返回 null。详见[持仓与日收益](../backtest_result.md#查询成交和收盘权益)。

联合查询的 `research` 与[策略详情与研究对照](#策略详情与研究对照)使用同样的发布引用清单。每个冻结别名必须恰好对应一项，每份研究和回测均须通过本人权限与发布复核。任一引用失权、未发布或缺证均不返回部分结果。`comparisons` 按别名列出因子版本、有效参数、计算图、标的、原始窗口和逐段行情修订的核对结果，并区分开发样本及样本外统计。相关系数不可用时保留原状态，数值为 null。

`all_matched` 表示上述六项对所有别名都一致。每行以回测收盘时刻为准。仅匹配的别名按同一时刻对照研究特征和回测值，分别返回 `research_value`、`backtest_value`、`same_value`。两侧均为空时不作数值判断，只有一侧为空时标为不等。未匹配的别名保留回测值，研究值和比较结果为 null。订单和成交只按回测原件关联，不按时间相近推断归因。该查询不返回研究标签，不评价因子贡献，也不改变回测准入。

交易分析按闭仓顺序分页，`closed_count` 是全部已闭仓周期数。`statistics` 和汇总数值在每页保持一致。多策略对比的 `series` 和每行 `points` 均按请求顺序排列，每项 `input_differences` 相对首个 Run。任一项输入有差异时 `same_inputs` 为 false。`total` 是收盘时间并集的大小，窗口外留 null。两种查询的 `offset` 均从零起算。任一引用不可读时整次请求失败。统计口径见[回测结果](../backtest_result.md#查询成交和收盘权益)。

对照使用相同的市场、标的、币种、起止时间、柱数、行情修订、原始数据集、执行模型、运行代际、发布清单及初始现金和权益作为可比条件。分钟数据集还绑定原市场规则和永续参考行情。策略修订、交易参数和因子绑定是待比较项。变化的参数名及因子别名按名称排序，包含增加、移除和修改。不同 Run 或发布指纹本身不影响可比性。

任一条件不同，`same_inputs` 为 false，`input_differences` 列出变化项（`dataset` 指原始数据集），`differences` 为 null。输入一致时按右侧减左侧返回期末权益、净收益、最大回撤、成交笔数、分币种费用和永续资金费的精确差额。现货资金费差额为 null。原件缺失、授权失效或身份不符时不返回单侧结果。对比不排名、不调参、不启动新回测。

## 编解码与一致性

1. Rust 在正式 JSON 原始边界使用 [onlyalpha-json](../adr/0155-unified-json-schema-and-wasm-plugin-host.md)，拒绝重复键、不合规数字和越界输入，受控编码输出。对外 DTO 使用规范十进制字符串表达金融精确值、大整数时间和序号。明确时间单位、可见时点、区间端点、空值和缺省语义。
2. 逐个操作比对真实请求、响应、允许状态、空体、媒体类型和错误体。按方向核实 WS 实际帧、判别字段、版本与订阅绑定。生成模型校验已解析对象，不能证明解析前无重复键，也不能证明授权、业务身份或流连续性。
3. 用真实编码的合法样例与针对性反例核对服务端、导出文件和生成物。包括未知字段与开放字典、可空与可选、精度丢失、错发布、错主体和旧协议。接口改变时同批更新受影响的调用方和反例，删除旧入口。发布组合按[发行规则](../release-versioning.md)核实。
