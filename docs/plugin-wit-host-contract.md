# 插件 WIT 与宿主核验契约

本契约面向 ADR 0155 的宿主接线和五个原生插件的迁移。现行能力和逐入口映射见[插件能力](plugin-capabilities.md)。本文件定义调用边界及验收条件。工件装载、网络、授权和崩溃恢复按后续实际实现取证。

## World 与值表示

| PluginKind | 完全限定 world | 执行接口 |
|---|---|---|
| ExtendedOperator | `onlyalpha:plugin/extended-operator-plugin@1.0.0` | 保留向量、事件、快照和认证。零导入。[WIT](../contracts/wasm/v1/onlyalpha-plugin.wit) |
| Strategy | `onlyalpha:plugin/strategy-plugin@1.0.0` 或冻结版本选定的 `onlyalpha:strategy/callback-strategy@2.0.0` | 保留两种策略既有接口及各自的动作、上下文和参数。选择由冻结定义决定。零导入。[WIT v1](../contracts/wasm/v1/onlyalpha-plugin.wit) · [WIT v2](../contracts/wasm/v2/onlyalpha-strategy.wit) |
| MarketRule | `onlyalpha:provider/market-provider@1.0.0` | 市场 Reference、编译、费率、保证金和仿真政策。零导入。[WIT](../contracts/wasm/v3/market.wit) |
| DataSource | `onlyalpha:provider/data-source-provider@1.0.0` | 数据源会话和有界操作，唯一导入为同包的 `authority`。[WIT](../contracts/wasm/v3/source.wit) |
| Broker | `onlyalpha:provider/broker-provider@1.0.0` | 券商会话、读操作、交易与恢复。唯一导入同上。[WIT](../contracts/wasm/v3/broker.wit) |
| Broker 核验器 | `onlyalpha:provider/broker-verifier@1.0.0` | 独立核对交易请求、响应、读操作、流、对账、同步和恢复。零导入。[WIT](../contracts/wasm/v3/broker-verifier.wit) |

现行 `onlyalpha:plugin/market-rule-plugin@1.0.0` 仍对应当前已装配的 `validate-order` 宿主接口。按工件和调用方迁移后清退这一市场接线。新版市场调用按冻结 world 精确装配。装载失败直接报错。

`authority` 仅声明宿主持有的资源类型、传输请求和结果类型，无公共构造器或网络函数。宿主 Store 只在指定调用借出权限，客体函数能返回提议，不能调用网络、时钟、签名或持久化。能力句柄、流 ID 和请求 ID 都限定在当前实例、会话和操作作用域内。实际调用顺序由宿主控制。没有 WASI、任意 Socket、文件路径或来宾线程。 [宿主资源类型](../contracts/wasm/v3/authority.wit)

十进制和大整数使用对应 Domain 规范文本。价格和数量保留精度。时间沿用 Domain 的 UTC 时间、交易日格式，带 `-ns/-ms` 的整数显式采用对应单位。编解码用 Domain 构造器核对正确的领域类型、范围和规范表示；键值列表不能包含重复键，要求有序的列表按原语义保序。`result` 中的 `invalid`、`unavailable`、`unsupported`、资源限制和可匹配的领域错误码有独立含义。来源证据、行情缺口、身份冲突、需要刷新、停止等 Source 错误映射回原含义。错误码使用经长度校验的稳定标识，不透传凭证、请求正文或长错误链。

原始响应、Reference 文档、Provider 请求及编译正文是具体格式的有界字节。宿主保留实际收到的原文与原文 SHA。内容映射使用原组件语义，再接收、发布或使用。编译正文由 Domain 原接口核对原件 SHA，类型化字段须与原正文推导一致，随后才提供给 Execution。原件 SHA、规范事实身份和安装工件摘要分开。

## 市场政策和费用

市场结果落回 Domain、Fee、Settlement 的现有有效类型与记录。费表条款的 `fixed` 不带基础值，`rate` 与 `per-unit` 带 `notional/quantity/contracts` 之一。保持 `FIXED/RATE/PER_UNIT` 各自的费表语义和指纹。费表作用域、有效区间、上下限、量化和舍入流程由 Fee Catalog 原校验处理。

A 股冻结版编译结果保留价格阶梯、价带、手数、舍入和仓位限制。`half-up-to-tick` 映射 `HALF_UP_TO_TICK`，一个固定价阶映射原单梯级 TickScheme。现有普通股政策要求 NETTING、禁止 flip 和做空。`realtime-quote-authority-unavailable` 映射 `dynamic_price_cage.status=NOT_EVALUATED` 和 `reason=REALTIME_QUOTE_AUTHORITY_UNAVAILABLE`。静态可交易状态不产生实时价格笼子结论。适配按当前冻结规则版本重建原字段和指纹，复核原 [A 股用例](../plugs/onlyalpha-market-cn-ashare/tests/product.rs) 的价带舍入、仓位限制及缺实时证据结果。

