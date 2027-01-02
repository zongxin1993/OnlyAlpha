# onlyalpha-strategy：策略执行契约

## 目的与职责

定义策略作者回调、只读上下文、目标决策和工件绑定。有限回测通过冻结回调读取因子及只读交易上下文，返回目标决策。

本库是 `crates/` 下的 Rust 库，供其他库、后端或插件通过 Rust 公开接口复用。
职责依据[仓库架构](../../docs/repository-product-architecture.md)和各语义所属契约；此说明不新增 Authority，也不替代正式契约。

## 边界与依赖

本库接收调用方提供的回调定义、作者修订和构建证据。产品宿主负责策略冻结发布和正式 Runtime 准入，账户持仓与订单派发由对应模块负责。

直接依赖的仓内库为 [`onlyalpha-domain`](../domain/README.md)、[`onlyalpha-json`](../json/README.md) 和 [`onlyalpha-portfolio`](../portfolio/README.md)。
完整依赖、特性及编译配置见 [Cargo.toml](Cargo.toml)。调用方只能通过公开接口集成，不直接访问私有模块或修改所属状态。

## 公开接口

[分批止盈](src/partial.rs)由 `Management::parse` 成对解析一至两档涨幅和卖出比例。`Management::partial_target` 根据成本、可见收盘、开仓信号 ATR 和已成交的 `PartialStage` 选择最高可达目标，`PartialExit.close_bps` 表示累计比例。`PartialExit.trigger` 采用 [ProfitTrigger](src/management.rs)，`Bps` 按成本基点计，`RiskMilli` 按初始风险的千分之一计。`price` 用成本和可选的每单位风险计算触发价，R 模式缺少正距离时报错。`Management::uses_r` 判断是否有价格条件按初始风险计量，供订单时钟和复核方确认是否限制增仓。`Management::protection` 返回的 `initial_risk_distance` 由实际成本和初始止损决定，移动或减仓后保持不变。`split` 接收初仓、实际持仓、卖出限价与冻结规则，返回 `Reduction` 中的卖量和余量。步长或比例非法时报错，任一部分达不到最小量或最低名义额时返回 `None`。`InstrumentContext::should_observe_exit` 指示作者在减仓挂单期间继续报告清仓信号。委托状态未知时按原委托身份观察。首次观察缺少余量、随后直接成交时，须看见持仓减少才继续清仓。委托身份不连续时不沿用旧清仓信号。分批止盈和按 R 退出都只允许一张原开仓买单，直至净仓归零。回调要求增仓时维持，分别记录 `partial-no-increase` 或 `risk-no-increase`。每根从原规则调用 `Management::for_position`，传入已成交的最高档位（未减仓传 `None`）选择保护线。订单时钟一直保留本轮峰值、入场 ATR 和持仓起点，净仓归零后重置。

