# 单股与截面策略的 Python 接口设计草案

**状态为当前作者接口设计。** 策略采用 Python／Rust 回调，JSON 声明式策略链路已退役。Rust 回调、冻结材料、WIT v2、单标的回调回测和组合回测的库级装配已实现。Python 构建服务、正式发布及 SIM／LIVE 接线的待建设内容以第 6 节为准。[策略契约](../../strategy.md)

## 1. 作者写什么

人在 Web 写 Python，或由 Agent 经正式 API 创建同样的策略草稿。每份源码定义一个 `Strategy` 子类。作者实现 `on_bar` 或 `on_rebalance`。两个示例都在回调方法上用 `@strategy` 声明决策范围 `scope`、触发事件 `trigger` 和因子依赖 `factors`。具体标的来自运行绑定的投资域。单标的回调对宿主传入的当前标的设置目标数量，多标的回调在本期候选池中选股并返回按标的 ID 索引的目标权重表。宿主按冻结修订选择入口、构造只读上下文并调用回调。依赖绑定在冻结时解析到不可变版本。因子继续由 Rust 从声明式表达式计算；同一因子可以供多种策略使用。

**文件命名。** 入口类使用大驼峰命名，文件名取该类名的 `snake_case` 形式并加 `.py` 后缀。例如，`MovingAverageStrategy` 对应 `moving_average_strategy.py`，`WeeklyMomentumTop10` 对应 `weekly_momentum_top10.py`。按本草案，Web 根据入口类名生成草稿文件名，加载时校验源码中恰有一个策略入口类。文件名用于组织源码；策略身份及运行绑定以第 5 节的冻结修订为准。

**范围由谁一起做决策决定。** 全市场排名可以作为单股策略的一个输入。反过来，即使输入全是逐股收益率，只要多只股票需要竞争同一笔预算、共享换仓名额，就应对整个组合调用一次。

| 接口 | `instrument` 单股决策 | `portfolio` 截面决策 |
| --- | --- | --- |
| 调用单位 | 一个触发事件中的一个标的 | 一个调仓事件中的整个策略投资域 |
| 作者入口 | `on_bar(self, ctx: InstrumentContext) -> InstrumentDecision` | `on_rebalance(self, ctx: PortfolioContext) -> PortfolioDecision` |
| 因子视图 | `ctx.factors[别名]`，当前标的在该时点的值 | `ctx.universe`，按标的身份有序的只读表，每行含标的和全部已绑定因子 |
| 交易视图 | 当前标的、该标的的策略持仓与未完结订单、只读账户摘要 | 策略组合的持仓、未完结订单、只读账户摘要，包括已调出投资域但仍持有的标的 |
| 一次返回 | 维持或设置该标的目标数量 | 维持或提交一份组合目标权重表 |

两类上下文都提供事件时间 `ctx.as_of`、不可变参数 `ctx.params` 和稳定的标的身份。上下文只在本次调用有效。持仓与在途订单按运行绑定的策略组合归属读取，账户摘要反映绑定账户；策略不能把同账户其他策略的仓位当作自己的仓位。跨标的预算由组合策略和经济端处理。

### 1.1 首版拟议作者接口