Spot 仿真由同一冻结模拟绑定适配实际 `NextOpenPolicy`。宿主先通过 Domain 验证完整 `OnlyOrderSnapshot` 与 Runtime 的原作用域，再投影 guest 用到的标的、账户、模式和方向、订单类型、价量、填充计数/余量/累计量与完整安装费用绑定。`spot-simulation.fill` 通过该绑定的内容和原 bound-at 校验相等性。受控场所继续拥有实际撮合和成交。

| 现有 NextOpenPolicy 输出 | 类型和投影 |
|---|---|
| `binding` 的配置 SHA、规则快照、规则 SHA、目录和结算条款 | `spot-model-binding` 保留全部材料；`spot-rules.snapshot` 的 symbol JSON 是从已提交的原 exchangeInfo 中选出的原政策证据。用现行快照归属计算规范 symbol 内容摘要及规则指纹。模型和分析的参考价策略均为 `MODEL_NEXT_OPEN` |
| `analytical_entry_quote` 的费用 quote 和独立指纹 | `native-fee-quote` 保存 catalog、订单无关主题、交易日序、时点、basis、流动性、分量身份和 raw/target。主题中不存在订单键。原估算投影保留策略/规则指纹、试算价量、context、费用总额、notional 与 quote 指纹 |
| `admission` 的 `contract.binding/estimate/funding` | `order-policy-binding/order-fee-estimate/funding-plan` 对应三个 Domain 原类型，按原构造和 digest 规则验证 exact 字段和关系。保留费用包、券商合约和适用作用域指纹、各费表、币种、bound-at、最大估算和预留分解。保留原 Native Binding/Estimate、单独 fee budget、原结算策略及来源证明 |
| `admission` 的规则拒绝和 `fill` 的费目标与证据 | 拒绝结果保留原因及精确 reference、notional、time、cause 和规则快照绑定；填充结果保留费用目标、gross notional、结算与 `native-fee-assessment` 的原主题、时间、basis、policy/rule 关联和 raw/target |

适配时按各拥有者的记录名、嵌套类型和 schema_version 组装原投影。`fee-context` 平铺到原 Fee 主题，只有正式订单绑定加入 order；nanos 转原 Domain 时间，各十进制和顺序保持原表示。Fee Catalog 的公开 quote、bind、estimate、assess 是独立复核入口，Domain 负责账务绑定和资金语义。在 [现行有限回测](../crates/runtime/src/trading/backtest/finite.rs) 的真实回放上核对完整记录相等性。通过 [Spot 原生向量](../plugs/onlyalpha-market-crypto/tests/spot_simulation.rs) 对照预估、拒绝、接受、成交费用和篡改绑定；同一日不同精度、不同 bound-at 或替换费表指纹均应被原拥有者拒绝。

## 声明、配置与工件绑定

统一类别为 `ExtendedOperator`、`MarketRule`、`Strategy`、`DataSource`、`Broker`。装配方提供冻结期望。新 world 的 `metadata()` 返回 WIT 声明，标明插件 ID、实现 ID、版本，以及市场产品或数据源/券商能力。按实际完全限定 world 判定类别与声明结构；元数据、工件及配置同时匹配才能装载。已支持的能力必须与相应类型出口、产品及实际配置一致。能力声明只决定允许尝试的操作。交易仍需独立权限和运行证据。

| 现有字段或来源 | 目标绑定和核验 |
|---|---|
| `ArtifactBinding.plugin_id / kind / artifact_sha256` | 继续绑定插件 ID、类别和实际 component 字节 SHA-256，版本相同而字节不同仍拒绝 |
| `ArtifactBinding.wit_contract_version / host_version` | 分别精确绑定完整 WIT world 和宿主执行版本，对比实际 import/export 类型与装配方选定的契约 |
| `ArtifactBinding.canonical_parameters` | 算子和策略沿用现行参数语义。新 Provider 冻结具体 WIT 配置或市场语义输入及摘要，使用标准类型，不拿字符串字典代替金额、日期、资源身份或数值预算 |
| `CallbackExecutionBinding.definition_fingerprint` | 保留冻结 StrategyDefinition 的身份及其已有内容约束。通过同一已验证定义定位 callback 的确切 world、工件、因子绑定与参数 |
| `CallbackExecutionBinding.host_version / budget`、宿主 `ResourceBudget` | 保留执行版本和生效预算，不用宿主默认预算覆盖冻结值。新 Provider 额外绑定操作时间/请求数、响应和事件上限；生效值不得超过装配方授权上限 |
| 原生实现标签、Secret Slots、操作权限 | 冻结工件身份由 WASM 实际字节取得。凭证及操作授权只存在于独立运行绑定，按实际账户、Generation、用途和有效期核对，可撤销。恢复证据保留必要的凭证版本关联，客体不可获取秘密 |

