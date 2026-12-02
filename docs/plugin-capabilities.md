# 插件能力、接口与历史边界

本清单描述 `plugs/` 的职责和能力边界，配合[仓库架构](repository-product-architecture.md)、[ADR 0149](adr/0149-flat-rust-library-layout.md)、[ADR 0150](adr/0150-product-layout-and-programmable-quant-assets.md) 和 [ADR 0152](adr/0152-unified-runtime-dual-kernel-operators-qlib-dag-and-wasm-plugins.md) 使用。具体输入、输出和错误以对应 Rust 公开接口及正式契约为准。目录、语言、配置声明和能力标签都不能单独证明插件已经接入正式运行流程。

## 组件与能力

| 工程 | 类别 | 负责的能力 | 不负责的范围 |
|---|---|---|---|
| `onlyalpha-market-cn-ashare` | 市场制度 | 冻结证券 Reference、按交易日解析规则、普通人民币 A 股交易时段/价格/数量/结算约束、市场费包 | 行情采集、撮合、券商协议、资金仓位写入；不凭库存在声明完整 A 股或 LIVE 支持 |
| `onlyalpha-market-crypto` | 市场制度 | Spot/衍生品各自的标的解释、不可变规则输入、明确版本的费用与账户模式政策 | 外部数据连接、订单发送、模拟撮合、风控准入；Spot 模型不自动证明 USD-M 能力 |
| `onlyalpha-data-source-binance` | 数据源 | Binance 公开行情协议、标的和日历、历史/实时行情、源序列与重连连续性；Spot 与 USD-M 分别声明能力 | 交易鉴权、私有订单/成交流、市场规则执行、产品存储和正式发布 |
| `onlyalpha-data-source-tushare` | 数据源 | Tushare 日线、证券及交易日数据采集、单位和时间转换、明确基准的复权 | Broker、实时撮合、交易状态；不得把 SDK 综合接口误认为同名 HTTP 端点 |
| `onlyalpha-broker-binance` | 真实券商协议 | Binance 已明确支持产品的签名请求、订单/成交/账户查询、用户流、原操作对账及协议恢复 | 行情数据源、市场制度、实盘启用、资金仓位权威；Spot 实现不自动覆盖期货或保证金交易 |

表中的职责不是对所有产品、端点、账户类型或运行模式的支持承诺。每个插件必须在 README 中列出实际已实现接口与限制；正式装配只安装真实实现，不能用 authoring 配置目录、未接入描述符或空适配器冒充运行能力。

## 接口和实际装配

数据源复用 `onlyalpha-integration-contract::source` 的 `Factory`、`Resource`、`Stream` 等接口。配置、真实安装、凭据、Source grant、不可变采集输入及产品发布分别由所属边界处理。公开行情和私有交易不得共用未经区分的身份或权限。历史、临时行情和实时流各自遵守正式语义，临时输入不能当作已闭合行情。

券商复用 `onlyalpha-broker` 的交易、查询、观察和日志端口。插件产生规范化场所观察，Runtime 通过自己的端口确认应用；发送成功或收到 ACK 不等于已成交。未知结果保留原 command/order/client identity，继续查询和对账，不生成第二个操作盲目重试。

市场插件输出显式输入确定的规则和经济约束。通用订单、费用应用、结算状态、资金、持仓和风险由对应 Rust 库拥有；模拟撮合由 Virtual Broker / Backtest 的所属机制处理。新的市场差异不得以具体市场分支进入 Kernel。

目标架构按 [ADR 0152](adr/0152-unified-runtime-dual-kernel-operators-qlib-dag-and-wasm-plugins.md) 和 [ADR 0155](adr/0155-unified-json-schema-and-wasm-plugin-host.md) 分为四层：L1 内置双内核算子静态编译进 Kernel；L2 因子与组合指标使用类型化 DAG；L3 扩展算子、市场规则和策略使用纯计算 WASM；L4 券商与数据源使用 I/O WASM。L3/L4 均由 wasm-host 承载，前者零外部导入，后者只使用显式授权的宿主能力，不授予任意非确定 WASI。实际驱动、权限和持久化由装配方提供，Provider 业务仍在插件。明确拒绝原生 `.so`／`.dylib` 动态库热卸载。

当前 `plugs/` 下的 Rust 库是现行实现；统一 WASM 迁移按 ADR 0155 的设计和计划逐项完成，不能用现有市场 validate-order WIT 代替全部市场、数据源、券商能力。完成前不得声称已具备完整 WASM 装配。已登记发行 ID、插件身份与历史工件绑定按各自契约处理，不因改目录而重写。

## WIT 能力映射

插件迁移使用 [WIT 与宿主核验契约](plugin-wit-host-contract.md)。下表的测试和夹具是原生入口的独立行为参照。新版 WIT 的宿主执行和插件工件分别由任务 7、8 验收。

