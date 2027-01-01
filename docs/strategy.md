# 策略作者与执行契约

策略以 Python 或 Rust 源码编写，通过 `on_bar` 或 `on_rebalance` 读取声明绑定的因子和只读上下文。现金单标的回调返回维持或目标总数量，组合回调返回维持或目标权重。支持合约动作的原生单标的入口还可通过 [`InstrumentDecision::contract_order`](../crates/strategy/src/callback.rs) 返回具有显式开平约束的限价委托意图。Runtime 按冻结定义核验和处理决策，风控、订单、成交及经济状态由各自模块管理。该库能力不代表 Web、Worker 或实盘已开放对应操作。[作者示例](../examples/strategy/) · [接口设计](superpowers/specs/2026-11-28-python-strategy-interface-design.md)

## 作者回调与冻结

[`InstrumentStrategy`、`PortfolioStrategy` 和 `CallbackStrategy`](../crates/strategy/src/callback.rs) 定义回调端口。缺少因子、未知订单和非法输出按各自状态处理。正式策略修订由产品宿主通过获准的 Freeze 流程发布，构造器和摘要校验只提供内容验证。

[`StrategyDefinition`](../crates/strategy/src/definition.rs) 绑定工件摘要、因子版本、参数、投资域、行情语义、日历及可见规则。[`FreezeMaterial`](../crates/strategy/src/freeze.rs) 核对作者、源码、构建、因子证据和实际工件，返回冻结材料。正式身份、权限、发布与运行准入由原归属负责。

### 保存和查回私有策略

