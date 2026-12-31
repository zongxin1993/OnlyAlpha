# onlyalpha-wasm-host

## 目的与职责

本库承载 [ADR 0152](../../docs/adr/0152-unified-runtime-dual-kernel-operators-qlib-dag-and-wasm-plugins.md) 的 L3 确定性计算和扩展算子双内核认证，以及 [ADR 0155](../../docs/adr/0155-unified-json-schema-and-wasm-plugin-host.md) 的 L4 数据源、券商调用与受限 I/O。

- 配置确定性 `wasmtime` 引擎（启用 Component Model、fuel 计量与 Cranelift NaN 规范化；关闭 threads、relaxed SIMD、memory64、epoch interruption 与 debug info）。
- 严格封禁一切 WASI 与隐式外部导入，并在编译加载阶段校验导出的接口名、函数集合及完整参数和返回值签名。扩展算子、市场规则与直接返回订单意图的策略使用 [WIT v1](../../contracts/wasm/v1/onlyalpha-plugin.wit)。按冻结定义装载的单标的和组合策略使用 [WIT v2 回调](../../contracts/wasm/v2/onlyalpha-strategy.wit)。
- 每个 Store 的 WebAssembly 表元素按总数计入预算。每次调用受线性内存、燃料和宿主侧 Component Model lifting 内存（`hostcall_fuel`）限制。超限和 trap 使本次调用失败并隔离其他插件状态。
- 严格按 `DECIMAL28_HALF_EVEN_Q12_V1` 普通十进制字符串格式校验跨边界数值（拒绝科学计数法、`-0`、空白及精度／标度越界）。
- `CertificationRequest::golden_cases` 必须提供独立计算的参考输入和预期，并至少包含一个有效数值。准入器同时检查双内核逐点等价、多前缀因果、warmup／null、燃料确定性，以及在新实例和已有状态上恢复快照的结果。`max_certification_fuel` 约束从首次实例化起的整轮客体执行，包含读取元数据和拒绝损坏快照所消耗的燃料。全部检查通过后签发 `ReadyCertificate`，其摘要绑定参考用例的输入与预期。
- 管理扩展算子、市场规则与策略三类 L3 插件的运行期热加载、精确 SHA-256 与参数绑定回放校验、热卸载与线性内存回收统计。

## 边界与依赖

- 负责版本化 WIT 核验、沙箱、算子认证、插件生命周期和 I/O 权限、预算、回执核验。
- Broker 和 Runtime 分别拥有券商命令与交易经济事实。装配方提供冻结路由、时钟、运输驱动、实际持久化端口、独立 Provider 核验工件及正式授权。Provider 专有协议由插件和核验工件解释。
- 直接依赖 `onlyalpha-domain`、`onlyalpha-strategy`、`onlyalpha-operators`、`onlyalpha-broker`、`onlyalpha-runtime`、`onlyalpha-json`、`onlyalpha-fee`，以及 pinned `wasmtime`、`wit-parser`、`sha2`、`serde`、`serde_json` 和用于校验 USD-M 目的地址的 `http`。库内组件夹具使用 `wat` 和 `wit-component`。全库遵守 workspace `unsafe_code = "forbid"`。

[`onlyalpha-json`](../json/README.md) 提供规范记录编码及字节计量。

## 公开接口

[策略插件适配](src/callback_plugin.rs)在进入插件前拒绝原生分钟策略专用的条件组、名义金额和权益基点参数。现有回调 WIT 不传输这些参数。

[现货 K 线复核](src/source_bar.rs) 对照原始报文检查历史成交量和成交额，保留实际有效小数位。聚合成交量不受当前委托最小数量步长截断。委托数量和报价的校验仍使用原交易规则。

`WasmSourceSession::io_budget` 提供本次安装冻结的 I/O 预算，供整批采集共享同一截止时间。[Source 会话](src/source_plugin.rs)

公开入口位于 [src/lib.rs](src/lib.rs)：