Provider 的运行绑定覆盖已验证的声明和类型化配置、实际 WASM 工件 SHA-256、宿主版本和生效预算。身份核对保留可选字段为空与存在的区别。Source 的分数秒配置使用完整的纳秒值。Tushare 的历史策略、交易所和复权属于冻结配置，Secret Slot 及其版本单独授权。USD-M 的 `rest-base-url` 按冻结装配匹配，网络目的地由宿主路由确定。

宿主的冻结 Broker 运行绑定额外保留 `BrokerAccess::{ReadOnly, Trading}`、原 Broker Scope、场所账户、环境及已版本化的凭证引用。该运行绑定的摘要写入 Broker 观察和检查点的 binding。恢复核对整份原绑定，不能使用同一工件的不同模式或凭证版本接续。模式与当前授权属于运行记录，工件摘要只来自实际 WASM 字节。静态 `metadata.capabilities` 描述工件支持范围，宿主先按冻结配置和模式收缩为绑定支持范围，再用当前 grant 决定每次是否执行。Binance Spot ReadOnly 从工件声明中剔除 submit/cancel、market/limit 和 partial-fill 交易能力。Trading 只保留工件实际支持的能力，新单与取消仍分别受当前授权及事实证据限制。独立向量以同一工件分别装配只读和交易，核对两份不同的运行绑定与能力集。跨模式恢复及只读签发写权限必须拒绝。

宿主按以下顺序核验。每步失败前的资源仍受原生命周期约束，失败不发布执行资源。

1. 装配方提供冻结世界、实际字节、期望摘要、声明和类型化配置。核对预算和 SHA，编译时读取实际 Component Type，核对精确 import/export、函数和记录类型及资源方向。纯计算发现任何导入即拒绝。I/O world 禁止附加外部接口。
2. 实例化并执行 start。Store 未安装任何可用操作授权，WIT 无网络函数；宿主在此阶段不处理传输或落盘请求。调用 `metadata`、`validate-config`，校验实际返回与冻结期望，核对业务约束及预算。`create` 仅建立无 I/O 的会话状态。实际 Probe 经 Source 读取权限执行并遵守同一预算。
3. 只有配置与元数据核验后才发布会话，按每次操作判定资格。缺权限、跨实例/会话资源、路由/字段错误、预算耗尽、不可读取证据分别返回错误。准备动作或网络尚未发送的错误不能伪造成场所拒单。执行错误发生时依据原派发状态选择撤回、安全路径或 UNKNOWN。

## 数据源调用

Source 安装按用途分别绑定经过独立批准的核验工件。`onlyalpha:provider@1.0.0` 包通过 `source-lookup-verifier`、`source-reference-verifier` 和 `source-daily-verifier` 声明核验入口。每个工件只导出对应 world 的核验接口，零导入且无资源类型。管理器逐件核对 SHA-256 和精确 WIT 类型，在各自独立的零句柄 Store 中按燃料和内存预算运行。标的、报价、历史证券、独立日历、Spot Reference 捕获、离线 Reference 归一化和日线回放分别要求适用工件。宿主提交冻结请求、当前配置和实际取得的证据，核对执行组件的完整类型化输出。Tushare 的独立查询核验还接收冻结的 HTTPS 端点，保存并读回同一请求和确认原页后交付结果与回执。日线原始批次绑定原采集安装的全部核验工件摘要。[Source 核验器 WIT](../contracts/wasm/v3/source-verifier.wit)

| 现有 Source 端口 | 目标宿主归属 |
|---|---|
| `Budget`、`Clock`、`Trust` | 宿主绑定绝对 deadline，在队列和每次 I/O 前重算剩余预算。时钟通过带操作关联的效果返回，受宿主时序约束。加载已准入 TLS 根、禁用环境代理和隐式重定向在宿主驱动 |
| `Factory::create/create_with_credentials` | `WasmPluginManager` 装载、验证 `source.validate-config` 后无 I/O `create`。Source 执行阶段的凭证由装配方在经核验的路由上使用 |
| `MarketIdentity`、`Quote`、`HistoryRequest`、`IngressTiming` | 宿主 `source` 适配层采用原 Domain 语义，转换 `identity/quote/market-history/timing`；绑定原毫秒窗口和观测纳秒，保留范围、闭合及时间关系 |
| `HistoricalDays`、`HistoricalDayRequest/Observation/Result`、`HistoryInputPolicy` | `fetch-day` 封存生产者起点、实际接收时间、原查询和字节。回放前比对独立核验器与执行组件的查询清单。持久拥有者一次读回冻结安装和采集批次的完整证据集。同一份证据和显式回放时点用于核对日价、复权基准、日历和归一化指纹 |
| `Resource`、`Stream`、`TemporaryStream`、`StreamEvent` | `source-session.start` 创建操作，`operation.step` 消费一项上次效果的结果或一个下游读取信号；正式流与临时流边界按操作类型和可借的 Recorder 资源执行。结束时取消实际驱动，拒绝旧句柄，释放组件资源 |
| `Recorder`、`Observation` | 宿主根据同一操作、准确请求 ID 取得实际 Raw、时间和来源，对客体规范事实做语义及归属核验，交给现有 Recorder。由宿主触发 append/fsync 并产生 `recorded`；`finish-recording` 之后才可能返回 `recording-finished`。缺任一步证据不交付依赖它的结果 |
| `OnlyConstructionCapability` | `source-profile.constructions` 保留语义、历史/实时、日历及 origin。宿主复用 market-data-construction 的 `OnlyConstructionCapability::new` 与公开语义校验 |
| `SourceError` | 宿主映射 WIT 枚举和所属错误码，保留 invalid、unavailable、gap、conflict、refresh-required、stopped 和 evidence 等差异 |