| 工程与当前入口 | 目标 WIT 与宿主接线 | 迁移核对 |
|---|---|---|
| A 股 `Factory::resolve`、`Reference::from_record`、`ReferenceAuthority::resolve`，Tushare `mapping::ashare_reference` 使用 Reference 类型 | `market-provider` 的 `equity-references` 构造并冻结 Reference 集合，`equity-reference-set.resolve` 按标的、有效日查询 | 拒绝重叠有效期、错误交易所和未知状态。核对集合和证券指纹。[A 股用例](../plugs/onlyalpha-market-cn-ashare/tests/product.rs) |
| A 股 `PolicyCompiler::version_for/compile`、`CompiledPolicy`，Tushare 日线编译交易时段 | `equity-rules-version`、`compile-equity` 输出交易日、价带、手数、价阶和时段；`equity-settlement` 消费同一冻结政策与实际日历 | 核对规则切换、停牌、日内时段、奇零股条件和下个开放交易日。拒绝其他市场日历及错误规则版。[编译器](../plugs/onlyalpha-market-cn-ashare/src/policy.rs) |
| A 股 `FeePack::compose`、`FeeComposition::bind` | `equity-fees` 消费真正 Broker Fee Contract、日程和来源，`equity-fee-composition.bind` 绑定主题和交易日；Fee 库按公开入口核验 | 明确市场费用和券商合约两套来源，禁止假设零佣金。验证日期适用、费率和绑定变更。[费包](../plugs/onlyalpha-market-cn-ashare/src/fees.rs) |
| Crypto `Reference::document/resolve`、`MarketBinding::resolve`，Binance Reference 捕获和封存调用 | `load-crypto-reference` 接收原件及独立期望 SHA 和资源身份；`crypto-reference.resolve` 返回有效期定位；`bind-spot/bind-usdm` 分别要求已核验资源和账户模式输入 | Spot 与 USD-M 账户/公共资源便于分别核对。拒绝同 ID 的错内容、失效时间和账户配置矛盾。[Reference 向量](../plugs/onlyalpha-market-crypto/tests/market_resources.rs) |
| Crypto `MarketBinding::compile/fee_catalog`、`CompiledPolicy::static_limit_rules/validate_limit/margin_requirement`、`continuous_calendar` | `crypto-binding.compile` 产出可读取的限价、经济条款和原编译正文；`crypto-policy.validate-limit/margin-at`、`crypto-fees`、`continuous-calendar` | 限价和跨保证金区间保留原数值，Execution 用原正文 SHA 复核。验证 MAKER/TAKER、阶梯交界、不同结算模式与缺少费率合约。[规则向量](../plugs/onlyalpha-market-crypto/tests/market_resources.rs) |
| Crypto `SpotRuleSnapshot`、`SpotSimulationPolicy`，原生示例装配为 `NextOpenPolicy` | `load-spot-rules` 与 `spot-rules.model-instrument` 先用实际原文构建冻结标的规格；`bind-spot-simulation` 再绑定回测配置，`spot-simulation.quote/admit/fill` 返回估算、准入建议和费用目标；Backtest/Virtual Broker 保持成交所有权 | 验证当前 BTCUSDT/USDT 模型、一笔完整成交与原已安装费用绑定。估算不授予场所成交或 LIVE 权限。[回测装配](../examples/backtest/src/main.rs) · [仿真向量](../plugs/onlyalpha-market-crypto/tests/spot_simulation.rs) |
| Binance Spot `SpotFactory`、`Resource`、公开 REST/WS | `data-source-provider` 的 `create`、`source-session.profile/trading-calendar`，通过 `start` 枚举选择 instruments、quotes、history、stream-bars、probe | 复用现有异步 Source 语义。正式 K 线页、闭合与预览由实际 Recorder 放行；校验间隔、连续性、光标、重连缓冲、授权 Probe。[Spot 实现](../plugs/onlyalpha-data-source-binance/src/spot_source.rs) |
| Binance Spot `TemporaryBars`、`temporary_history/temporary_stream` | `temporary-history/temporary-stream` 的操作只使用 Source 读权限，检查点是源实际返回的闭合 Bar | 临时流不获得 Recorder，正式历史照常要求持久化。错误检查点与重连缺口明确拒绝。[临时流](../plugs/onlyalpha-data-source-binance/src/spot_temporary.rs) |
| Binance Spot `SpotFactClient`、`TradeContinuity`、`PublicRest::*_observed`、`spot_facts` | 单连接 `spot-facts`、时间窗 `spot-trade-history`、精确成交 ID 补齐 `spot-trade-suffix`、连续流 `spot-trade-stream`、REST `spot-reference-price` 分开表达；宿主在消费者可见前核对原始记录回执 | 正式 Bar Ready 与非 Bar 事件分开。校验为空的参考价、基线、重复、断线补齐，无真实续接证据不推进光标。[连续性用例](../plugs/onlyalpha-data-source-binance/tests/trade_continuity.rs) · [事实向量](../plugs/onlyalpha-data-source-binance/tests/canonical_facts.rs) |
| Binance Spot `SpotMinuteArchive`、`ReferenceCapture`、`reference_store` | 归档的 `SpotMinuteWindow` 仍由装配方按冻结快照提供闭合 Bar；`capture-spot-reference`、`normalize-reference` 产出来源、manifest 和具体 Reference 原件，宿主装配不可变存储 | 文件路径不进入客体。核对两个原始响应、内容身份和不可变重读；PUBLIC_MARKET_DATA、US 的双请求捕获须在 I/O 前拒绝。[捕获向量](../plugs/onlyalpha-data-source-binance/tests/reference_capture.rs) |
| Binance USD-M `UsdmRest::history_observed`、`usdm_facts`、`ReferenceCapture::usdm` | `usdm-history` 区分 contract、mark、index、funding；`normalize-usdm-source-row` 由同一原行、数据版本、序列及接收时间生成冻结切片行；`fetch-usdm-public-reference` 取公开输入，账户和杠杆输入经 `normalize-reference` 显式传入 | 校验品种、原文 SHA、Mark/Funding 同源及四份原响应形成的双 Reference。未接入正式产品流和私有 USD-M 客户端。[事实向量](../plugs/onlyalpha-data-source-binance/tests/canonical_facts.rs) · [捕获向量](../plugs/onlyalpha-data-source-binance/tests/reference_capture.rs) |
| Tushare `DailyFactory`、`HistoricalDays`、`Resource::probe` | `source-session.historical-day-semantic/day-queries/replay-day`，`fetch-day` 按查询取原件，`historical-securities` 为显示证券元数据，`probe` 走授权采集 | 拒绝不同查询或缺失复权基准，核对采集时点、时段、单位与 RAW/前复权/后复权。历史日线以外的分钟、实时和临时能力返回 Unsupported。[原生日线向量](../plugs/onlyalpha-data-source-tushare/tests/native_daily.rs) |
| Binance Broker `ConnectionPort`、`AccountPort`、`PositionPort`、`OrderQueryPort`、`TradeQueryPort`、`FeeEvidencePort`，`SpotBroker::subscribe/poll` | `broker-provider` 的 `start-read/read-step`，按请求返回连接状态、余额、订单、成交、费用和推送事实 | ReadOnly 只授予相应观察。Spot 当前支持余额，完整账户权益不可用；仓位空集按 Spot 语义，成交查询不承诺全局序列。[真实端口](../plugs/onlyalpha-broker-binance/src/gateway.rs) |
| Binance Broker `SpotBroker::dispatch`、`TradingPort::dispatch_observed` | `preflight` 检查可表达性；`start-submit/submit-step` 和 `start-cancel/cancel-step` 分开；宿主获得持久化原派发后才发送 | 核对完整原命令、账户及场所 ID，ACK 只表示接收。USD-M `usdm_order_parameters` 是独立纯协议编码依据，当前无对应 USD-M 派发能力。[协议恢复向量](../plugs/onlyalpha-broker-binance/src/tests/venue_recovery.rs) |
| Binance Broker `SpotBroker::synchronize` | `start-synchronize/reconcile-step` 获取同一活跃订阅、已跟踪订单及账户的收敛证据，宿主结合 Runtime 当前订单和应用回执确认 Ready | 撤销新单信任后，完整收敛可重新开放交易；单独登录、证据不全、未解释的开放订单或未确认回执均不能 Ready。[收敛逻辑](../plugs/onlyalpha-broker-binance/src/discovery.rs) |
| Binance Broker `ObservationStore`、`SpotBroker::checkpoint/open/pending/acknowledge` 与 `Broker::reconcile/resolve` | `restore-observations` 消费宿主核验过的两个前缀；`start-reconcile/reconcile-step` 关联原操作；Host 继续使用 Broker `ingest/acknowledge` 和 Runtime 原应用回执 | 正常重读、错工件、错链头、缺回执、UNKNOWN、已撤销新单许可及 late fill 分别验收。恢复不引入重发。[检查点](../plugs/onlyalpha-broker-binance/src/evidence.rs) · [协议恢复向量](../plugs/onlyalpha-broker-binance/src/tests/venue_recovery.rs) |