- 配置与指标（[src/config.rs](src/config.rs)）：`ResourceBudget`、`WasmHostEngine`、`HostMetricsSnapshot`、`MIN_MEMORY_BYTES`、`HARD_MAX_MEMORY_BYTES`、`HARD_MAX_ARTIFACT_BYTES`、`MIN_HOST_LIFT_BYTES`、`HARD_MAX_HOST_LIFT_BYTES`、`HARD_MAX_SNAPSHOT_BYTES`、`HARD_MAX_OUTPUT_ITEMS`、`HARD_MAX_TABLE_ELEMENTS`、`HARD_MAX_INSTANCES`、`HARD_MAX_TABLES`、`HARD_MAX_MEMORIES`、`HARD_MAX_FUEL_PER_CALL`、`HARD_MAX_CERTIFICATION_FUEL`。
- 契约与绑定（[src/contract.rs](src/contract.rs)）：`WIT_CONTRACT_VERSION`、`HOST_RUNTIME_VERSION`、`EXTENDED_OPERATOR_INTERFACE`、`MARKET_RULE_INTERFACE`、`STRATEGY_INTERFACE`、`NUMERIC_POLICY`、`MAX_DECIMAL_PRECISION`、`MAX_DECIMAL_SCALE`、`MAX_CANONICAL_PARAMETERS`、`MAX_PARAMETER_KEY_BYTES`、`MAX_PARAMETER_VALUE_BYTES`、`PluginKind`、`ArtifactBinding`、`ReadyCertificate`、`CallOutcome`、`OperatorMetadata`、`MarketRuleMetadata`、`MarketRuleInput`、`MarketRuleDecision`、`StrategyMetadata`、`Error`、`Result`、`sha256_hex`、`is_valid_sha256_hex`。
- 插件句柄与认证（[src/operator_plugin.rs](src/operator_plugin.rs)、[src/certification.rs](src/certification.rs)、[src/market_rule_plugin.rs](src/market_rule_plugin.rs)、[src/strategy_plugin.rs](src/strategy_plugin.rs)）：`WasmExtendedOperator`（实现 `onlyalpha_operators::execution::VectorKernel`）、`WasmOperatorStream`、`MAX_OPERATOR_ARITY`、`MAX_OPERATOR_WARMUP`、`MAX_VECTOR_CELLS`、`CertificationRequest`、`GoldenCase`、`WasmMarketRulePlugin`、`WasmStrategyPlugin`。
- 回调策略（[src/callback_plugin.rs](src/callback_plugin.rs)）：`CallbackExecutionBinding::new` 将冻结 `StrategyDefinition` 的指纹、当前宿主执行契约版本和完整 `ResourceBudget` 绑定为一份记录，可通过 `to_record`／`from_record` 写出并读取。`WasmPluginManager::load_callback_strategy` 接收定义、执行绑定、原始 `.wasm` 字节和可选预算。先核对定义指纹、宿主版本及生效预算，再校验工件 SHA-256、完整 WIT v2 签名、触发类型与因子别名。`WasmCallbackStrategy::binding` 返回已核对的执行绑定，`CallbackExecutionBinding::fingerprint` 对完整规范记录取 SHA-256。宿主通过 `CallbackStrategy` 端口将同一执行指纹和回调结果交给 Runtime。`on_bar` 返回维持或目标总持仓，`on_rebalance` 返回维持或目标权重表。空权重表表示清仓，未知订单和因子缺值均有明确的输入状态。交易执行和策略归属由调用方按正式契约处理。
- 策略冻结工件验证（[src/manager.rs](src/manager.rs)）：`WasmPluginManager` 实现策略库的 `ArtifactVerifier`。首次验证使用管理器默认预算，复核使用原绑定中的完整预算并核对宿主执行契约版本。两者走同一回调装载校验，返回实际通过校验的 `CallbackExecutionBinding`。
- 热插拔生命周期管理（[src/manager.rs](src/manager.rs)）：`WasmPluginManager`、`LoadedPluginSummary`、`UnloadReceipt`。
- `WasmPluginManager::load_market_provider` 核对实际组件的 SHA-256、精确零导入 world 和冻结声明。返回的会话提供 A 股 Reference、政策与费用，以及 Crypto Reference、政策、保证金和 Spot 仿真入口。资源句柄限于当前 Store，卸载时撤销调用资格。[市场组件会话](src/market_provider.rs)
- [`WasmMarketSession::open_frozen`](src/market_provider.rs) 供已冻结的市场规则独立复演。调用方提交原件、安装声明和资源预算。每次调用核验摘要、零导入 world、声明及预算，失败即拒绝。相同工件可复用编译码，Store、调用额度和资源句柄随新会话独立创建和释放。
- [ResourceBudget::to_record 和 from_record](src/config.rs) 保存并恢复全部 11 个资源上限。恢复时按本机整数范围及宿主硬上限校验，拒绝缺项、额外字段和无效值。
- [spot_market::SpotMarket::load](src/spot_market.rs) 接收组件字节、安装声明、预算、选定产品、单标的规则原件、日历与场所标识。宿主核对原件 SHA、带原件摘要的来源、UTC 采集时间、规范 symbol 内容和规则指纹。`instrument()`、`calendar()` 和 `snapshot()` 返回对应的标的、日历及快照只读引用。原始文件与发行身份由装配方留存。
- `SpotMarket::bind` 消费当前规则句柄，接收单簇现金回测的 `RunConfiguration` 和模拟费率，返回实现 Runtime `NextOpenPolicy` 的 `SpotPolicy`。它在同一组件实例上执行分析报价、规则准入和整笔成交，用 [Fee Catalog](src/spot_market/fee.rs) 独立核对报价、绑定、估算及评估。部分成交、费用绑定与原时刻不一致、作用域或组件输出不符均返回 Runtime 回测错误。策略、撮合、入账及事实核验仍由 Runtime 和模拟券商负责。
- [`SpotPolicy::required_baseline_quote`](src/spot_market.rs) 从 [WIT 市场接口](../../contracts/wasm/v3/market.wit) 的 `quote` 返回值读取错误类型。只有客体明确返回 `invalid` 时，才向 Runtime 保留原始报价错误码。其他客体错误、宿主调用失败和校验错误按普通错误返回。`admit` 的拒单仍是市场准入结果。
- [`SpotPolicy::verify_retained_entry_fee`](src/spot_market.rs) 接收冻结执行绑定和已由 Runtime 核对价量、时间的基准报价。它从原执行配置恢复费用主体，按冻结费表和精确名义额重算分析报价，逐项比对明细和摘要。原件不符时返回错误，冷读不启动市场组件。
- `WasmPluginManager::load_source` 和 `load_broker` 按 [WIT v3](../../contracts/wasm/v3/authority.wit) 和冻结装配信息检查实际组件，再发布会话。`source_plugin` 提供 Source 操作、持久 Recorder 和日线证据读取入口。`io` 定义有限队列、绝对截止时间、类型化运输请求和驱动端口。[Source 会话](src/source_plugin.rs) · [运输边界](src/io.rs)
- `load_source` 分别接收查询、Reference 与日线回放的 `SourceVerifierInstallation`，每项绑定独立审核的 SHA-256、实际组件字节和对应零导入 world。同一 world 重复安装或工件与 world 不匹配时拒绝。缺少对应工件时拒绝该操作。`WasmSourceSession::bind_daily_evidence` 保存原安装的工件、路由和凭证版本，以及日线请求与已确认批次。回放经 `DailyEvidence` 从原拥有者一次读回完整证据。[Source 核验接口](../../contracts/wasm/v3/source-verifier.wit)
- [`SourceOutput::Bar`](src/source_plugin.rs) 持有 `Box<StreamEvent>`。`bar_event()` 可借用其中的 K 线流事件，其他输出返回 `None`。[券商 HTTP 观察](src/broker_plugin.rs) 的 `BrokerObservationBody::Http.request` 持有 `Box<HttpRequest>`。这两处堆分配只涉及宿主 Rust 类型，WIT 和观察记录编码保持不变。
- 历史证券或区间日历查询要求传入 `SourceRecorder`。宿主按冻结 HTTPS 端点、操作请求和实际原页核验结果，完成原页保存、读回和确认后交付 `SourceOutput::HistoricalLookup`。`replay_historical_lookup` 用原请求、原回执和同一安装重新核验，适用于重开后的读回。[查询与回放](src/source_historical_lookup.rs)
- Broker 独立核验工件以安装时冻结的配置核对账户、环境和币种精度。查询和流核验使用宿主从该次观察对应的 Journal 前缀读出的原命令、派发位置和订阅身份。装配检查精确 WIT 后，在独立零导入、零句柄 Store 运行核验。[Broker 核验接口](../../contracts/wasm/v3/broker-verifier.wit)
- 装配方可用 `SourceObservation::encode/decode` 和 `ConfirmedDailyBatch::encode/decode` 保存及读回原始观察与日线批次。读回时分别传入冻结路由或预期的批次绑定。券商存储使用 `BrokerObservation::encode`，重开时经 `WasmBrokerSession::observation_reader` 对照原 Journal 重建派发和观察位置。读取限于调用方指定的字节预算，版本或关联不符时拒绝。[观察记录](src/observation_codec.rs) · [日线批次](src/source_daily_codec.rs)
- Broker 会话经 `gateway` 接到原 Journal、观察存储和授权端口。用 `LiveExecution::verified_gateway_parts` 取得 `drive_pending` 所需的 Runtime 读取端和 Gateway。`read`、`poll_subscription`、`synchronize` 和 `reconcile` 分别处理查询、推送、同步与对账。读操作交付前的授权同时核对实际运输请求和本次查询、订阅或原命令。实际签名发送接收 `CheckedTrade`，它绑定完整已核验的请求和原派发记录。[Broker 会话](src/broker_plugin.rs) · [宿主契约](../../docs/plugin-wit-host-contract.md)