每个 step 最多提出一个效果。宿主记录本次操作的请求 ID、类别和正确的 grant。完成时核对精确的 ID、类别和当前实例，重复、错序或已取消的完成不可消费。HTTP 客体提供的是已配置路由键、请求方法、参数与非敏感正文。发往哪里、可用哪些路由、是否附加头或凭证由受控驱动和装配策略决定。WS 资源只能在创建它的会话和操作范围使用，客体提供的 ID 不产生额外权限。HTTP 保留实际状态及 Retry-After。WS 传输携带实际 text/binary 类型、时间及原帧字节，ping/pong 和关闭由驱动在同一预算内处理。持久化连续、来源完全相符的回执覆盖实际结果后才能交付正式行情。零请求、未调用 Recorder、错 ID、错顺序、伪造回执、持久化失败及缺少 finish 都不能发布依赖它们的结果。已证明的空基线仍须有实际观察证据。临时流从不获得生产 Recorder。下游消费一条消息后才允许后继读取，预算和队列限制适用于阻塞等待前后。

Rust 侧保留 Source 异步语义。会话通过 `start(request, driver, clock, recorder)` 启动操作，通过 `next` 返回经核验的输出。持续流每次 `next` 执行同一步进协议。WIT 函数同步返回，运输等待发生在 Store 调用之外。Spot 归档由装配方读取快照，以类型化 Bar 进入回放。Tushare 证券结果携带经核对的查询种类，即使原页为空。每行仅包含原页证实的标识、名称、市场与上市／退市日期。日线输入显式绑定资产类型、量价精度和版本化会话模板，ETF 只支持原始价。自 Binance USD-M 取得的账户原件由调用方显式送入私有 Reference 归一化入口。

Spot 时间窗查询保留 `[start_ms,end_ms)` 和原始成交分页。聚合成交仅定位首个原成交 ID，短页、空页和当前时点无数据返回 `observed-window`，不据此证明完整。精确补齐保留包括首末的 ID 区间，逐项核对实际持久化成交严格连续后方认可 `exact-suffix`；单连接订阅只证明收到实际响应，连续流需要真实基线、订阅、断线缺口补齐、已记录的首段与缓冲切换后才 Ready。确定有缺口、冲突、超时或记录失败时保留最近已确认光标并报告原错误。REST 或 WS 的参考价 null 继续表示当前无参考值。USD-M 历史查询返回每一页已确认的原文回执，包括实际收到的空页。Contract 查询同时返回从原页核验的闭合 1 分钟 Bar。Mark、Index、Funding 历史查询的事实列表为空。产生派生事实时，调用方另行提供冻结输入。USD-M `normalize-usdm-source-row` 消费宿主冻结的 exact bytes、SHA、标的、时间、版本和序列，按现有 `source_cut_row` 输出同原 SHA 的原行及标记价、指数价或 Mark/Funding 配对。宿主以原行 UTF-8 原样封存，按 Domain 来源切片入口重新核对真实行和所有事实。