## 已存在的受限实现

这些限制必须通过实际能力闭合后才可以删除：

- Crypto 的原生 Reference 和 MarketBinding 库支持确切资源/内容指纹、精确 as-of、Spot 与线性合约规则、账户模式及分段保证金政策；新费用包依据真实 MAKER/TAKER 角色选择费用，并要求调用方提供显式账户 Broker Fee Contract。当前产品的 `SpotSimulationPolicy` 仍是 BTCUSDT/USDT 实验性现金回测模型。规则编译能力不等于对应成交经济、撮合、SIM 服务或 LIVE 已装配。
- Binance 提供原生 Spot 公开行情、Reference 原始响应捕获与不可变目录存储，以及 USD-M 历史 K 线、Mark/Index/Funding 和公开/账户 Reference 的独立归一化。账户与杠杆响应由调用方明确提供；没有因此增加期货私有账户客户端。Spot 双请求 Reference 捕获支持 GLOBAL 的已准入端点和 Spot Testnet，PUBLIC_MARKET_DATA、US 在发请求前拒绝。USD-M 非 Bar 事实的库级能力不等于正式产品已安装相应采集或交易流程。
- Tushare 已有原生日线数据源和正式历史 DAY 链路，绑定加密 Secret Slot、复权基准、原始输入及封存数据身份。Chart 的“1日”仅支持历史查询；分钟行情沿用原流程，DAY 尚不能保存为固定时长的 Workspace、Study 或回测输入。正式范围为沪深股票 2025 年起的封存日线；不据此声称 ETF、北交所或实时支持。
内置模拟场所 [Virtual Broker](../crates/broker-virtual/README.md) 随 Rust 基础库 `libs` 发行，供 BACKTEST 和 SIM 通过 Broker 端口装配。此前独立发行的 `plugin-onlyalpha-broker-virtual` 只用于标识对应历史工件。
- Binance Broker 提供面向现行 Rust Broker 端口的 Spot 协议库，覆盖签名 REST、用户流、原操作对账和检查点恢复。ReadOnly 与 Trading 分开授权，账户余额查询不提供伪造的统一权益快照。当前后端尚未安装私有 Binance Broker 宿主；该库不证明 SIM/LIVE 产品启用或期货交易支持。旧 Python 消费者及有效断言迁完后再清理，不作为生产回退。