| 能力 | 作者用法与边界 |
| --- | --- |
| 1. 策略声明 | 每个 `Strategy` 子类实现一种决策回调。在方法装饰器方案中，冻结时校验显式 `scope` 与回调是否匹配（`instrument` 对应 `on_bar`，`portfolio` 对应 `on_rebalance`），并核对触发规则、方法签名与因子绑定。 |
| 2. 类型化参数 | 拟议的源码接口 `Parameter(default, minimum, maximum)` 声明带默认值的整数或精确十进制参数及闭区间。[周动量示例](#31-周动量冻结参数)在宿主冻结配置中声明无默认值的可选参数。冻结时校验名称、类型和范围，补齐已声明的默认值，省略未传入且无默认值的可选参数。回调从 `ctx.params[name]` 读取已冻结的值。 |
| 3. 因子依赖 | `factors` 声明本地别名，绑定页或 API 将每个别名映射到一个不可变因子版本。别名重复、缺少绑定或依赖不可读时拒绝冻结。 |
| 4. 单股入口 | `on_bar(self, ctx: InstrumentContext) -> InstrumentDecision` 每个适用标的调用一次，可读取已完成截面计算的因子。 |
| 5. 截面入口 | `on_rebalance(self, ctx: PortfolioContext) -> PortfolioDecision` 每个调仓事件对整个策略组合调用一次，可在标的之间分配同一笔预算。 |
| 6. 决策时点 | `ctx.as_of`、`ctx.visible_until` 使用 Unix 纳秒，`ctx.calendar_version` 和 `ctx.trigger` 标识日历与触发；宿主按第 4 节封闭输入。 |
| 7. 当前标的与候选 | 单股用 `ctx.instrument`。组合遍历 `ctx.universe.rows`，通过 `row.instrument` 读取规范标的 ID，因子通过 `row.factors` 读取。原持仓可能已离开本期候选集。 |
| 8. 缺值 | 单股 `ctx.factors[alias]` 或候选行 `row.factors[alias]` 返回精确数值或 `None`。从同一视图的 `missing_reasons` 查预热或缺观测；未声明的键访问失败。 |
| 9. 排名与筛选 | `ctx.universe.rank_by(...)` 显式指定方向、缺值政策与同分裁决，返回稳定的 ID 序列。可按行字段筛选或对排名切片 `[:k]`。 |
| 10. 策略持仓 | `ctx.position` 表示当前标的已确认的归属仓位；组合的 `ctx.portfolio.positions` 覆盖全部归属持仓，`long_instrument_ids` 给出多头名单。 |
| 11. 账户与权益 | `ctx.account.cash_available` 和 `total_equity` 属于绑定账户。权重换算使用 `ctx.portfolio.allocatable_equity`，共享账户下二者可能不同。 |
| 12. 未完结订单 | 单股读 `ctx.open_orders`，组合读 `ctx.portfolio.open_orders` 或 `has_unresolved_orders`。每项可读原命令、方向、状态、已确证成交和可空剩余量；部分成交、待撤及未知均保留。 |
| 13. 单股目标 | `ctx.hold(reason=...)` 维持；`ctx.target_quantity(q, reason=...)` 设置目标总数量，首版只做多，零表示目标清仓。 |
| 14. 组合目标 | `ctx.hold_portfolio(reason=...)` 维持；`ctx.target_weights(weights, unlisted="target_zero", reason=...)` 返回整份目标。权重和最多为 1，剩余部分留现金。 |
| 15. 原因、数值与错误 | 正常决策携带稳定的 `reason` 供预览及复核。`decimal("0.05")` 精确表示 5%；未声明键、非法参数或输出、回调异常均使整次决策失败。SDK 用 `KeyError` 报告未声明键，用 `StrategyContractError` 报告契约错误，宿主另行报告资源超限。 |

### 1.2 扩展与宿主职责

| 后续扩展 | 开放前需定义的行为 |
| --- | --- |
| 订单与成交回调 | 明确成交、拒单、撤单事件的来源、顺序和重复交付语义。 |
| 生命周期与私有状态 | 定义启动、快照、恢复及状态版本，恢复后从原输入位置继续。 |
| Tick、报价与历史窗口 | 声明所需数据、预热范围、可见截止和资源上限。 |
| 投资域变化通知 | 为成分生效与交付定义时序，保留对已调出持仓的管理。 |
| 订单级控制 | 为限价、撤单和替换定义命令身份、因果关联及未知结果处理。 |

宿主承担四项工作。① Web 和正式 API 保存草稿，校验入口、参数与依赖，将诊断定位到源码行。② 构建和冻结服务绑定源码、工具链、工件及语义修订，Rust 按指定版本加载。③ Web 预览展示本次输入截止、缺值、原持仓、目标和原因，预览不触发派单。④ Rust 核对归属、换算目标、逐单准入、记录派发和恢复证据。上述服务尚待建设。

接口取舍参考了 NautilusTrader 的 Python 策略与配置分离、Backtrader 的目标仓位与在途订单、Qlib 的 Top-K 轮换与权重换算、LEAN 的组合构建与执行分工，以及 ta4j 的规则组合与预热。OnlyAlpha 的冻结身份、事实归属和恢复语义沿用本工程正式契约。

## 2. 单标的示例：双均线目标持仓

作者从 `onlyalpha_strategy` 导入 `Strategy`，声明 `fast` 和 `slow` 两个因子别名，并在冻结时分别绑定 5 期、20 期收盘价均线的版本以及精确十进制参数 `target_quantity`。每根 Bar 收盘时，宿主调用 `on_bar(self, ctx)`。快线高于慢线时，策略读取该参数作为目标总持仓。快线低于慢线时目标为 0，任一均线缺值或两线相等时维持。投资域由运行配置指定，每次 `ctx.target_quantity(...)` 作用于本次 `ctx.instrument`。[Python 双均线策略](../../../examples/strategy/moving_average_strategy.py) · [Rust 双均线策略](../../../examples/strategy/moving_average_strategy.rs)

分钟回测的两条线可以独立选用 SMA、EMA，快线周期须更短。永续双均线（[Python](../../../examples/strategy/moving_average_usdm_strategy.py)、[Rust](../../../examples/strategy/moving_average_usdm_strategy.rs)）按 `quantity` 开多，按已确认持仓只减仓。在途、相等或缺值时不发单。

例如冻结参数 `target_quantity` 为 `100` 时，已有 60、另有已确认仍有效的买单 40，目标已被覆盖，本次新增量为 0。原派单结果未知时，经济与执行端按原命令对账，暂停依赖该未知数量的新增风险。目标仅在本次决策生效；`hold` 不新增命令，也不补发上一次被拒订单。`target_quantity(0)` 遇到相反方向的在途买单时，执行端须关联原单撤单，等待最终撤单和途中成交确证。例如原有 60、撤单期间又成交 10，重新核对后按 70 计算可卖量。结果未知时保持观察、撤单和对账，缺证的新增派发暂停。现有 `OrderIntent` 只表达新单；支撑这个目标语义还需要执行端的撤单协调与可恢复记录。

### 独立开平与撤单

使用[分批止盈](../../manual-backtest-strategy-validation.md#分批止盈)时，现货均线多头信号维持实际余仓。Python 示例用 `ctx.should_observe_exit()` 判断减仓挂单期间是否继续传递清仓信号。状态未知时只观察，宿主按原委托身份等待确认。Rust 的 `long_when` 和权重策略采用同一规则。宿主负责撤单、等待确认和重算卖量，按可见成交启用保护。示例不自行计算各档卖量。两种语言的条件策略共用 `partial_ladder` 和 `partial_staged` 的冻结参数，跳档后只按实际余仓继续决策。

[按初始风险倍数退出](../../manual-backtest-strategy-validation.md#按初始风险倍数退出)同样通过策略参数声明。两种语言的条件回调只提交开平决策，宿主使用真实成交成本和开仓信号的 ATR，统一解释 `*_r_milli`（1000 表示 1R）。回调无需缓存风险距离或根据未来成交推算余仓。

[锁盈与浮盈回撤](../../manual-backtest-strategy-validation.md#锁盈与浮盈回撤)同样由宿主按可见收盘和实际持仓推进。两种语言均可设置 `profit_lock_trigger_r_milli=2000`、`profit_lock_r_milli=500` 表达 2R 后锁定 0.5R，或用 `profit_lock_after_partial=1` 替代价格触发。`trailing_stop_r_milli` 计算固定 R 距离，`trailing_giveback_bps` 计算最高浮盈的回吐比例。回调继续负责在减仓在途时传递原策略清仓信号。

[时间退出](../../manual-backtest-strategy-validation.md#时间退出)由宿主在持仓可见的收盘推进。Python 和 Rust 回调都可在固定止损基础上设置 `progress_check_bars=10`、`progress_min_r_milli=500`，在第 10 根仍未达到 0.5R 时退出。停滞检查只在严格收盘新高时重新计数，余仓期限从实际减仓成交可见时算起。作者回调不另行计时。

[清仓后再入场](../../manual-backtest-strategy-validation.md#清仓后再入场)沿用同一回调入口。宿主根据实际清仓成交和上一轮初始风险核对等待条件。`rearm_after_time=1` 要求时间退出后开仓组先失效，`fresh_reentry_confirm=1` 从冷却和价格条件同时解除时重新累计开仓确认。Python 与 Rust 作者均从上下文读取条件结果，不自行推断成交。

[清仓后调整开仓规模](../../manual-backtest-strategy-validation.md#清仓后调整开仓规模)由宿主统一应用。Python 和 Rust 回调均返回原计划，例如 `stop_size_bps=5000` 表示止损清仓后下轮最多按原计划的 50% 开仓。启用[权益回撤限制](../../manual-backtest-strategy-validation.md#账户权益回撤降仓)时，宿主按可见收盘总权益维护跨日高点和恢复进度，按退出、连亏和回撤的最小比例调整新开多仓。启用[深度回撤暂停](../../manual-backtest-strategy-validation.md#深度回撤暂停与试探恢复)时，由宿主拦截增险、撤回已确认买单、跟踪实际试探成交和清仓净盈亏，试探比例也参与取小。回调不自行累计连亏、跟踪账户高点或再次缩量。双均线示例在启用调仓时维持实际持仓，已有买单则等待，避免按原固定数量补仓。

[账户回撤减仓与清仓](../../manual-backtest-strategy-validation.md#账户回撤减仓与清仓)同样由宿主处理。两种语言都可在首档配置上追加 `second_drawdown_reduce_bps` 和 `second_drawdown_reduce_close_bps`。后者指定相对首次触线实仓基准的累计卖出比例。宿主只按最深档目标卖出差额，两种语言的回调均无需自行统计回撤或重复下单。减仓单在途时继续通过 `should_observe_exit` 传递全平信号。

[日内开仓缩量](../../manual-backtest-strategy-validation.md#日内开仓缩量)由 Python 和 Rust 共用的宿主按收盘权益推进。`daily_loss_trigger_bps` 和 `daily_loss_size_bps` 指定日亏损首档，换用 `daily_drawdown` 前缀按当日最高权益判断。加 `second_` 前缀配置更深且开仓比例更低的二档。默认当日只收紧，换日解除。需要日内恢复时，对应档位用 `daily_loss_restore_bps`、`second_daily_loss_restore_bps` 指定恢复线，`daily_loss_restore_confirm_bars` 指定连续收盘数，默认 1。日内回撤按 `daily_drawdown` 前缀独立配置。权益不下降且跌幅回到线内（含等号）才确认，满额只退一档，退档后允许再次触发。回调仍返回原开仓计划，宿主与其他限制取最小比例，已持仓和在途单不跟随调整。

[日内减仓](../../manual-backtest-strategy-validation.md#日内减仓)由宿主按冻结参数执行。`daily_loss_reduce_bps` 与 `daily_loss_reduce_close_bps` 控制日亏损首档，换用 `daily_drawdown` 前缀按当日最高权益判断。两类参数均可加 `second_` 前缀配置累计卖量更大的二档。Python 和 Rust 回调均由宿主管理原单等待、目标余仓、量步和清仓优先级。

[日内清仓与恢复](../../manual-backtest-strategy-validation.md#日内清仓与恢复)由宿主使用账户总权益执行。`exit_on_daily_loss`、`exit_on_daily_drawdown` 复用对应开仓限制的基点，开启后按实际持仓清仓。作者无需在回调中自行计算日初权益、跨日撤单或补单。

条件策略的 Python 与 Rust 示例都只返回当前意图。使用 `ema_daily` 或 `macd_session` 时，作者无需在回调中累计盈亏或重建跨日状态。Runtime 在同一订单管理步骤按冻结的[开仓限制](../../strategy.md#分钟回测策略)决定是否保留买入意图或发起撤单。平仓意图不受这些限制影响。

分钟作者回调通过 `ctx.opening_quantity(key)` 获取开仓量。现货传 `target_quantity`，永续传 `quantity`。固定数量直接返回，动态规模按冻结步长、乘数、买入限价与当时可见权益换算。`ctx.opening_hold_reason(quantity)` 在数量为零或超过目标精度时分别返回 `size-below-step` 或 `size-out-of-range`，策略维持原仓位。可表达的正数返回 `None`。现货均线示例用 `ctx.dynamic_size(key)` 识别动态规模，已持仓时保持原量。永续平仓按 `ctx.position.quantity` 只减仓。示例展示拟议的 Python 调用方式，正式执行走已核验的 Rust 原生回调。

条件策略的 [现货 Python](../../../examples/strategy/conditional_spot_strategy.py)、[现货 Rust](../../../examples/strategy/conditional_spot_strategy.rs)、[永续 Python](../../../examples/strategy/conditional_usdm_strategy.py)、[永续 Rust](../../../examples/strategy/conditional_usdm_strategy.rs) 使用相同的冻结规则。Python 作者接口以 `condition_aliases` 声明引用的全部因子，包括 ATR 保护使用的 `atr`。开多前以 `ctx.opening_block()` 读取预热或距离无效的原因，有原因时维持，否则用 `ctx.opening_quantity()` 按冻结规模和当时可见的风险输入换算。`ctx.evaluate_conditions()` 返回可开多、可平多两个布尔量，包含上一闭合柱的可见值、嵌套子组匹配、连续确认、变化触发和归零后重新触发限制。每个时点读取同一份判定。实际原生回调通过 Rust 的 `conditions::action` 给出相同决策。两组规则和冷却、移动止损的时序见[分钟策略](../../strategy.md#分钟回测策略)。

[现货 Python](../../../examples/strategy/dual_spot_strategy.py)、[现货 Rust](../../../examples/strategy/dual_spot_strategy.rs)、[永续 Python](../../../examples/strategy/dual_usdm_strategy.py)和[永续 Rust](../../../examples/strategy/dual_usdm_strategy.rs)均按 `entry_signal` 和 `exit_signal` 分别决策。启用反向撤单后，Python 草案用 `ctx.cancel_entry()` 表达撤销唯一在途买单，Rust 用 `InstrumentDecision::cancel_entry()`。Runtime 核对状态、身份和撤单回报，挂单时限及收盘退出由[冻结参数](../../strategy.md#分钟回测策略)统一控制。Python 示例说明作者接口，当前分钟入口执行经核验的 Rust 回调。

### 单因子阈值

现货（[Python](../../../examples/strategy/threshold_spot_strategy.py)、[Rust](../../../examples/strategy/threshold_spot_strategy.rs)）和永续（[Python](../../../examples/strategy/threshold_usdm_strategy.py)、[Rust](../../../examples/strategy/threshold_usdm_strategy.rs)）声明单一 `signal`。默认或 `signal_direction=1` 时严格高于 `open_threshold` 开多、低于 `close_threshold` 平多。方向为 −1 时低于开仓阈值开多、高于平仓阈值平多。信号缺失、相等或存在在途订单时维持。与下列加权信号相同，Python 示例仅说明作者接口。

### 2.1 单标的加权信号

示例包括现货（[Python](../../../examples/strategy/weighted_spot_strategy.py)、[Rust](../../../examples/strategy/weighted_spot_strategy.rs)）和永续（[Python](../../../examples/strategy/weighted_usdm_strategy.py)、[Rust](../../../examples/strategy/weighted_usdm_strategy.rs)）。当前仅 Rust 原生入口用于执行。Python 示例展示拟议的作者声明和上下文，不提供 Python 执行环境。

声明 `factors=weighted_aliases` 表示从冻结的 `weight_q18_<别名>` 整数参数取得 2 至 8 个别名。宿主核对每项与原组合修订的因子版本、参数、图和权重一致。参数值除以 10¹⁸ 即为有符号权重，各项绝对值合计为 1。`ctx.weighted_signal()` 按别名对齐当前信号，完整求和后按半偶舍入到 18 位小数，与研究的组合值同口径。预热或缺值时整组缺值。例如，原信号为 3、4，权重为 0.6、−0.4，组合值为 0.2。

默认正值且空仓时现货设为 `target_quantity`，永续用 `quantity` 买入开多。负值且已有多仓时现货目标为零，永续按实际多仓卖出平多并限制只减仓。其他情形及存在未完结订单时维持。原生永续回调通过 `ctx.limit_price("BUY")` 和 `ctx.limit_price("SELL")` 对应的 Rust 接口取得固定限价或相对限价。相对限价取当前已闭合成交柱的收盘价，按 `buy_offset_bps`、`sell_offset_bps` 和冻结价格网格计算。现货返回目标数量，由 Runtime 按相同规则定价。持仓归属异常或计算错误时拒绝决策。 设定 `open_threshold`、`close_threshold` 和 `signal_direction` 时，方向 1 采用严格高开低平，方向 −1 采用严格低开高平，等于阈值时维持。

## 3. 多标的示例：每周选动量前十，等权持有

运行时绑定投资域及其成分规则。每周最后一个交易日收盘后，宿主把当期有资格的候选标的和已绑定的 `momentum` 因子值放进 `ctx.universe`，对整个组合调用一次 `on_rebalance`。策略按动量降序排名，排除缺值，同分时按规范标的 ID 升序。每个目标标的对应 10% 的策略可分配权益。[Python 动量前十策略](../../../examples/strategy/weekly_momentum_top10.py) · [Rust 动量前十策略](../../../examples/strategy/weekly_momentum_top10.rs)

### 3.1 周动量冻结参数

宿主在本示例的冻结配置中声明以下参数。

| 参数 | 类型 | 范围 | 必填 | 默认值 |
| --- | --- | --- | --- | --- |
| `max_replacements` | 整数 | `[0, 10]` | 否 | 无 |

传入 `2` 时，宿主在 `StrategyDefinition` 的 `params` 表中冻结 `max_replacements` 对应的 `StrategyParameter::Integer(2)`。按拟议的 Python 作者接口，回调从同一份冻结参数中读取整数 `2`。省略时，Rust 和 Python 的回调参数表均省去该键。

冻结参数 `max_replacements` 缺省时直接选当期动量前十。传入 0 到 10 的整数时，Top-K Dropout 先按排名补足空位，再逐一用严格更高分的候选替换最弱的原持仓。同分保留原持仓。参数为 0 时只补空位。参数约束主动换出的标的数量，等权调整继续持有的标的也可能发生交易。

例如原持仓为 A 至 J，当期排名依次为 X、Y、Z、A 至 J。冻结 `max_replacements=2` 时，目标为 A 至 H 加 X、Y，每只占 10%。I、J 在目标表中省略，按 `unlisted="target_zero"` 将目标设为零。实际交易由 Runtime 根据估值、市场规则和风控处理，并以确证成交更新持仓。

有未完结订单或有效候选不足十只时，策略整批维持。启用 Dropout 后，任一正数量持仓缺席候选或缺分时也整批维持，即使其余有评分的候选足够。投影包含已核实属于投资域且交易资格得到确认的标的，当前回调无法从缺席判断持仓是否已经退域。缺失持仓的自动退出需要另行提供成员证据。参数类型或取值非法时，回调拒绝本次决策。

Rust 作者文件委托给 Strategy 库的[周动量实现](../../../crates/strategy/src/weekly_momentum_top10.rs)。该实现将选取规则和等权分配交给 `onlyalpha-portfolio`，按现有组合回调契约返回目标。[归档回放测试宿主](../../../plugs/onlyalpha-data-source-binance/tests/archive_replay.rs)编译实际作者文件，按宿主可执行工件摘要通过 `NativePortfolioRegistry` 登记静态条目，核对冻结定义和重复装载的执行指纹。实际回调由宿主通过 `PortfolioCallback` 驱动。Python 作者示例通过拟议的候选、持仓和冻结参数接口表达相同决策。

## 4. 输入、时间与返回值

- **时点与截面。** 冻结交易日历、时区、周期和可见性截止规则。`weekly_close` 指该日历每周最后一个交易日的收盘决策。首版沿用固定行情标的全集和因子状态宽度，准入时覆盖候选及全部需管理的原持仓；运行中可变的候选资格来自截至当时可见的冻结成分规则与生效记录。排名集合按该期资格筛选，行情全集继续推进和估值，包括被调出的持仓。新成分必须已在全集内预热，重新入选沿用同一因子历史；全集外新增标的需重新绑定运行。截面算子的排名／标准化也须按相应声明的有效成员掩码处理，此能力需要实现并验证。无有效估值时阻止依赖该估值的整批权重换算，保留风险处置路径。
- **周触发。** 用交易日历版本、逻辑交易周和决策范围定位唯一的计划收盘事件。宿主记录事件时间截止和交付水位，即使末根 Bar 缺失也按冻结缺值政策处理；全周无交易日不触发，截止证据不足则记录阻塞。之后收到的补数不产生第二次周调仓。宿主在同一截止点生成因子表、交易状态和估值。横截面因子也完成后才调用单股策略。多市场若没有已定义的联合日历和对齐规则，不接受该运行配置。
- **缺数与迟到。** 投资域内的标的即使缺观测也保留行，可空因子以 `None` 呈现。因子缺值、无持仓和未知账户状态分别表示。缺少必需的账户或组合归属证据时阻止本次风险增加。迟到或修订数据不得静默改写已封闭决策。回测用相同可见性规则；缺乏到达顺序或截止证据时，须标明可提供的重放证据范围。
- **类型。** 价格、数量、权重和参与决策的非整数参数采用确定性的精确十进制；示例的 `decimal("0.10")` 表示精确的 10%。声明外的因子、参数或上下文字段返回契约错误。SDK 冻结精度、除法与舍入政策，禁止依赖本机浮点或可变的进程级数值上下文。跨 WIT 按规范十进制字符串无损转换；溢出、除零和超出领域精度的输出拒绝整次决策。标的 ID 跨 Python 与 Rust 按同一规范顺序比较。
- **维持、清仓和失败。** `hold_portfolio()` 与单股 `hold` 相同，保留现有在途订单，本次不发新命令，也不补发已拒订单。`target_weights` 的 `unlisted` 必须显式指定；本例的 `target_zero` 只覆盖本策略组合，包含此前持有或尚有相关在途命令的标的。宿主先校验原始目标行的数量、标的资格、唯一性及权重，再去掉合法的零权重行。对合格标的，显式填零与省略等价。空表加 `target_zero` 表示全部目标为零。函数异常、超预算和非法返回是失败，不能解释成维持、空表或清仓。
- **目标换算。** 首版建议只接受多头、无杠杆目标，权重和小于等于 1，余量为现金。组合／账户和执行模块分别提供有归属的权益、估值与在途事实。策略适配层核对整批目标的结构、归属和权重上限，按冻结的估值、取整和订单政策生成规范化 `OrderIntent`。具体市场数量规则由对应插件给出。[经济端口](../../../crates/runtime/src/trading/execution.rs) 拥有资金预留与逐单准入；不同策略共享账户时按已生效的预留计算可用资金。依赖卖出所得的买单只使用已确证可用的资金，卖单拒绝、部分成交或结果未知时，记录相应买单的未准入或受限数量。

## 5. 身份、确定性与 Rust 执行

同一个正式 Strategy Revision 在三种模式下使用同一决策语义。建议修订的语义绑定包括精确 WASM 摘要、WIT 版本、因子别名到不可变版本的映射、参数、范围、投资域定义、Bar 构造语义、日历与触发／可见性规则、数值与目标解释版本。`fast` 改绑或周触发规则变化均产生新修订。构建清单将 Python 源码摘要、SDK、依赖和工具链关联到已核验工件；作者与编辑时间属于溯源。运行绑定另记具体行情快照、账户、经济政策和输入序列。换账户或快照可以复用同一修订；正式指纹编码由策略身份所属模块经 ADR 定稿。人工编写和 Agent 生成走同一校验路径，LIVE 启用和重大风险授权由人经正式入口操作。[不可变修订](../../adr/0097-strategy-revision-freeze-and-promotion-authority.md) · [宪法关于确定性、恢复和 LIVE 的规定](../../../PROJECT_CONSTITUTION.md)

1. 构建服务在隔离环境把冻结源码构建为策略 WIT 组件。策略可见能力采用显式白名单，不授予系统时钟、随机、文件、网络或环境变量。首版只接受经验证能确定执行的 SDK 和依赖；哈希种子、集合迭代、浮点以及数值转换不得改变可观察结果。编译工件能否满足大小、内存和逐事件时延预算尚待验证。
2. Rust 按修订加载工件，先推进事件因子，再按 `scope` 传入一行或完整截面。首版回调无私有跨事件状态，因子窗口由 Rust 持有。组合矩阵在 WIT 边界须限制标的数、格数、字节数和输出数。检查完整性后再调用，超预算拒绝整次决策，截断前若干行会改变排名。
3. 决策按原运行身份、修订、触发事件和作用域关联，单股另含标的身份。输入证据记录实际可见的行情、因子、账户与在途状态前缀。Rust 对目标按规范顺序归一化，整批校验后才交给执行层。同一运行、修订、逻辑触发和作用域实例只有一份决策。单股实例按标的区分，组合实例按策略组合归属区分。同键同正文复用原决策，同键异文阻断。独立运行保留各自的身份，跨模式比较规范化输入与输出。
4. SIM／LIVE 在首笔派发前持久绑定原输入截止点、规范目标、已生成意图的有序身份和准入状态。后续准入或撤单产生的命令沿用原决策因果链，在派发前先持久绑定。崩溃后分别处理已确认、确证未派发、未知及证据不可读的状态；缺证不能断言未派发。观察、对账、风险降低继续走原执行端口。有限回测丢失过程状态时使用新 attempt 从原冻结输入重算。

## 6. 工程落点与待评审决定

| 已有能力 | 拟议改动及仍缺少的证据 |
| --- | --- |
| [`TradingEngine`](../../../crates/runtime/src/trading.rs) 持有截面因子矩阵，组合回调使用同一输入截止点的当期候选、权益、仓位和在途订单。 | 共享账户的策略权益分配仍需定义和验证。多标的经济端口负责组合账簿和估值证据。 |
| [WIT v2 回调](../../../contracts/wasm/v2/onlyalpha-strategy.wit) 接收单标的或组合截面，[WASM 宿主](../../../crates/wasm-host/src/callback_plugin.rs) 在装载时核对定义、宿主执行契约版本、完整资源预算及组件，每次使用独立 Store。 | 由 Run 所有者留存并核验正式执行绑定，验证 Python 构建产物与实际预算。 |
| [`onlyalpha-strategy::freeze`](../../../crates/strategy/src/freeze.rs) 从精确作者修订、构建和因子证据准备冻结材料，并通过 WASM 宿主复核原定义、来源和预算。 | 正式发布需要由 Freeze 命令的归属方取得原始证据并提交正式修订，保留原命令及精确关联。 |
| [单标的回调回测](../../../crates/runtime/src/trading/backtest/callback.rs) 装配冻结回调、因子和原始 Bar，按下一开盘模拟成交并复核结果。[组合回调](../../../crates/runtime/src/trading/portfolio.rs) 通过现有库端口装配周动量策略，以当期组合目标生成订单意图并沿同一经济链路准入和入账。 | 正式作业仍需从 Freeze 和 Run 核验正式修订、回调定义及实际工件的关联。受控组合回放提供库级证据，部署宿主以及真实 SIM／LIVE 的派发与恢复须另行验证。 |

Python 与 Rust 采用同一回调作者接口。有限回测的 Rust 装配支持只做多的单标的目标数量及组合目标权重。组合场景由宿主提供多标的经济与场所端口。Python 构建服务和正式作业发布需继续补齐实现及证据。

评审时可用以下场景核对语义：同根行情重复投递、买单未成交时连续触发、双均线预热缺值、周末遇休市、排名第 10/11 名同分、原持仓调出投资域、候选不足时整批维持、空表显式清仓，以及部分派单后重启。各模式对相同事实前缀应产生相同的规范化决策；场所成交不同应作为新的外部输入保留。