所有沙箱、契约、认证与绑定错误均通过 `Error` 以 Fail-Closed 语义返回，不触发宿主进程 panic 或状态污染。

## 状态与生命周期

- `WasmPluginManager` 以 `RwLock<BTreeMap<String, LoadedEntry>>` 持有当前已加载的已编译组件与元数据；扩展算子仅在自动双内核认证全部通过并签发 `ReadyCertificate` 后方可注册为 READY。
- `SpotMarket` 和 `HistoricalMarketRules` 在进程内按各自的 WIT world 最多保留一份已编译代码。每次打开都核对传入的字节、SHA-256、资源预算、句柄上限、WIT 和声明，重新创建 Store 并绑定本次规则原件。替换代码不影响已打开的实例。热加载管理器和需要外部访问权限的插件不使用这两份缓存。
- 每次向量求值、市场规则校验和策略 `on_event` 均在独立的全新 `wasmtime::Store<SandboxState>` 中运行，调用结束后立即销毁 Store 并回收全部线性内存。
- `WasmOperatorStream` 独占一个隔离 `Store`，保存增量事件状态，支持 `capture_state`／`restore_state` 跨新实例确定性恢复；`WasmPluginManager::unload` 从注册表移除插件并报告剩余引用。已有事件流继续持有自己的 Store，释放后可通过 `HostMetricsSnapshot::live_linear_memory_bytes` 核对内存回收。
- 历史回放通过 `ArtifactBinding` 核对 `.wasm` SHA-256、WIT 契约版本、宿主执行契约版本与规范参数。准入或执行语义变化会改变宿主执行契约标识；WIT 版本单独绑定客体接口。
- L4 在安装阶段仅链接 authority 资源类型。卸载撤销原会话权限并唤醒正在等待运输的调用。恢复时重新核对冻结安装与原双前缀，原派发只可继续观察或对账。
- `ExplicitTlsRoots` 接收装配方提供的有限、非空 PEM bundle。具体运输驱动负责解析证书、绑定冻结路由及核验证书链和目标主机。[I/O 端口](src/io.rs)
- Spot 成交由宿主在写入 Recorder 前逐笔核对原始响应。历史查询按请求窗口裁剪原始成交，精确补齐从首个 ID 逐页核对到末个 ID。写入并读回后才推进位置，连续订阅从已确认的成交恢复游标。
- `WasmSourceSession::probe_target` 根据冻结声明、已验证的场所配置和用户选择确定探测标的。`start` 接收该标的，宿主用本次请求、响应、深度帧和时钟逐项核验报告。Tushare 的认证、连接与历史数据检查可共用一次日线响应，各项保留各自的结论和错误码。[探测核验](src/source_probe.rs)
- Broker 轮询一旦开始接收，出错或被取消都会使当前订阅及新单资格失效。重新订阅后须完成账户同步。对当前订阅发起获准的同步会先暂停新单，再读取订阅证据并核对账户和订单；证据读取失败时保持暂停。
- USD-M 历史 Contract 查询交付闭合 Bar 和原页回执，Funding 查询交付原页回执。MARK／INDEX 通过 `UsdmReferenceHistoryBinding::from_exchange_info` 绑定调用方冻结的公开目录原件与独立 SHA，再由 `WasmSourceSession::start_usdm_reference_history` 请求闭合 1m 窗口。缺目录证明、发起过早、覆盖不全或事实与原页不符时拒绝交付整窗参考价。`normalize_usdm_source_row` 继续接受冻结的点式参考价及资金费配对原行。[Source 会话](src/source_plugin.rs) · [目录绑定](src/source_usdm_history_binding.rs)
- USD-M 普通资金费接受官方 `Regular` 和既有输入表示。宿主使用原文独立校验 MARKET MARK 与费率在同一经济边界的配对及来源，保留原始字段字节。特殊或未知费率类型仍拒绝。[原行验证](src/source_facts.rs)