Tushare 的 `pro_bar` 在 SDK 中组合基础数据及复权逻辑。纯 Rust 实现应记录原始行情、复权因子和基准范围，验证 `none/qfq/hfq`、单位及 `end_date` 语义；不能悄悄改用另一个静态复权产品。参考 [HTTP API](https://tushare.pro/document/1?doc_id=130)、[通用行情](https://tushare.pro/document/1?doc_id=109)和[复权说明](https://tushare.pro/document/2?doc_id=146)。

## 发行单元与历史身份

现有包名到发行单元 ID 的映射由 `scripts/release_metadata.py` 统一推导。发行单元与源码目录通过真实 workspace 成员及其包声明关联，不能靠去掉一个字符串前缀猜测路径。版本仍从所属 Cargo/package manifest 读取，不另存一份版本号。

| 工程包名 | 已登记发行单元 ID |
|---|---|
| `onlyalpha-market-cn-ashare` | `plugin-onlyalpha-market-cn-ashare` |
| `onlyalpha-market-crypto` | `plugin-onlyalpha-market-crypto` |
| `onlyalpha-data-source-binance` | `plugin-onlyalpha-data-source-binance` |
| `onlyalpha-data-source-tushare` | `plugin-onlyalpha-data-source-tushare` |
| `onlyalpha-broker-binance` | `plugin-onlyalpha-broker-binance` |

这些已经登记的 ID 不因本次命名对齐而重写。发行 ID、包名、Provider/Product identity、接口版本与实现指纹分别管理；例如 A 股历史 Provider `onlyalpha-plugin-cn-ashare` 不等于当前工程路径。旧事实、标签和归档使用原身份。

删除 Python 实现前，必须迁移实际调用方和有效断言，并保留原工件及读取能力。新 Rust ELF、当前插件或当前规则不能冒充旧 wheel、旧规则快照或旧 Generation。历史读取继续校验原 manifest、SHA、工作身份和关联；缺失或不匹配时明确拒绝，不重建、猜测或降级为成功。

## 验证边界

每项能力应覆盖正常值、错误身份与关联、缺失、篡改、取消及适用的未知结果。数据源核对行情边界、单位、序列/去重/断线恢复；模拟券商核对事件顺序、检查点与恢复后结果；真实券商核对签名、预算、未知发送与对账。旧测试中的独立期望值和事故断言必须保留其有效含义，不能以新实现输出生成期望值。

Rust 库按功能验证；公开 API 和用户步骤变化分别使用后端整体 API 测试和前端 Web 测试，统一走隔离的 `onlyalpha-dev`。外部服务或 Testnet 专项记录单独证据，不能替代正式权限检查或授予 LIVE 权限。