[锁盈和移动保护](src/management.rs)由 `Management::parse` 校验两档 `ProfitLock` 的 `LockActivation`、锁定倍数和四选一的移动距离。锁盈、按 R 移动和按浮盈比例退出均须有初始止损。先从原规则调用 `for_position` 传入实际减仓档位，再由 `protection` 根据实际成本、最高可见收盘和开仓 ATR 计算两档价格。`Protection::profit_lock` 取生效的最高档，`effective_stop` 返回所有生效保护价的最大值。比例回撤只针对正浮盈。缺少所需价格或距离时报错，时序与优先级见[策略契约](../../docs/strategy.md#分钟回测策略)。

[持仓计时](src/timing.rs)由 `Management::parse` 校验 `TimeExits`，含两档 `ProgressTarget`、可选 `Stagnation` 和各档余仓期限。持有净多仓时逐根调用 `HoldingClock::advance`，传入回调纳秒时刻、可见收盘、实际开仓成本、入场 ATR 和已成交减仓档位。时钟从 0 开始，记录收盘峰值及其时刻、首次达标、停滞激活和各档成交首次可见的 `HoldingBar`。缺少必要价格或风险输入时返回错误。跨日延续，清仓后新轮使用新时钟。`stagnant_bars` 返回激活后连续未创新高的柱数，`timeout` 返回首个到期的时间条件。`Management::exit_reason` 读取推进后的时钟，依次判断价格退出、时间退出和最长持仓。

[再入场](src/reentry.rs)用 `Reentry` 描述各类 `AfterExit` 和价格检查 `PriceCheck`。`ReentryClock::advance` 按可见顺序输入收盘、成本、入场 ATR 和实际清仓时的 `ClosingFill`，`state` 返回本次空仓的 `ReentryState`，`block` 给出冷却或价格限制。时序、持仓转换或成交不一致时返回错误。`Management::requires_conditions` 统一判断参数是否限于条件策略，按键出现与否校验。启用后逐柱先调用 `OrderClock::prepare_reentry`，将结果传给 `ConditionClock::advance_for_entry`，再经 `OrderClock::apply` 核对订单与风控。价格确认后保持到下一轮，成交关联由宿主负责。 `OrderClock::managed_exit` 返回本次实际由宿主触发的清仓原因。原生策略自行提交的平仓使用普通信号规则，作者填写的原因仅用于说明。

[日内开仓缩量](src/entry.rs)由 `Management::has_daily_size` 判断是否启用。`Management::parse` 分别校验日亏损与日内回撤的两档 `DailySizeTier`，缺少配对、触发线未递增、比例未递减或超界均拒绝。`EntryClock::advance` 根据收盘总权益逐源更新 `EntryStatus::daily_size`。`DailySizeState` 用两个 `DailySizeProgress` 分别保留每档的 `DailySizeHit`，`current()` 返回当前最深档。未配置 `DailySizeRecovery` 时当日不退档。已启用时，连续满足恢复线且权益不下降的分钟收盘推动 `confirmed_bars`，满额时退一档，`recovered` 仅当根可见。退档后可再次触线，换日清除日内进度。缩量与恢复只影响下一笔新开仓。用法见[双市场样例](../../docs/manual-backtest-strategy-validation.md#日内开仓缩量)。

[日内清仓](src/entry.rs)由 `EntryClock` 使用同一份收盘总权益推进。将 `exit_on_daily_loss` 或 `exit_on_daily_drawdown` 置 1 时必须设置对应的日亏损或日内回撤阈值。两项默认关闭。`EntryStatus.daily_exit` 以 `DailyExit` 记录首次触线的时间、权益、基准、基点和原因。原增险单未终结或仍有持仓时跨日保留。日内清仓按实际成交进入回撤类再入场规则。

[开仓限制](src/entry.rs)由 `Management::manages_entries` 判断是否启用。`EntryClock::advance` 仅在单标的、初始空仓、无外部出入金的分钟模型中使用。按回调顺序传入冻结规则、收盘纳秒时刻、账户总权益与实际持仓状态，返回 `EntryStatus`。非递增时间和清仓时缺失原空仓权益均报错。`block` 返回首个有效原因，全部规则及变化供复盘使用。每次回放从空状态重新推进。原生回调的 [OpenOrder](src/callback.rs) 通过 `reduces_exposure` 标明在途单是否减仓，合约开平取规范执行意图。

[开仓规模](src/sizing.rs)由 `StrategyParameter` 的 `Decimal`、`Notional`、`EquityBps` 或 `RiskBps` 表示。`risk_budget` 返回按权益计算的单笔预算，`managed_size` 分别按止损距离和名义上限向下取整后取较小量。`InstrumentContext::opening_block` 在 ATR 缺失、非正或止损距离无效时给出维持原因。`InstrumentContext::opening_quantity` 按买入限价、权益、乘数和数量步长换算。金额不足一步返回零，冻结规则缺失或标的不符时报错。`sizing::opening_hold_reason` 区分零手与换算数量超出目标精度，二者均维持原仓。动态参数只用于原生分钟策略。

[逐轮开仓比例](src/entry.rs)由 `Management::controls_size` 判断是否启用。`EntryClock` 按两次空仓总权益推进 `LossSize` 档位，只在盈利时恢复。`Reentry::tracks_exit` 决定何时核对清仓成交，只调整开仓比例时不产生再入场等待或解除事件。`EntryStatus::size_control` 合并退出、连亏、日亏损、日内回撤、账户权益回撤与可选的试探比例，`SizeControl::effective_bps` 取全部有效限制的最小值。`Management::parse` 按冻结整数参数构建 `DrawdownPlan`，第一档和可选的第二档 `DrawdownTier` 分别指定触发幅度、开仓比例和恢复线。`EntryClock::advance` 每个收盘按可见账户总权益更新 `DrawdownState` 中的跨日高点、档位和恢复确认进度。首个高点非正或时间倒退时返回输入错误。回到高点时清除回撤限制，日内暂停与连亏档位独立。`StrategyParameter::adjusted_size` 按当前权益、委托价、冻结市场规则和初始止损距离返回 `AdjustedSize` 的金额预算、整手数量与下限原因。`AdjustedSize::hold_reason` 区分交易下限和目标精度错误。非法比例、缺失止损距离或无效数值返回策略错误。原生回调使用 `LongAction::Open` 时按冻结的规模模式调整。直接用 `InstrumentDecision::target_quantity` 或 `contract_order` 指定的数量一律按固定数量缩放，即使与预算换算结果相同。比例不会改变已有持仓或挂单，实际成交和准入仍归执行端。

[深度回撤暂停](src/entry.rs)由 `DrawdownPause` 指定暂停与解除幅度、最短暂停期、试探额度和再次暂停期。`EntryClock::advance` 按实仓及增险委托是否未终结推进，原单仍在途时最短暂停期结束也不启动试探。返回的 `DrawdownState::pause` 在首次触发后提供 `PauseStatus`。`PausePhase::probing` 表示试探或受限恢复期，`EntryStatus::block` 仍先决定是否允许增险。按已入账仓位从零变为多仓计次，清仓后核算净盈亏。缺少空仓基准或金额不合法时返回输入错误。

[回撤持仓保护](src/partial.rs)使用 [DrawdownPlan](src/entry.rs) 的 `reduce`、`second_reduce` 和 `exit_bps`。`DrawdownReduction` 定义触发线与累计卖出比例。`DrawdownStage` 在档位与决策原因间转换。`DrawdownPosition::observe` 读取收盘开仓状态、已核实多仓、增仓委托状态与市场网格，首次减仓固定实仓基准，归零重置。`step` 按档返回已触发的 `DrawdownStep`，含触线时刻、余仓目标与实际达标时刻。`ReductionSource` 区分账户回撤、日亏损和日内回撤。`Management` 的 `daily_loss` 和 `daily_drawdown` 各接受两档，`has_daily_reduction` 和 `protects_position` 分别判断日内减仓和持仓保护是否启用。`DailyTrigger` 保留触线权益、参照权益、阈值与累计比例。`selected` 返回目标余仓最少的待执行档，`jumped` 按来源判断是否同柱跨两档。`needs_reduction` 表示待减仓，`split` 按实仓和限价计算差额，不足交易下限返回空值，缺少基准或数量异常返回错误。整仓退出由订单时钟执行，按 [Reentry](src/reentry.rs) 的 `drawdown` 选择冷却、重置与下轮比例。

[条件策略](src/conditions.rs)的 `Conditions::from_record` 校验两个独立的非空条件组，`aliases` 列出条件引用，`declared_aliases` 按冻结参数调用 `required_aliases`，补入止损需要的 `atr`，去重后至多八项。`ConditionClock::advance` 读取当前值、前一柱的值和持仓状态，按单标的跟踪两层条件的连续确认、变化触发和归零后重置。`Evaluation::confirming` 表示当前方向已具备触发资格、仍需后续柱确认。按需输出逐项证据。`interrupt_sequence` 在同标的时间缺口处清空连续确认，保留归零后等待状态。缺值返回未就绪，未声明的别名返回错误。`StrategyParameter::Conditions` 仅供原生入口。订单管理在平仓确认后计数冷却期，按持仓内最高可见收盘价判断移动止损。

[独立信号](src/weighted.rs)通过 `DualSignals` 校验两组方向和阈值，按可见因子决定开多或退出。[订单管理](src/management.rs)的 `Management::parse` 校验冻结的整数参数，`validate_plan` 另查规模与止损的组合。`distance` 返回初始止损距离。`protection` 从实际成本、可见峰值和入场 ATR 计算各条保护线，`Protection::effective_stop` 取有效下限中的最高值。价格输入非法时返回错误。`OrderClock::new` 接收执行端口指定的 `ExitMode`，现货用 `SpotTarget`，合约用 `ContractOrder`。`OrderClock::apply` 按单标的有序收盘和实际仓位生成决策。每次回放使用独立计数，未知订单不重复提交。撤回减仓单期间保留首次清仓原因，确认后按实际持仓退出。撤销决策仅表达请求，成交和终态由执行端口确认。

分档策略的订单时钟适用于单策略独占的单标的净多仓。调用方须从同一执行链提供持仓与挂单，受理和成交身份由执行端口核对。两次回调之间混入外部成交的账户不适用。开仓买单未结时不追加买入。同一张买单的分次成交计入初仓，原单结束后固定数量。初仓尚未确定时，若可见持仓与在途买单的累计成交不一致、委托换号或多张委托并存，返回 `InvalidInput`。分档减仓期间核对可见的委托身份、累计成交量、挂单余量和实仓变化。

[限价参数](src/limits.rs)由 `CloseOffsets::from_params` 校验。成对固定限价返回 `None`，成对基点偏移返回定价规则。原生回调通过 `InstrumentContext::limit_price` 取得价格。相对限价只接受当前收盘价和正的价格步长，买入向下、卖出向上取整，缺少基准或取整后非正时报错。[单因子阈值](src/weighted.rs)按 `SignalThresholds` 中的方向比较，等于边界时维持。

[`weighted`](src/weighted.rs) 的 `thresholds` 校验两个有序的精确十进制阈值，`threshold_action` 比较当前 `signal`。`long_when` 按可见时钟、已确认持仓和在途订单生成 `LongAction`，拒绝同时开平、错误标的和不支持的持仓方向。`spot_decision` 生成目标数量，`contract_decision` 使用单向净仓合约限价意图，平仓按实际持仓只减仓。均由调用方指定开、平、维持三种理由。

[`InstrumentStrategy::declared_factors`](src/callback.rs) 默认返回作者的 `FACTORS`。组合策略从冻结参数独立声明别名，原生装载器核对实际绑定与声明完全相同。[`weighted`](src/weighted.rs) 的 `valid_alias`、`weights`、`aliases` 校验 2 至 8 个 `weight_q18_<别名>` 非零有符号整数权重，绝对值合计必须为 10¹⁸。`signal_inputs` 按别名连接权重与当前有效值，绑定不齐时报错，成员缺值时返回 `None`。`long_action` 接受当前只读上下文及调用方提供的定点求和函数，返回 `LongAction`。默认正信号空仓开多，负信号按实际多仓平仓。`blend_thresholds` 校验可选的整组开平阈值和方向，方向 1 高开低平，方向 −1 低开高平。等于阈值、缺值或在途时维持。时间错位、非预期空头或求和失败均返回 `StrategyError`。

[`callback`](src/callback.rs) 提供 `InstrumentStrategy::on_bar` 和 `PortfolioStrategy::on_rebalance`。上下文分别提供当前标的或该期候选截面、已绑定因子、策略归属持仓和未完结订单、账户摘要及冻结参数。宿主应从同一可见截止点取得上下文事实，并按回调契约统一顺序和十进制表示。单标的决策可维持或指定目标总数量。组合决策可维持或指定完整目标权重。`PortfolioDecision::target_weights_unlisted_zero` 接收当期候选集，校验提交的每个标的及权重后去掉零权重行。显式填零和省略目标等价，空表表示清仓。候选集内的并列值按标的 ID 排序。决策构造器统一目标数量和权重的十进制表示。未知因子别名及非法目标返回 `StrategyError`。

[`CallbackStrategy`](src/callback.rs) 是 Rust 宿主的回调端口，提供已核验的策略定义、执行绑定指纹及两种回调。WASM 宿主实现此端口。受信任的原生宿主先核验可执行文件 SHA-256，用 `NativeInstrumentRegistry` 和 `NativePortfolioRegistry` 分别安装单标的与组合静态入口。每种入口表只安装一次，并拒绝同名条目。`artifact_manifest` 将可执行文件摘要与对应的 `ENTRY_POINT` 绑定。`load` 核对冻结定义中的清单摘要、触发类型和因子声明，再使用登记的回调。组合装载接受 `PortfolioWeeklyClose`，成功后可交给 Runtime 的 `PortfolioCallback`。回测参数从冻结上下文读取。

[`NativeInstrumentRegistry::execution_fingerprint`](src/callback.rs) 从规范的冻结定义摘要推导单标的原生回调身份，拒绝非小写 SHA-256。装载时和无成交回测冷读时使用同一公式。该接口不装载工件，也不授予执行权限。

原生单标的合约策略可以用 [`InstrumentDecision::contract_order`](src/callback.rs) 返回一个已校验形状的限价委托意图。用 `OrderIntent::contract_limit` 构造张数和显式开平约束，决策原因随意图返回。该动作由支持此契约的 Runtime 装配接收并继续风控和准入。现金单标的回调使用 `hold` 或 `target_quantity`，其中目标数量为零表示请求平仓。

同一可执行工件在每次启动时都必须使用相同的完整静态入口表，保证入口名始终绑定同一回调和因子声明。该关联由受信任的宿主负责。原生策略作者负责保证相同的冻结定义和回调输入产生相同的决策。

[`WeeklyMomentumTop10`](src/weekly_momentum_top10.rs) 使用当期候选及冻结因子绑定提供的 `momentum` 评分调用组合库。成功时返回十只各占 10% 的目标。冻结参数 `max_replacements` 缺省时直接选择动量前十，传入 0 到 10 的整数时启用 Top-K Dropout。先补空位，再用评分严格更高的候选替换现有持仓，主动换出数量受该参数限制。

未完结订单或有效候选不足十只时整批维持。启用 Dropout 后，任一正数量持仓缺席候选投影或缺少评分也整批维持。回调先校验参数，非法类型、越界值或其他输入错误按 `StrategyError` 返回。

[`StrategyDefinition`](src/definition.rs) 提供规范记录的构造及读回校验、工件 SHA-256 和回调声明比对。记录绑定 WIT 版本、触发范围、因子版本、参数、投资域、Bar 语义、交易日历和可见规则。通过 [WASM 宿主](../wasm-host/README.md#公开接口) 装载实际组件。

[`freeze`](src/freeze.rs) 接收调用方从原归属取得的不可变作者修订、构建证据、源码和 WASM 字节、各别名对应的因子修订及表达式摘要。作者修订提供已校验的生效参数和精确输入约定。`FreezeMaterial::prepare` 核对源码及工件摘要、作者与构建关联和完整因子集合，构造 `StrategyDefinition`，通过 `ArtifactVerifier` 取得工件验证绑定，再返回定义、冻结来源和验证绑定三份材料。`FreezeMaterial::verify` 重建以上材料，与留存原件逐项比对；缺少因子、正文或来源不匹配、宿主拒绝等情况返回 `FreezeError`。作者与构建来源不参与定义指纹。调用方负责从权威处取得和认证原始记录；正式 Freeze 命令、策略身份发布、持久化和 Run 准入仍由产品边界承接。

公开入口以 [`src/lib.rs`](src/lib.rs) 为准；以下为当前公开模块和重导出，详细签名、方法和前置条件以源码及 `cargo doc` 为准。Rust 库接口不等同于面向 Web / Agent 的版本化控制 API。

```rust
pub mod callback;
pub mod definition;
pub mod freeze;
pub mod weekly_momentum_top10;
pub use record::record_fingerprint;
```

## 状态与生命周期

作者回调首版无私有跨事件状态。因子窗口及其检查点由计算库和 Runtime 管理，冻结定义绑定精确参数、工件和输入约定。运行事实、订单和经济状态的持久化与恢复由对应所有者负责。

## 使用与验证

在调用方 `Cargo.toml` 声明本库路径依赖，从上述入口选择类型或端口；配置、输入记录与身份必须按对应正式契约构建。

两份 Rust 作者示例通过库的公开接口表达[双均线目标数量](../../examples/strategy/moving_average_strategy.rs)和[每周动量前十目标权重](../../examples/strategy/weekly_momentum_top10.rs)。[归档回放测试宿主](../../plugs/onlyalpha-data-source-binance/tests/archive_replay.rs)编译周动量作者文件，通过 `NativePortfolioRegistry` 登记并按冻结定义装载。回调上下文由宿主提供。

库单元测试覆盖回调、冻结定义和证据校验，独立测试文件位于 [`src/tests/`](src/tests/)。在仓库根目录运行 `python3 scripts/unit_tests.py --package onlyalpha-strategy`。

一级目录仅允许 `src/`、`tests/`、`examples/`、`benches/`，按需创建。编译资源归入 `src/`，专用测试数据随测试组织，共享参考数据使用根目录 `test-data/`。