部署方通过 `OnlyAlpha research operator` 的专用管道操作本人策略。首次调用 `save_private_strategy_draft` 时，`expected_revision_fingerprint` 和 `expected_draft_fingerprint` 均传 null。后续改稿必须同时指定当前发布和当前草稿的指纹。尚未首次发布时，前者仍为 null。发布时按[原保存命令与草稿指纹](manual-backtest-strategy-validation.md#策略与因子)选定内容。改动因子修订、参数或交易规则均需另存并发布新版本，历史任务继续引用原修订。

保存回执丢失时，将 `op` 设为 `observe_private_strategy_draft`，`body` 只传 `strategy_id` 和原保存的 `command_id`。返回原稿 `draft`、原稿指纹 `draft_fingerprint`、当前发布指纹 `current_revision_fingerprint` 和当前稿指纹 `current_draft_fingerprint`。先核实原稿内容，再按下表处理。查无回执时继续查原命令，不能推定保存失败。

| 原稿状态 | `is_current_draft` | `is_unpublished_current_draft` | 后续操作 |
| --- | --- | --- | --- |
| 当前未发布 | true | true | 可按原稿发起发布，发布时重新核对前任 |
| 已发布，尚未改稿 | true | false | 用原发布请求查回修订 |
| 已被后续保存取代 | false | false | 核对新稿，旧回执不能用于发布 |

发布结果未知时使用 `observe_private_strategy_revision` 和原发布请求查证。使用 HTTP 或 MCP 时，通过独立的 `strategy_author` 凭据[编写、改稿和发布分钟策略](architecture/product-transport-contracts.md#分钟策略编写与发布)，按原命令查回草稿摘要或发布回执。普通读取凭据可核对[已发布的策略详情和研究对照](architecture/product-transport-contracts.md#策略详情与研究对照)。

## 承载与运行

WASM 回调采用 [WIT v2](../contracts/wasm/v2/onlyalpha-strategy.wit)，由确定性宿主核验工件及资源预算。受信任的 Rust 原生入口通过 [`NativeInstrumentRegistry` 或 `NativePortfolioRegistry`](../crates/strategy/src/callback.rs) 绑定实际可执行工件与静态入口表。Python 构建与产品服务接线的当前边界见接口设计文档。

因子使用 [`FactorExpr`](../crates/calculation/src/factor_expr/mod.rs) 和已认证算子计算。Research 执行纯因子与统计计划。Backtest／SIM／LIVE 共用 Runtime 事件循环和经济状态机，相同输入与冻结定义保持相同决策语义。

## 有限回测与复核

[`backtest_callback`](../crates/runtime/src/trading/backtest/callback.rs) 接收冻结行情、回调、因子、运行绑定和经济政策。当前支持单标的回调有限回测，收盘决策在下一开盘进入准入和模拟成交。`finish` 重新执行因子与回调，并核对原始券商事实、资金、持仓、权益曲线和分析基准，完整通过后返回结果。

`verify_callback_backtest` 允许调用方将留存事实与经济结果交给同一回调重放路径核验。取消、失败、未知及证据不足时保留实际状态，正式发布由外层持久化事务负责。SIM／LIVE 的冻结回调接线仍需完成相应验证。

### 分钟回测策略

正式 Worker 按[双市场分钟回测契约](job-execution-contract.md#双市场分钟回测的冻结与交接)分别执行现货和 USD-M 线性永续回测。[两份 Rust 回调](../examples/strategy/minute_round_trip.rs)由宿主和整日验收共用，按成交标的分别绑定。两份策略参数均含整分钟的纳秒时点 `open_at_ns`、`close_at_ns`。两者还须给出一组买卖限价参数。现货另有 `target_quantity`，永续另有 `quantity`。这些参数属于策略，因子仍使用空参数。入口登记不授予执行能力。两市场沿用同一 Runtime 事件循环。每根柱闭合后，回调只能读取当时可见的因子、账户、仓位和在途订单。

上面的数量字段每次只填一种开仓规模。固定数量用 `{"decimal":"0.003"}`，固定名义金额用 `{"notional":"200"}`，按权益 20% 开仓用 `{"equity_bps":"2000"}`。基点取 1 至 10000 的规范整数字符串。金额为正的 USDT 数值。金额或权益模式按指定金额或当时可见的账户总权益计算预算，除以最终买入限价和合约乘数，再按数量步长向下取整。永续不额外乘杠杆。预算不足一步时维持并记录 `size-below-step`。换算后的数量超过目标精度（最多 28 位数字、12 位小数）时维持并记录 `size-out-of-range`，不截断或缩小订单。其余交易规则、资金和保证金检查照常执行。动态仓位不随价格或权益变化调仓。现货均线同向买单未成交时保持原委托，不重新换算目标。平仓按实际仓位执行。

单笔风险模式用 `{"risk_bps":"10"}` 表示计划承担当时总权益的千分之一，必须设置初始止损。数量取以下两项中较小者，均按冻结数量步长向下取整。

- 风险预算除以初始止损距离和合约乘数。固定基点按实际买入限价计算距离，ATR 倍数使用下单时刚闭合的柱。
- 名义上限除以买入限价和合约乘数。`max_position_bps` 仅用于风险模式，取 1 至 10000，缺省为权益的 100%。该模式的买入持有基准按首开价和名义上限计算，首开时不使用未来信号。

计划风险不含费用和资金费。保护线在收盘时判断，跳空、未成交、实际成交价格和费用都可能使亏损超过计划。保本价以持仓成本为基准，不能保证净盈亏非负。

分钟策略可以使用成对的固定十进制限价 `buy_limit`、`sell_limit`，或成对的整数基点 `buy_offset_bps`、`sell_offset_bps`。每个偏移须大于 −10000。信号触发时，以刚闭合的成交柱收盘价乘以（10000 + 对应偏移）再除以 10000。按该市场冻结的价格网格，买入向下取整，卖出向上取整。两市均检查价格、数量和名义金额等规则。委托价格一经确定就保持不变，最早从下一根柱开始撮合。

[双均线作者示例](../examples/strategy/moving_average_strategy.rs)也可绑定到现货分钟模型。按[冻结步骤](manual-backtest-strategy-validation.md#现货分钟双均线)选定快慢均线、目标数量和限价。任一信号预热未完成或两线持平时维持。快线较高时目标为指定总量，较低时目标为零。持续同向信号只补缺口。默认遇到反向在途委托时记录阻塞。最后一根收盘时仍可决策，模拟规则的右开终点按微秒精度包含该收盘时刻，行情窗口不延长。该分钟双均线模型在窗口终点后 1 纳秒的最终排空阶段明确到期剩余 GTC 限价单，返回 `EXPIRED` 并释放预留。保留实际持仓，最后一根发出的委托没有后续行情可供成交。

两市场均支持快、慢线各自选择 SMA 或 EMA，周期至少为 2，快线周期小于慢线周期。[永续双均线](../examples/strategy/moving_average_usdm_strategy.rs)在空仓且快线较高时按 `quantity` 开多，快线较低时按实际持仓只减仓。缺值、相等或在途时维持。

[现货独立开平](../examples/strategy/dual_spot_strategy.rs)和[永续独立开平](../examples/strategy/dual_usdm_strategy.rs)各绑定两项信号。空仓时等两项均就绪，再按 `entry_direction` 比较 `entry_signal` 与 `open_threshold`。持有多仓后只按 `exit_direction` 比较 `exit_signal` 与 `close_threshold`。方向 1 表示严格大于，−1 表示严格小于。阈值各用本信号的单位。MACD 金叉开仓、死叉平仓时，两项方向都设 1，两项阈值都设 0.5。

[现货条件策略](../examples/strategy/conditional_spot_strategy.rs)和[永续条件策略](../examples/strategy/conditional_usdm_strategy.rs)通过 `conditions` 分别声明开仓组 `entry`、平仓组 `exit`。两组各含非空的 `items`，`mode` 取 `ALL`（全部成立）或 `ANY`（至少一项成立）。每项可以是比较或一层非空的 `ALL`、`ANY` 子组。子组只包含比较。每个比较用 `left`、`op`、`right` 表达，至少一侧引用因子。

开平仓外层组可以各自指定 `confirm_bars`（连续满足的柱数，正整数，默认 1）和 `on_change`（默认 false）。启用后者只接受由明确不成立变为成立的首个确认信号。缺值不能代替不成立。计数在未就绪、不匹配或进入该组对应的新持仓阶段时重置。交叉需要连续确认时，首根发生交叉，其余确认柱必须保持在交叉后的严格方向。同一 `ANY` 组里，普通比较可以交替保持组成立。交叉失效后，其他交叉或普通比较只计入自身已经连续满足的柱数。`ALL` 要求各项能从同一根开始确认，多个必需的交叉须在同一根发生。确认结束后不把持续高于或低于当成新交叉。

开仓组另有 `rearm_after_close`（默认 false）。启用后以回调观察到仓位归零为起点，必须先见到开仓组明确不成立，才允许再次开仓。冷却和重新触发两个限制同时适用。

- `factor` 取当前已闭合柱的因子，`previous` 只取紧邻的前一根，`decimal` 用规范十进制字符串。比较符 `GT`、`GE`、`LT`、`LE` 分别表示大于、大于等于、小于、小于等于。左右两侧使用相同单位。
- `CROSS_ABOVE` 要求前一根左值小于等于右值，当前左值严格大于右值。`CROSS_BELOW` 反之。交叉只接受 `factor` 和 `decimal`，缺柱后不跨缺口判断。
- 预热按别名分别计算。使用前值的因子在自身预热期上增加一根，策略取各项最大值。
- 任一必要输入缺失时整组未就绪，即使是 `ANY` 也不提前触发。空仓时两组都就绪且开仓组成立即开多，持仓时只看退出组。在途委托仍受撤单规则约束。见[条件策略示例](manual-backtest-strategy-validation.md#条件策略)。

分钟限价策略可分别启用下列整数参数，省略时不启用。它们随策略一起冻结，修改后须重新发布。

- `max_pending_bars` 为正整数。下单当根不计，下一根是第一次撮合机会。第 N 根撮合完成后仍有余单才申请撤单。缺省按 GTC 保留至期末。
- `cancel_on_reverse` 取 0 或 1。设为 1 时，平仓信号可以撤回尚未成交的买单。同一根优先处理到期撤单。撤单期间不补发，确认后按实际仓位重新决策。订单状态未知时等待核对。
- `stop_loss_bps` 取 1 至 9999，`take_profit_bps` 为正整数。按已成交仓位平均成本和已闭合成交柱的收盘价比较，达到阈值即触发。费用和资金费单独入账。持仓成交可见当根计为 0，之后每根加 1，达到正整数 `max_holding_bars` 时退出。没有挂单时依次检查初始止损、保本、移动止损、止盈、最长持仓和原平仓信号。退出仍发限价单，最早下一根撮合，不从高低价推断柱内触发顺序。
- `trailing_stop_bps` 取 1 至 9999。从开仓成交可见当根起记录最高收盘价。当前收盘价乘以 10000 小于等于最高收盘价乘以（10000 − 设定基点）时触发移动止损。确认平仓后清空最高值。
- 条件策略可用 `stop_atr_milli` 替代 `stop_loss_bps`，用 `trailing_atr_milli` 替代 `trailing_stop_bps`。二者均为正整数，1500 表示 1.5 倍。必须显式绑定发布的 `atr`，与条件共用八个别名的上限。下单信号的 ATR 缺失或非正时维持并记录 `atr-not-ready`，初始止损距离不小于买入限价时记录 `invalid-stop-distance`。挂单和持仓沿用该信号值。成交可见后从实际成本减去固定距离得到初始线，从持仓内最高收盘价减去移动距离得到移动线。
- `breakeven_trigger_bps` 为正整数。最高收盘相对成本涨幅达到设定基点后启用保本线。可选的 `breakeven_offset_bps` 缺省为零，必须非负且小于触发基点，按成本上浮计算。仅在配置移动止损时可用正整数 `trailing_trigger_bps` 延迟启动，未选减仓后启动时缺省自持仓可见起生效。激活后保护线不会随收盘价回落而下移。
- `cooldown_bars` 为正整数。持仓由多转空仓后，首次观察到空仓的收盘回调计为第 1 根，连续 N 根不允许开仓，第 N+1 根按当时信号重新判断。仅提交卖单、买单到期或撤回不会启动冷却。

**分批止盈**适用于现货和 USD-M 单标的净多仓。每轮最多两次部分止盈，随后清仓。每张限价单仍按原规则整单撮合。

- 成对设置正整数 `partial_take_profit_bps` 和 1 至 9999 的 `partial_close_bps`。收盘相对实际成本的涨幅达到首档时，按本轮初始数量乘卖出比例，向下取整到市场数量步长。现货目标为剩余数量，永续只减仓。例如持有 0.003、步长 0.001、比例 5000 基点，卖出 0.001，保留 0.002。两部分都须达到最小数量和按本次卖出限价计算的最低名义额，否则维持并记录 `partial-below-minimum`。余仓退出时重新校验。
- 可加一对正整数 `second_partial_take_profit_bps` 和 `second_partial_close_bps`。第二档涨幅须高于首档，两次卖出比例都以实际初仓为基准，总和小于 10000 基点。先按步长向下取整累计应卖数量，再扣除已卖数量。例如初仓 11 手，分两次各卖 30%，首档卖 3 手，第二档补卖 3 手，余 5 手。单根收盘跨两档时直接发一笔 6 手的委托。若首档在途，等待原单结果后再按当时收盘和实仓判断。应补卖量为零、卖量或余仓不足时不推进档位。
- 可选的 `take_profit_bps` 必须高于全部部分止盈档位。同一根也触发全平条件时，按原退出优先级直接全平。任一减仓挂单遇到全平信号，先请求撤单，等确认后按实际仓位重算。等待期间继续观察，第一次触发清仓的原因用于本轮退出归因，后续信号不覆盖它。仅同一标的的现货零目标或覆盖实际多仓的合约平多意图视为策略清仓信号，部分减仓意图不扩大为全平。超时撤单优先。委托状态未知时按同一委托身份记录清仓信号，不推算未成交量。核对为减仓单后再撤单，确认撤回后按实际余仓退出。
- `breakeven_after_partial`、`trailing_after_partial` 分别选取启动档位，0 表示关闭这种启动方式（默认），1 和 2 表示第一档和第二档。指定档位必须存在，与各自的涨幅启动参数互斥。保本偏移必须小于所选档的涨幅，移动保护须配置移动距离。达到相应档位的成交可见后才启用保护，跳档成交同时启用两档保护。初始止损、入场 ATR、最高收盘和持仓计时延续，保护线不保证成交价格。
- 本轮开仓买单在途及持仓期间禁止加仓，要求追加买入时维持并记录 `partial-no-increase`。原生回调中同一开仓单分次成交时，等原单结束后确定初仓。只有本轮止盈委托与实际余仓相符才能锁定档位。作者主动减仓计入已卖量，不提前启动分档保护。观察到委托换号、多单、累计成交量与实仓变化不符或可见余量与目标不符时，不沿用原止盈目标。减仓不重计开仓，也不启动冷却。归零才结算整轮和连亏。见[分批止盈模板](manual-backtest-strategy-validation.md#分批止盈)。

**连续交易的开仓限制**适用于同一单标的分钟回测。参数均按整数冻结，缺省关闭。每个已闭合分钟先纳入当前可见的成交、仓位和账户总权益，再判断能否新增风险。多条规则同时生效时，依下表顺序报告第一个拦截原因，详情保留全部原因。

| 参数 | 生效与解除 | 原因 |
| --- | --- | --- |
| `max_daily_entries` | 正整数。空仓首次变为多仓计一次。达到上限暂停至次日。持仓跨日不重复计数 | `daily-entry-limit` |
| `max_daily_loss_bps` | 相对日初权益的跌幅达到指定基点，暂停至次日 | `daily-loss-limit` |
| `max_daily_drawdown_bps` | 相对当日最高收盘权益的跌幅达到指定基点，暂停至次日 | `daily-drawdown-limit` |
| `max_consecutive_losses`、`loss_cooldown_bars` | 成对正整数。连亏达到上限后，每次新亏损均从观察到清仓的当根起暂停 N 根，第 N+1 根解除。持平或盈利中断连亏 | `loss-cooldown` |
| `entry_start_minute`、`entry_end_minute` | 成对设置一个 UTC 开仓时段。起点 0 至 1439，终点 0 至 1440，左闭右开，起止不得相同。起点较大时跨午夜 | `outside-entry-window` |

按收盘回调的 UTC 日期计数，00:00 收盘权益同时作为新日基准和初始高点，首日从空仓初始权益开始。两个权益阈值均取 1 至 10000，按原始金额比较，触线后当天反弹也不解除。只在清仓后比较本轮开仓前后两次空仓总权益，包含已入账手续费和资金费，不使用可用余额。日界不重置连亏、连亏暂停或普通冷却。

时段限制约束发出开仓意图的收盘时刻。已确认在途买单先按超时规则处理，限制生效时请求撤回剩余买量（`risk-entry-cancel`），然后才考虑反向信号撤单。成交可能先于撤单确认，仍按实际成交入账。未知或撤单中继续等待。已有卖单和止损、平仓、减仓沿原路径处理。原有冷却、重新触发、资金及市场规则仍须满足。恢复后只评估当时信号，不补发历史信号。

[单因子现货](../examples/strategy/threshold_spot_strategy.rs)和[单因子永续](../examples/strategy/threshold_usdm_strategy.rs)绑定一个已认证的 `signal`。默认高于 `open_threshold` 时空仓开多，低于 `close_threshold` 时平多。两个阈值使用因子本身的单位，可为负数。默认方向或显式指定 `signal_direction=1` 时开仓阈值不得小于平仓阈值。指定 `signal_direction=-1` 时开仓阈值不得大于平仓阈值，严格低于开仓阈值开多，严格高于平仓阈值平多。等于边界、预热缺值、区间内或有未完成委托时维持。阈值变化须重新发布。

[现货](../examples/strategy/weighted_spot_strategy.rs)与[永续](../examples/strategy/weighted_usdm_strategy.rs)权重组合入口读取[冻结修订](manual-backtest-strategy-validation.md#分钟权重组合)的原始信号，按研究相同的定点口径求和。默认空仓且组合为正时开多，持有多仓且组合为负时按实际持仓清仓。零值、缺值、已有在途委托或已满足方向时维持。永续只用单向多仓，卖出须为 `ReduceOnly`。两市场期末都只让剩余挂单到期，保留实际仓位。

组合策略也可一并指定开平阈值和方向。`signal_direction=1` 时开仓阈值不小于平仓阈值，严格高于开仓阈值开多，严格低于平仓阈值平多。`signal_direction=-1` 时开仓阈值不大于平仓阈值，严格低于开仓阈值开多，严格高于平仓阈值平多。等于边界时维持。两种方向只管理多仓，组合权重仍取原版本。

- 现货作者仍返回维持或目标总数量。Runtime 核对持仓与在途委托，只对尚未覆盖的差额生成意图。买、卖限价分别冻结在执行政策中，按方向生成限价单后再进入准入和风控。维持不补单，未知订单先对账，反向在途单须等撤单与途中成交确认后重新核量。
- 永续沿用受信 Rust 原生回调的显式合约限价意图，按冻结方向和价格核对开平、仓位方向与数量。单向净仓平仓必须带 `ReduceOnly`，不得从现货目标数量推断开平。

模拟券商只使用下单后、开盘时已具备撮合资格的柱。限价触达后按委托限价成交，回报在该柱闭合时生成。上一柱闭合与下一柱开盘时刻相同时，依因果顺序核对 `eligible_at <= bar_start`。