`load_strategy` 在加载时冻结规范参数。回放时将保存的完整 `ArtifactBinding` 传给 `get_strategy`，管理器在同一把读锁内核对绑定并返回句柄。`on_event` 接收与 `required_factors` 逐名匹配的因子和只读账户状态，始终使用句柄自己的参数。同一插件 ID 卸载后以其他参数重载，已有句柄仍按原参数执行。

条件组只供原生回调。现有策略 WIT 不传输条件对象，宿主遇到该参数时返回输入错误。

回调句柄持有冻结定义、已验证的编译组件及 `ResourceBudget`。句柄随最后一个引用释放。每次回调创建独立 Store，实例化和执行共享一次 fuel 配额。送入客体前限制候选、归属持仓及订单合计 10 万行，候选因子矩阵最多 20 万单元。账户只提供时间、现金和权益。组合决策的原始输出行数同时受候选数量和 `max_output_items` 约束。宿主逐行校验标的资格、唯一性及权重，再去掉合法的零权重行。

## 使用与验证

从仓库根目录分别运行本库单测和功能测试。

```bash
python3 scripts/unit_tests.py --package onlyalpha-wasm-host
python3 scripts/func_tests.py --package onlyalpha-wasm-host
```

需要单独复核时，运行以下目标。[市场规则功能测试](tests/portable_market_rule.rs) 读取随测试保存的同一份 `.wasm`，先核对 SHA-256，再逐字段核对买入放行和卖出拒绝的结果。