Spot 成交流的宿主从实际 REST 原始成交页和 WS 成交帧核对标的、成交 ID、来源序列及成交时间。宿主从原文价格和数量去除无效尾零，在标的精度内构造 Domain 成交，再逐字段核对 WIT 候选。原价 `10.000000`、标的价格精度为 2 时，唯一可写入的价格为 `("10", 2)`。前次基线从已确认的回执重读，新增成交经 Recorder 写入并读回后进入连续前缀。`Ready`、`Recovering`、`Lost` 的游标均取自宿主已交付的连续前缀。`Ready` 还要求该前缀与持久证据的当前连续位置一致，并由 Recorder 核对基线、订阅及缺口补齐。 [Binance Spot REST 行情协议](https://developers.binance.com/en/docs/catalog/core-trading-spot-trading/api/rest-api/market#old-trade-lookup) · [Binance Spot WebSocket 成交协议](https://developers.binance.com/en/docs/catalog/core-trading-spot-trading/api/ws-streams/~#trade-streams)

Spot 原始观察保留本次采集的安装身份 `identity.source-id`。规范成交和场所参考价使用经济事实的来源标识 `BINANCE_SPOT`。宿主在采集前核对请求标的、原始 symbol、场所和市场类型。连续成交流在当前连接上取得匹配的订阅确认或目标标的的成交，并经 Recorder 确认后，才有资格报告 Ready。断线后再次建立连接需要重新取得这份证据。

USD-M 显式归一化返回的事件时间、资金费时间和接收时间使用 Domain 的规范 UTC 文本，与来源切片中的时间逐字一致。

正式 Spot Bar 按整页或整帧核验。供应商原文损坏且客体提交空事实时，宿主先保存真实字节和接收时间，读回确认后报告错误。历史查询返回原错误，订阅通过 `Lost` 交付失败状态。有效原文对应的闭合 Bar 遗漏或被改写时，宿主在写入前拒绝。Recorder 写入或读回失败时，返回持久化错误。

Spot 非 Bar 流保留原生文本和二进制处理。对同一合法 JSON 成交内容，文本帧走事实校验和落盘，二进制帧只持久化原文且不附事实。持久化成功后以 Invalid 结束该连接，失败则报告 Evidence。二进制帧不能推进光标或成为后续 Ready 的依据。执行组件区分帧类型，宿主核对事实与本次确认的帧。[Spot 事实流](../plugs/onlyalpha-data-source-binance/component/src/facts.rs) · [参考价核验](../crates/wasm-host/src/source_reference_price.rs) · [成交核验](../crates/wasm-host/src/source_trade.rs)

Spot Reference 网络采集在启动前冻结经校验、排序去重且非空的 symbol 集合、采集时刻和环境。核对 exchangeInfo 与 executionRules 各自的实际路由、请求参数、原文 SHA 和角色，两个请求必须采用同一集合。原文归一化也使用调用方独立持有的范围，宿主校验返回 scope、原件和规范标的集合后才封存。USD-M 的采集时刻与 coverage 区间独立输入，区间为起点包含、终点排除，空终点表示开放。四个响应分别对应 exchangeInfo、fundingInfo、leverageBrackets 和账户。用 [Reference 捕获向量](../plugs/onlyalpha-data-source-binance/tests/reference_capture.rs) 对照同一会话中不同 symbol 集合、错角色或错参数、错标的范围，以及相同四份原文在不同合法 coverage 下的身份差异。倒置区间在归一化前拒绝。

临时历史和临时订阅的核验材料只在本次操作内存中保留。历史 Bar 按实际 HTTP 接收时间确认闭合。临时流以调用方的闭合检查点开始，握手后用本连接首个有效 K 线确定补齐终点。闭合帧取自身序号，预览帧取前一序号。核对恢复上限、真实分页、检查点重叠及逐根连续交付后才返回 Ready。仅收到订阅 ACK 时仍处于恢复中。Ready 后发生连接中断或可恢复读取错误时，宿主先释放本操作持有的旧驱动句柄，按冻结配置退避，再交付 Recovering 并允许新连接。等待服从原操作截止时间和会话撤销。

Probe 的类型化声明在无 I/O 的 metadata 阶段冻结。Spot 默认使用 BTCUSDT，覆盖 connectivity、historical-data、realtime-data、reference-data，支持按声明选择其他目标。Tushare 的 XSHG、XSHE、XBSE 默认目标分别为 600000.XSHG、000001.XSHE、430047.XBSE，覆盖 authentication、connectivity、historical-data。宿主从已验证声明和配置解析同所目标，按类型传 `spot-symbol` 或规范 `instrument`。运行后核对目标、必需检查集合、时序、原件及错误。Spot 整体或单检查可 unavailable，Tushare 的整体状态为空。USD-M 无 Probe 声明时在启动前返回 unsupported。

宿主在交给运输驱动前核对 Probe 标的、路由、参数、正文和本次操作已取得的前置证据。Spot 的历史窗口由本次服务器时间确定，实时深度需从目标订阅收到。Tushare 按采集起点的上海日期冻结日线查询。同一响应可以证明多项检查，每项状态与错误码分别由实际结果推导。

## 券商调用和恢复

WIT `preflight` 只做稳定的命令语义和协议可表达性检查。取消目标的场所映射查询由受授权的读或对账操作完成，关联原提交命令。提交或取消的实际写请求基于持久化 `DispatchObservation`。宿主使用 RuntimeReader 当前资格、当前授权、精确原命令和 Broker 已追加且可读取的派发证据生成资源。以已核验的独立 Provider 请求验证器解读实际拟发送的完整 method/route/query/body，与原命令比较账户、标的、方向、价格、数量、订单类型、时效、客户订单 ID、取消目标和其他实际生效语义。验证器是装配方冻结并核验的独立工件，结果绑定同一请求摘要。客体自报、声明、预检和 URL 检查均不能替代这个核验。凭证注入、签名与发送只接受已核验的同一请求，密钥、签名和签发能力不返回给客体。

原生 `Broker::dispatch` 仍以 `TradingPort::dispatch_observed` 同步消费原派发。WASM 网关通过同一个 Broker 状态机先持久化，再由运行方驱动 WIT 与运输，最后提交核验结果。

| 位置 | 方法与时序 |
|---|---|
| Broker 持久化之前 | `begin_external_dispatch` 复用原命令、能力和 Ready 证明。INTENT 在 DISPATCHED 前固化原安装绑定。只有本次持久化并确认读回的派发可以获得一次性 `FreshExternalDispatch` |
| Broker 异步接线 | `AuthorizedLiveGateway::dispatch_authorized` 可以返回 `LiveDispatch::Pending`。运行方从 `LiveExecution::verified_gateway_parts` 取得 Runtime 读取端和 Gateway，再调用 `WasmBrokerGateway::drive_pending` 驱动 WIT 写操作和运输。真正签名交付前同一次检查消费资格，重新核对原派发、当前 Runtime 资格及有效授权 |
| Broker 完成 | `finish_external_dispatch` 核对原派发、操作状态和唯一关联后追加 RESULT。已核验的交易场所 ACK 映射为 `Received`。缺少已确认的原响应或 RESULT 时保持 UNKNOWN |
| 查询与用户流 | `WasmBrokerGateway::read` 和 `poll_subscription` 使用 `start-read/read-step` 和同一作用域的已确认观察。只读结果与通过 INGRESS 的正式事实各自使用 WIT 定稿分支和对应拥有者 |
| 卸载及接续 | `WasmBrokerGateway::reconcile` 核对原命令、冻结安装、原 Broker journal 和观察双前缀，经 `restore-observations/start-reconcile` 重建状态。只有充分的原查询证据才进入确证结果或否定证明 |

`ExecutionPort::submit` 沿同一准入路径返回 `Submission::Completed` 或 `Submission::Pending`。挂起期间 Runtime 保留原行情及剩余意图，停止读取后续有序输入。宿主通知可查后，Runtime 重读同一个 Broker 派发并续完原行情。LIVE 的原拥有者在首次准入前确认输入开始关系，在完整结果被消费后确认输入和因子状态。恢复时缺少完整关系则暂停策略，继续安全观察、取消与对账。有限回测和 SIM 通过同一个引擎同步推进。

独立核验组件由宿主按冻结 SHA-256 实例化，采用零导入的专用类型化接口。它接收实际已编码请求、绑定上下文或真实观察，返回对应规范请求、派发结果、查询、推送、重放或收敛证明。入口及签名见 [独立核验器实现](../crates/wasm-host/src/broker_verifier.rs)。具体 Provider 工件和实际运输、存储装配归任务 8 验收。

| 权限资源 | 签发与撤销 | 正反场景与观察要求 |
|---|---|---|
| `broker-submit` | 当前 LIVE 人工准入或相应正式运行授权，且同一命令具备原派发记录；卸载即停新单 | 新单有效时发送一次；卸载、意图错配、缺独立请求证明均无签名和发送 |
| `broker-cancel` | 绑定原订单、确切取消命令和当前安全路径授权；独立于新单许可 | 已取消新单许可且具备取消资格时可继续取消；错账户、错订单或缺原派发证据不能发送 |
| `broker-read` | 精确限定账户、Generation、路由和查询，随实例撤销，按当前授权重新取得 | 只读可查看合规账户和订单；不能用同一资源派发提交或取消 |
| `broker-reconcile` | 精确绑定同一冻结工件、原操作、作用域及拥有者已核验的 journal/原始观察前缀 | 发送后 trap/超时保持 UNKNOWN。卸载后旧资源失效，允许带新授权查询同一原操作。缺证或工件、作用域、命令任一错配时拒绝。成功接续也无新的提交请求 |

`record-observation` 只提出原响应记录意图。宿主拥有原响应、实际状态、请求关联和原命令，按原 ObservationStore 语义确认可读取与持久化后才送回回执。Broker 仍拥有 pending，Runtime 应用事实后提供已持久化的对应回执，宿主用现有 `Broker::acknowledge` 核对完整关联后推进。卸载或 Store 丢失不删除 journal、不改写未知结果、不丢弃未确认成交。

### 场所响应与 Broker 状态

宿主维持每次操作的派发证据、是否可能发送、实际请求/响应对及确认过的观察回执。 `dispatch-claim`、`discovery`、`observed-facts` 都是客体提供的待核验结果。经宿主验证的 Provider 协议核验端口接收绑定同一原操作及 journal 前缀的已确认观察，独立从实际字节推导允许提交的原 Broker 对象。宿主比较客体结果和独立结果的规范字段、身份、顺序、来源和错误，按原入口提交。核验端口采用与交易请求核验相同的独立信任边界与已冻结实现，承担协议解释，宿主只依赖通用 Broker 语义。

| 原 Broker 入口 | 必要证据和结果 |
|---|---|
| `RESULT` | `dispatch-claim.original` 与已追加的原派发及唯一实际发送 ID 相等，收到接受或明确拒绝时，回执指向该请求的真实且完整的响应。ACK 必须对应精确原订单及请求身份。已排队但未派发的检查失败不进入 RESULT；已派发但无法证明场所结果时由宿主保留 UNKNOWN。不能用无回执的客体 Rejected 替代 |
| `DISCOVERY` | 使用同一原命令、开始时的 journal 前缀、完整顺序和实际查询回执重新导出原规范结果及 proof。核对重复订单读之间的一致性、成交枚举覆盖和水位。Binance 单一 404、`-2013`、短页、空页或不一致时 `Inconclusive`，不能出具否定证明 |
| `INGRESS` | 每批事实与真实已持久化的响应或 WS 帧逐项对应。恢复帧另核对订阅 ID、epoch、该帧收到时的 journal 前缀及关联命令已有效派发；使用原 Broker 校验、去重和应用回执。拒绝无证、错证、事后前缀或独立解码不一致 |

每种启动请求只接受对应的结果分支。`start-read(trades)` 返回只读的 `trade-query`。`poll` 的事实统一通过 `progress.facts(observed-facts)` 及上述 INGRESS 校验，结束时只接受 `finished`。同一事实不能通过只读分支进入 INGRESS。查询结果、登录或读取订阅状态不能授予同步证明。

`poll` 成功返回前至少取得一条本次从活动订阅接收并读回的原始帧回执，即使该帧没有新增场所事实。空回执、连接结束或订阅失效均不能维持本次轮询的信任。

只读的 `read-proof` 按现有真实查询选择依据。需要场所调用时，`venue` 至少包含本次操作的一条已核验回执，完整覆盖请求和查询对象。对于 Binance Spot 的 `trades(scope, None)` 或 `orders(scope, false)`，宿主先从同一作用域的完整 journal 前缀重建原跟踪提交集合。集合确实为空时，允许 `no-tracked-submits` 证明该前缀上的空列表，允许零场所请求。存在任意跟踪提交时，缺少该提交的完整实际查询证据即拒绝。已由规范事实确认的场所单号随对应 Journal 前缀传给执行与核验工件，后续请求和响应同时绑定该号。早于首次确认的前缀继续使用原客户单号。无法读取前缀、错作用域、有成交序列参数的 Spot 查询、`orders(scope, true)` 和子集为空都不能走本地空集分支。`local-state` 仅用于可由原拥有者核对的本地连接变化，以及已认证 Spot 现金账户的空仓位。它不能替代成交、订单或同步查询证据。验收覆盖同一作用域的空 journal 成功返回且网络调用为零、非空 journal 的无回执拒绝、前缀读取失败、空场所回执数组和错误结果分支。

恢复输入由宿主按不可变 `checkpoint` 和有界批次读取。第一批没有前序回执，后续批次以已核对的上一条原观察序号和 SHA 开始，每批核对完整前后链。每条 REST 记录保留原 method、path、公开参数、完整原命令和 Retry-After。订阅保留原请求。WS 保留真实订阅、epoch 和每条观察的具体 journal 前缀。宿主从实际 journal 携带当时的前缀及原命令和派发序号，让客体重放核对事件到达前的已发状态。记录 hash 由原 ObservationStore 的拥有者计算和核对，重建现行 WS 观察记录时按原帧观察状态 200。有效事实经原拥有者消化。回放完成、同版工件或网络连接本身不能恢复 Ready。

### Broker 收敛与 Ready

宿主将安装时冻结的账号配置按值传给 `check-read`、`check-ingress`、`check-discovery`、`check-synchronization` 和 `check-replay`。Binance 核验器用这份配置核对原始账户响应中的 UID、币种和精度。开始查询时，`start-read` 取得宿主确认的 Journal 前缀、原命令及活动订阅。轮询期间每条帧回执带有该帧实际观察位置的上下文。撤单用原 Runtime 订单视图确认场所单号，对账从原 Journal 读取此前发现的身份与摘要。核验器始终零导入。[Broker 执行契约](../contracts/wasm/v3/broker.wit) · [独立核验契约](../contracts/wasm/v3/broker-verifier.wit)

`start-synchronize` 由已核验的 Broker 作用域签发同步用途的 `broker-reconcile`；该用途绑定账号、完整 journal 前缀和活动订阅。`start-reconcile` 的对账用途另绑单一原命令。宿主在同步开始撤销新单信任，交付可追溯的延后帧，确认原 pending 已消费、订阅 epoch 有效且前缀未跳跃。拿到 `synchronization-observation` 后分别查验实际已签名账户与认证信息、完整 open-orders 回执、所有已跟踪提交的最近相同订单视图和完整成交回执。未派发订单不可出现在开放订单。已派发订单用首次和复查的订单观测核对状态、更新时点、场所订单和客户身份；与 open-orders、原 `RuntimeReader::order_view`、已确认的应用回执和原 Broker `CommandState::Resolved` 逐项一致时才能继续。核对同步期间 journal/订阅变化及实际 `canTrade` 与配置持有的交易权限，经原 Broker 的 `set_connection/set_health/ready` 发布宿主 Ready。认证只返回运输连接及认证观察。ReadOnly、缺页、未知发单、待回执、订阅切换或端口错配都不能授予新单资格。用 [现行同步算法](../plugs/onlyalpha-broker-binance/src/guest_recovery.rs) 和 [恢复向量](../plugs/onlyalpha-broker-binance/tests/support/live/capacity.rs) 核对收敛、错 scope、缺回执和重新收敛，原取消及查询按其独立权限接续。

## 对外 JSON 与验收

新 WIT 使用类型化声明、配置和 Probe 报告。在新插件双边调用上没有 JSON Manifest/Configuration/Probe，当前原生消费者迁移到新 WIT 后清退旧声明接线。涉及可独立导入、导出的正式 JSON 文件时按真实消费者另行确认。下表登记当前仍有效的对外 Schema 入口及必须保留的独立向量；它们不参与新 WIT 内部调用的校验。

| Schema ID / 版本 | 当前正式使用 | 单测设计 |
|---|---|---|
| `urn:onlyalpha:json:plugin-manifest:1` / schema_version 1 | 原生声明由 `Descriptor::from_json` 经 `integration-contract::json_contract::manifest` 校验，对应 Binance/Tushare authoring | 现行固定 Spot 声明通过；同一字节形状中 schema_version 错误、重复 category、固定工作预算不足分别拒绝；结构正确但与实际插件 ID/能力不符后续装配拒绝 |
| `urn:onlyalpha:json:plugin-configuration:1` / schema_version 1 | 上述 parser 校验 manifest 的 `configuration_contract` 定义。用户提供的配置值由 `Registration::validate_public_configuration` 与所属插件校验 | 合法独立非秘密字段定义通过；删除 required 或把 default 定义为超界值分别在结构或字段关系处失败。配置输入取 Spot 合法 environment/profile，混用 Testnet/Public 或出现 token 必须拒绝 |
| `urn:onlyalpha:json:plugin-probe:1` / probe_version 1、2 | parser 校验 `probe_contract` 声明，由 `Probe::parse` 检查绑定。Probe 返回的真实报告由调用方按观测语义校验，不用声明 Schema 验报告 | 合法 Spot 默认标的及 Tushare 交易所映射分别通过；缺失 `probe_checks`、错类型或修改已绑定声明指纹分别拒绝。实际 Probe 的超时或缺项不生成 Ready |
| `urn:onlyalpha:json:tushare-table:1` | Tushare Provider 实际 HTTP 表格输入，经 `protocol::Table::decode` 校验 | 正常 fields/items 成为类型化表。重复 fields 键或行宽不符分别在 JSON 和协议校验时失败。原页随操作确认保存，用于日线、证券和日历重放。 |

[现行 Schema 入口](../crates/integration-contract/src/json_contract.rs) · [Tushare 协议](../plugs/onlyalpha-data-source-tushare/src/protocol.rs)

本阶段通过 `python3 scripts/unit_tests.py` 执行现有 `wit-parser` 契约单测，独立预期核对整个包、world 依赖、函数、资源借用和关键记录/判别项。实际组件实现的检查还须覆盖以下行为，引用已存在的原生独立向量作为预期。宿主及真实客体尚未实现的部分按任务 7/8 验收。

- 同世界同版本但错误摘要、类型/能力声明错配、新增导入或错误资源持有时拒绝。实例化、start、metadata、validate-config 即使遇到恶意返回也无 I/O 或签名效果。通过配置核验的会话只执行当前单次操作的权能。
- Source 原文已收到但 Recorder 尚未落盘时不交付正式输出；缺页、重复、不连续、错误光标、错误请求/响应及临时流伪回执都拒绝。Tushare 缺原采集时间或冻结复权基准不能回放。Probe 真实 I/O 执行及超时受同一边界控制。
- Binder 和独立验证器分别拒绝错工件、错作用域及请求语义差异。发送后崩溃、丢回执、超时、取消以及已确认结果分别取证；核对未完成因果时禁止盲重发。