```bash
python3 scripts/func_tests.py --package onlyalpha-wasm-host --test portable_market_rule
```

[历史 Bar 规则宿主](src/market_history.rs)按实际组件摘要和零导入 world 加载插件，核对插件身份与版本，将已选配置和快照绑定到该实例的规则资源。每次 `check_page` 携带原请求、页首在完整序列中的行号及规范 Bar 正文。调用方核对整段覆盖并保存完整输入摘要。规则拒绝携带违规位置和原因，宿主调用失败则无法提供判定。

`FrozenSource::install` 按分别钉住的 SHA-256、实际 WIT 和插件身份装载冻结行情执行、核验工件，检查配置及创建后的 profile。`read` 在两个新 Store 中对相同原件和查询分页执行，核对来源、规范 Bar、事实 ID、请求轴及完整状态，返回 `FrozenOutput`。宿主拒绝超出对象、行、页、fuel 或内存限额的读取。[冻结行情宿主](src/frozen_source.rs)

[`FrozenReferences::install`](src/frozen_source/references.rs) 使用独立的零导入参考行 world。每个安装固定一个角色、数据版本和原件摘要。`read` 用同一 `FrozenRequest` 和 `FrozenObject` 逐页核对执行与核验结果，验证可见时间、原始行、事实身份及同源结算配对。完整通过后交付 `FrozenReferenceOutput`，包含可并入 `OnlyMarketSourceCut` 的原始行、逐行主事实 ID 和来源声明。错误、缺件或错序均不返回部分结果。

`source_plugin::HistoryDeployment::install` 从受保护的 WIT 声明、配置、profile、核验工件和路由创建在线会话。`WasmSourceSession::read_history` 经实际 History 接口及调用方的持久 `SourceRecorder` 返回规范 Bar。离线重放可使用 `RecordedHttpTransport` 按原路由、主机、端口、路径与编码后的完整查询，逐页交付已核 SHA-256 的只读 HTTP 原始响应，并在结束后核对输入已耗尽。[历史查询入口](src/source_history.rs)
