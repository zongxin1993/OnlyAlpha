# Manual Backtest strategy validation

This contract implements [ADR 0148](adr/0148-manual-strategy-admission-for-experimental-backtest.md) under the unchanged Project Constitution. Manual Backtest is an additional verified origin at the existing Strategy Freeze authority, not a bypass around immutable Strategy identity, Qualification, Promotion or execution admission.

## Rust Backend 一期范围

当前已接入认证的本地 operator、常驻宿主、有限作业 Worker、[HTTP 和获准的 MCP 工具](architecture/product-transport-contracts.md)。`OnlyAlpha backtest` 通过 HTTP 确认启动和查询。原有回测 profile 为 `BTC_SPOT_NEXT_OPEN_BACKTEST_V1`，使用已封存的 BTCUSDT 一分钟现货，单次至多 1,440 根。手工策略为双均线，快慢周期分别取构建证书覆盖的 2 至 4，快线周期严格小于慢线。回调只读取可见事件，交易按下一开盘处理。准备不产生订单和收益。

### 双市场分钟模型

V4 原准备在 V3 已封存输入上增加必填的 `market`，并将 `profile` 限定为对应的分钟模型。提交和确认均交付这对字段。原受理、手工资格、Run 规格、受理解析和四成员发布继续承载各自原有职责。现货分钟窗口按 UTC 整分钟对齐，允许跨日。永续按完整 UTC 日选择并逐日核对各角色。窗口可引用[有序的已封存修订](market_data_source.md#分段增量导入和跨修订读取)。定时策略的两个信号必须在窗口内部严格递增，末次信号后至少保留一根撮合柱。旧版请求缺省 profile 只指向现货下一开盘。

部署方使用 `runtime-generation issue-backtest-release <Generation> <profile>` 分别签发。对于永续，先导入并授权合约成交柱。配置操作者在 `market-source seal-references` 提交同一 `source` 及按 `MARK`、`INDEX`、`FUNDING` 分组的 `files`。文件名在对应安装的输入目录内解析。每个角色使用独立来源 ID、获批原件清单和封存摘要。分别授权后，通过 `market-source read-references` 传入 `source` 复核。部署或查询均不会向交易所发请求。

[一期第 5 步](superpowers/plans/2026-12-09-backend-phase-one.md)沿用 [ADR 0148](adr/0148-manual-strategy-admission-for-experimental-backtest.md) 的手工策略准入。现货 `BINANCE_SPOT` 使用 `BTC_SPOT_MINUTE_BACKTEST_V1` 和 `NEXT_BAR_CASH_SPOT`，线性永续 `BINANCE_USDM` 使用 `BTC_USDM_MINUTE_BACKTEST_V1` 和 `NEXT_BAR_LINEAR_PERPETUAL`。两者分别准备、授权、确认及发布。按 [ADR 0117](adr/0117-immutable-distribution-runtime-generation-and-new-work-activation.md#双市场分钟回测执行能力) 核对各自的执行能力、探针和签发清单。原下一开盘 profile 保留自身的策略、发布清单、执行能力和经济口径，三者不得互相替代。

分钟模型的 `initial_cash` 为正十进制字符串，最多八位小数，省略时沿用 1000 USDT。冻结时按结算精度补足八位，不能四舍五入。初始资金、策略修订、来源规则和窗口共同决定本次模拟模型。样例只证明安装能力，历史核验从原策略修订、准备和来源证据重建模型。部署方须用支持当前参数契约的映像、数据源执行组件和核验组件重新签发。分钟回测按[连续的分段输入](job-execution-contract.md)执行。单个回测结果成员可以超过 128 MiB。部署前须核对[发布表迁移和冷读预算](postgresql-job-publication.md#预算与错误)，并根据完整历史和复核副本的用量设置宿主内存预算。

#### 策略与因子

两市场的定时策略修订分别绑定对应标的、已核验的回调工件、收盘调度及数量和限价规则。两者与[两次 Research](research-factor-input-preparation.md#两市场的整日研究)共同引用同一已发布的 `$close` 因子修订，精确参数为 `{}`。按原确认、发布和构建记录核对规范表达式、程序、算子注册表、数值规范及实际工件对应的认证。禁止按名称重建因子、改用最新修订或借用双均线证书。手工准备只消费自身的验证、冻结、资格和晋升证据。研究结果用于整日逐点对账，不作为手工准入的前置条件，也不自动授予回测权限。

作者通过[本地操作员](strategy.md#保存和查回私有策略)按当前发布与草稿双指纹改稿，按独立发布命令、原保存命令及草稿指纹发布。读者可先按[策略别名核对已发布研究](cli.md#从研究核对策略)，再将选定的策略 ID 和修订指纹用于原准备。单因子研究只说明对应因子在该次研究中的计算和统计，不能据此签发策略冻结、资格或晋升证据。匹配、差异或未做对照均不改变手工准入条件。

#### 取得分钟策略的冻结输入

通过本地 `OnlyAlpha research operator` 的专用管道调用 `describe_private_strategy_callback`。`body` 为空对象时仍查询默认双均线入口，只给 `entry_point` 时仍查询指定入口的工件信息。准备分钟策略时，在 `body` 中同时给出入口、市场和标的。下面是一条完整的单行请求，发送时以换行符结束。

```json
{"request_id":"spot_input_1","op":"describe_private_strategy_callback","body":{"entry_point":"weighted_spot_strategy","market":"SPOT","instrument_id":"BTCUSDT.BINANCE"}}
```

现货使用 `SPOT` 和受支持的币安 USDT 现货交易对。USD-M 永续使用 `USDM` 和 `BTCUSDT-PERP.BINANCE`。按下表选取回调入口。字段缺失、市场与入口或标的不符、夹带自填指纹均拒绝。

| 策略 | 现货 | USD-M 永续 |
|---|---|---|
| 定时开平 | `official_minute_spot_round_trip` | `official_minute_usdm_day_long` |
| 双均线 | `moving_average_strategy` | `moving_average_usdm_strategy` |
| 单因子阈值 | `threshold_spot_strategy` | `threshold_usdm_strategy` |
| 独立开平 | `dual_spot_strategy` | `dual_usdm_strategy` |
| 条件策略 | `conditional_spot_strategy` | `conditional_usdm_strategy` |
| 权重组合 | `weighted_spot_strategy` | `weighted_usdm_strategy` |

回复在原工件信息外增加 `input_binding`。组装草稿时，把其中的 `universe_sha256`、`bar_semantic_sha256`、`calendar_version`、`visibility_policy_sha256` 和回复中的 `artifact_sha256` 分别填入 `callback.definition` 同名字段，勿把 `input_binding` 或 `artifact_sha256` 留在 `callback` 顶层。这些输入只适用于分钟回放。查询不证明行情存在或已获授权，也不保存草稿、发布策略或取得回测资格。

#### 现货分钟双均线

现货与永续分钟签发清单的 `simulation.strategy_entries` 分别列出对应市场的定时、双均线、单因子阈值、独立开平、条件策略和组合策略。双均线使用[现货入口](../examples/strategy/moving_average_strategy.rs)或[永续入口](../examples/strategy/moving_average_usdm_strategy.rs)。签发清单与当前映像、实际回调工件及市场必须匹配，旧清单不能授权新增入口。

1. 确认并发布收盘均线因子，按[因子构建](factor-program.md)分别认证快慢周期。例如将 [SMA](../examples/tb-lib/indicator/sma.json) 的 `period` 分别绑定为整数 5 和 20。即使两者同属一个因子修订，也须核对各自的 READY 证书、规范表达式和参数。 两条线可分别使用 SMA 或 [EMA](../examples/tb-lib/indicator/ema.json)，两个周期均须至少为 2。
2. 通过 `describe_private_strategy_callback` 按市场选择 `moving_average_strategy` 或 `moving_average_usdm_strategy`。在 `save_private_strategy_draft` 的 `callback.factor_publications` 中按 `fast`、`slow` 各填入 `factor_id`、`confirmation_command_id`、`publication_command_id` 和 `parameters`。定义中按别名绑定修订及 `expression_sha256`，两项均取各自参数对应的 `build_factor` 或 `observe_factor_ready` 回执。参数化资产取 [FrozenFactor::expression_sha256](../crates/runtime/src/trading/callback.rs) 的绑定摘要，普通公式取规范文本的 SHA-256。现货数量 `target_quantity` 或永续数量 `quantity` 为正十进制参数。按[分钟策略规则](strategy.md#分钟回测策略)填写固定或相对限价，不带开平仓时刻。使用 `publish_private_strategy_revision` 发布策略。
3. 经 [HTTP 或 MCP](architecture/product-transport-contracts.md) 的 `prepare_backtest` 选择该策略 ID 和修订指纹、对应市场的分钟 profile、授权行情和初始资金。原准备逐项重开因子和策略，要求快线周期严格小于慢线周期，窗口至少覆盖慢线预热。变更周期或限价须重新发布策略。确认后由统一 Runtime 按已闭合柱推进。仅在真实窗口结束后，按[期末处理](strategy.md#分钟回测策略)结清挂单。

#### 独立开平信号

按市场选择 `dual_spot_strategy` 或 `dual_usdm_strategy`。从研究生成策略时，用 `entry_signal` 和 `exit_signal` 指向本人同市场、同标的、同窗口且来源分段有序一致的固定发布。两个别名也可引用同一份发布，分别设置方向和阈值。预览确认各项参数和图身份后再保存、冻结。可在同一计划内填写[挂单及持仓退出条件](strategy.md#分钟回测策略)。验证时分别检查原挂单、撤单请求、终态、买卖成交数量和费用。

#### 开仓规模与复合策略

分钟回测的现货 `target_quantity` 和永续 `quantity` 各用一个字段指定[开仓规模](strategy.md#分钟回测策略)。例如以 200 USDT 开仓，买卖分别相对收盘价偏移 35 和 −35 基点时，现货参数包括 `"target_quantity":{"notional":"200"}`、`"buy_offset_bps":{"integer":"35"}` 和 `"sell_offset_bps":{"integer":"-35"}`。永续按权益 20% 开仓则用 `"quantity":{"equity_bps":"2000"}`。试算时以实际限价乘数量和乘数，金额应不超过预算，加一手应超出预算。

下表对应[三日双市场样本](../src/worker/minute/calculation/official_history.rs)，每例使用 4320 根一分钟成交柱。趋势线为 EMA60。开仓后按实际持仓平仓，归零后冷却 2160 根。各例独立运行。

| 策略 | 开仓 | 退出 | 开仓规模 |
| --- | --- | --- | --- |
| EMA 趋势 | EMA5 上穿 EMA20，收盘在趋势线上，且收盘高于 EMA20 或 EMA5 高于趋势线，连续确认两根 | EMA5 下穿 EMA20 | 权益 20% |
| MACD 趋势 | 金叉且收盘在趋势线上 | 死叉或移动止损 25 基点 | 200 USDT |
| 布林带回归 | 收盘从下方穿回下轨，平仓后先等入场条件失效 | 收盘达到中轨或止损 120 基点 | 200 USDT |
| 唐奇安突破 | 收盘突破前窗上轨且高于趋势线，只取从假到真的信号 | 跌破前窗下轨或移动止损 30 基点 | 权益 20% |
| EMA 风险仓位 | 同 EMA 趋势 | 下穿或 3 倍 ATR 止损 | 风险 10 基点，名义上限 20% |
| MACD 保本 | 同 MACD 趋势 | 死叉或止损 120 基点，涨 15 基点保本上浮 3 基点，涨 40 基点启动 25 基点移动止损 | 权益 20% |
| 布林带 ATR | 同布林带回归 | 收盘达到中轨或 3 倍 ATR 止损 | 0.003 BTC |
| 唐奇安风险仓位 | 同唐奇安突破 | 通道退出或 3 倍 ATR 止损，涨 15 基点启动 2 倍 ATR 移动止损 | 风险 10 基点，名义上限 20% |

使用 [模板目录](architecture/product-transport-contracts.md) 的参数核对。用到 ATR 的三种策略均以 14 为周期，首值在第 15 根。2160 根冷却只在三日验证时设置。逐笔检查信号时刻、下一根撮合、实际数量、平仓归零和费用。风险模式再检查增一手时至少超过一项上限，按成交后可见的成本与峰值核对保护线。

#### 分批止盈

两市均将 `price` 绑定到已发布的 `$close`。收盘高于上一根时按 200 USDT 开多，每个 UTC 日最多一次。买入限价按收盘计算，卖出偏移 −1 基点。上涨 5 基点时先减仓，成交后启动保本。连续三根下跌、下跌 100 基点触发止损或持仓满 30 根均可清仓，清仓后冷却两根。

- `partial_profit` 先卖初仓的 50%，相对成本上涨 15 基点时清仓。
- `partial_trailing` 先卖初仓的 50%，成交后启用距本轮最高收盘 5 基点的移动止损。
- `partial_ladder` 在上涨 5 和 12 基点时各卖初仓的 35%，上涨 15 基点时清仓。
- `partial_staged` 同样按 5 和 12 基点减仓，第一档成交后保本，第二档成交后启用距最高收盘 5 基点的移动止损。

用三日一分钟窗口逐笔核对各档卖量、剩余仓位和每笔手续费。可将第一种模板卖出偏移改为 +10 基点，核对首档未成交又达到终档时的撤单及确认后卖量。将 `partial_staged` 的第二档涨幅改为 9 基点可核对跳档合单和两种保护同时启动。将 `partial_ladder` 的卖出偏移改为 +4 基点可核对第二档撤单。查询[信号与持仓](architecture/product-transport-contracts.md)时，同轮减仓和最终退出应有相同的周期号。

#### 按初始风险倍数退出

两市的四个模板沿用收盘高于上一根时开仓、连续三根下跌时退出的条件，每日最多开仓一次。买入偏移为 0，卖出偏移为 −1 基点。核对初始止损、逐档卖量、下一根成交和首次激活时刻时，使用 3 天共 4320 根一分钟成交柱。

| 模板 | 初始止损 | 止盈与保护 |
| --- | --- | --- |
| `fixed_risk_reward` | 成本下方 5 基点 | 3R 清仓 |
| `atr_risk_reward` | 开仓信号的 1 倍 ATR，周期 14 | 1.5R 清仓，后续 ATR 不改变目标 |
| `risk_ladder` | 成本下方 6 基点 | 1R 和 2R 各卖初仓 35%，首档成交后保本，2.75R 清仓 |
| `risk_staged` | 成本下方 6 基点 | 同样减仓，收盘达到 1R 即保本，2R 启动 5 基点移动止损，4R 清仓 |

价格触发与成交确认分开观察。核对 `risk_staged` 的保护线可在减仓成交可见前生效，`risk_ladder` 则等实际减仓才保本。已平轮次分别查触发 R、成交 R 和扣费后的整轮风险倍数。

#### 锁盈与浮盈回撤

两市均可选择以下模板。每次按 200 USDT 名义金额开仓，买卖限价偏移分别为 0 和 −1 基点。每日最多开仓一次，最长持有 30 根，连续三根收跌仍可触发退出。激活和触发均按持仓可见的收盘判断。详见[分钟回测策略](strategy.md#分钟回测策略)。

| 模板 | 开仓与初始止损 | 利润保护 |
| --- | --- | --- |
| `risk_profit_lock` | 连涨三根，止损 3 基点 | 最高收盘达到 2R 后锁定 0.5R |
| `risk_trailing` | 收涨一根，止损 6 基点 | 2R 后按 1R 距离跟踪最高收盘 |
| `risk_step_lock` | 收涨一根，止损 6 基点 | 1R 保本，2R 和 3R 各减初仓 35%，实际减仓后分别锁定 0.5R 和 1.5R |
| `risk_giveback` | 收涨一根，止损 6 基点 | 2R 后从最高单位浮盈回吐 40% 时退出 |

使用三日一分钟窗口，核对锁盈激活时间和减仓成交可见时间。比较 `risk_trailing` 和 `risk_giveback` 时检查首次保护差异、退出线和实际成交 R。浮盈回吐的分母是最高单位浮盈，不能用账户权益替代。

#### 时间退出

以下模板用于现货和 USD-M 永续。开仓条件为收盘较前一根上涨，按 200 USDT 名义金额开仓，初始止损为 6 基点。买卖偏移分别为 0 和 −1 基点。每日最多开仓一次，持有上限 30 根，连续三根收跌也可触发退出。表中期限都从对应成交首次可见的收盘算第 0 根。

| 模板 | 检查条件 |
| --- | --- |
| `risk_progress` | 第 2 根结束时仍未达到 3R 则退出 |
| `risk_progress_staged` | 第 2 根检查 1R，第 4 根检查 3R |
| `risk_stagnation` | 达到 2R 后连续 2 根未创本轮收盘新高则退出 |
| `risk_partial_timeout` | 2R 和 3R 各减初仓 35%，两档成交后分别限 5 根、1 根，先到期的生效 |

使用同一市场的三日一分钟窗口，比较前两个模板的首次时间管理差异。按[时间退出规则](strategy.md#分钟回测策略)分别核对达标、减仓成交、到期、委托与实际平仓时间。无价格触发线时核对成交 R。

#### 清仓后再入场

使用双市场各自的三日一分钟行情。四个模板按 200 USDT 名义金额开仓，每个 UTC 日最多开仓两次，默认冷却两根。开仓条件为收盘上涨，价格恢复模板用收盘下跌。按[策略契约](strategy.md#分钟回测策略)核对以下行为。

| 模板 | 检查条件 |
| --- | --- |
| `reentry_cooldown` | 止损 6 基点后冷却 10 根，止盈 9 基点后冷却 3 根 |
| `reentry_confirm` | 持仓上限 1 根，时间退出后须见开仓条件失效，解除冷却后连续上涨 2 根重新确认 |
| `reentry_recovery` | 止损 5 基点后连续两根收盘恢复至清仓成交价上方至少 0.5R |
| `reentry_pullback` | 止盈 14 基点后，等待收盘低于或等于清仓成交价的 99.96%，重新确认开仓 |

先定位第一笔清仓成交的入账柱，按实际成交价和上轮初始风险距离计算价格线。用 `REENTRY_BLOCKED` 和 `REENTRY_RELEASED` 分别查等待区间和解除时刻，再查下一笔买入是否成交。当天开仓达到上限后，解除再入场限制仍须等待日内限制解除。

#### 清仓后调整开仓规模

使用 12 月 3 日至 5 日两市各 4320 根一分钟柱。四个模板只需 `price` 绑定 `$close`，以每轮首次可见清仓的收盘核算盈亏。每个 UTC 日最多建仓三次，零点收盘不开仓。

| 模板 | 核对内容 |
| --- | --- |
| `size_after_stop` | 固定 0.003，止损后下轮减半。现货为 0.0015，永续按步长取 0.001 |
| `size_loss_ladder` | 200 USDT，连亏一轮和两轮后分别按 150 和 80 USDT 换算 |
| `size_win_restore` | 每次按当前权益的 20% 做原计划，连亏后缩至原计划的 75% 或 40%，盈利逐档恢复 |
| `size_reentry_risk` | 权益的 1 基点作为风险预算，止损 5 基点后等待连续两根恢复至少 0.5R，下一轮预算减半。连亏两轮后暂停 6 根，预算缩至原计划的 20% |

在信号页对照 `management.size_control`、委托和同单成交。按 `SIZE_REDUCED` 检查实际缩量，按 `SIZE_RESTORED` 检查恢复当根，按 `SIZE_BELOW_MINIMUM` 检查缩量后无法交易的信号没有受理单。买入持有基准只用首开计划，不跟随策略调仓。

#### 账户权益回撤降仓

两市共用以下四个分钟模板。均按上一收盘判断价格变化，回落时尝试开多，每个 UTC 日最多开仓两次。回撤阈值为三日样本演示参数。参数约束和确认规则见[分钟回测策略](strategy.md#分钟回测策略)。

| 模板 | 开仓计划和回撤控制 |
|---|---|
| `drawdown_size` | 固定数量 0.01，回撤达到 1 基点后开仓减半 |
| `drawdown_ladder` | 计划 600 USDT，回撤达到 1、2 基点后分别按 75%、40% 开仓 |
| `drawdown_restore` | 计划为权益的 40%，回撤达到 2 基点后按原计划的 75% 开仓，收窄到 1 基点以内需连续确认两根，回到高点直接恢复 |
| `drawdown_loss_risk` | 计划风险为权益的 1 基点。回撤达到 1 基点后限为 40%，与止损后半仓、连亏后 75% 或 20% 取最小值，并检查价格恢复和连亏暂停 |

按曲线上各根收盘的 `nav` 逐根取历史最大值，核对 `management.drawdown_control` 的高点、回撤和持续柱数，跨日和跨页继续累计。曲线的 `high_water_mark` 另含分钟内的账户事件高点，须按账户序列核对。按 `DRAWDOWN_REDUCED` 查首次进入更深档的收盘，再按 `SIZE_REDUCED` 查实际缩量的买入计划，对照订单和同单成交。恢复过程分别检查确认进度、退档与下一次买入时生效的比例。

#### 深度回撤暂停与试探恢复

现货与 USD-M 共用以下模板，参数按三日样本演示。暂停线、解除线和比例的定义见[策略契约](strategy.md#分钟回测策略)。每轮试探次数按实际建仓计算。

| 模板 | 原计划 | 暂停线与解除线（基点） | 试探比例 | 每轮上限 | 首次与再次暂停（根） |
|---|---|---|---|---|---|
| `drawdown_pause` | 固定 0.01 | 2、1 | 25% | 1 | 12、12 |
| `drawdown_probe` | 两档降仓，600 USDT | 3、1 | 30% | 2 | 6、6 |
| `drawdown_probe_retry` | 风险预算为权益的 1 基点，叠加连亏和止损后限制 | 2、1 | 35% | 2 | 4、12 |
| `drawdown_recovery` | 权益的 40%，降仓档位连续两根确认恢复 | 3、2 | 50% | 3 | 4、8 |

先按 `DRAWDOWN_PAUSED` 检查暂停区间及并存限制，再用 `DRAWDOWN_PROBE` 定位仓位首次可见的收盘。由实际买卖成交核算试探净盈亏，按 `DRAWDOWN_REPAUSED` 和 `DRAWDOWN_RESUMED` 检查重新计时和解除事件。继续核对下一笔委托的规模与是否满足其他限制。

#### 账户回撤减仓与清仓

两市共用以下八个模板。前四个计划买入 0.01。后四个在现货计划买入 0.02，在 USD-M 计划买入 0.01，两档累计卖出比例分别为 30% 和 60%。回撤达到 1 基点后新开仓限为 80%。以下均为三日样本的演示参数，见[持仓保护规则](strategy.md#分钟回测策略)。

| 模板 | 持仓动作 |
|---|---|
| `drawdown_reduce` | 首次止盈线为涨幅 8 基点，卖初仓 20%。回撤达 2 基点时，按触发时余仓再减半 |
| `drawdown_exit` | 回撤达 3 基点时清仓 |
| `drawdown_reduce_exit` | 回撤达 2 基点减半，达 5 基点清余仓，跨两线直接清仓 |
| `drawdown_exit_recovery` | 回撤达 3 基点时清仓并暂停 4 根。清仓冷却 3 根，要求信号重置，下轮上限 60%。解除线为 2 基点，试探 50%，最多 3 次，失败再次暂停 8 根 |
| `drawdown_reduce_ladder` | 现货回撤达 3、4 基点逐档减仓，USD-M 为 3、6 基点 |
| `drawdown_reduce_jump` | 两市均设为 1、2 基点，首轮直接跳至第二档，只发一笔减仓单 |
| `drawdown_reduce_ladder_exit` | 沿用逐档减仓线，现货回撤达 5 基点清仓，USD-M 为 8 基点 |
| `drawdown_reduce_mixed` | 涨幅达 8 基点先止盈 20%，用余仓计算两档目标。现货回撤线为 2、3 基点，USD-M 为 3、5 基点 |

按每根可见权益和历史最高收盘权益独立核算回撤，按 `DRAWDOWN_REDUCE`、`SECOND_DRAWDOWN_REDUCE`、`DRAWDOWN_EXIT` 核对决策，按 `DRAWDOWN_REDUCE_JUMP` 查看跳档首次触线，再按委托、实际成交和下一收盘可见仓位核对结果。回撤卖出与分批止盈分开归因，末单未成交时保留实仓。

#### 日内开仓缩量

使用币安现货和 USD-M 各三天的一分钟柱。模板的开仓时段为 UTC 00:01 至当日结束，00:00 收盘仍更新风险状态。按收盘曲线重算 UTC 日初、当日最高权益、触线档位和换日解除时点。比较首日首单、缩量后的下一单和换日首单，再核对委托数量及下一开盘的成交。示例基点只用于演示规则。

| 模板 ID | 验证内容 |
| --- | --- |
| `daily_loss_size` | 日亏损达到 1 基点，固定数量 0.01 按 50% 开仓。 |
| `daily_drawdown_size` | 现货回撤 2 基点、永续 3 基点后，固定数量分别从 0.02、0.01 减半。 |
| `daily_loss_size_ladder` | 固定金额 600。日亏损 1 基点后按 75%，现货达到 2 基点、永续达到 3 基点后按 40%。 |
| `daily_drawdown_size_ladder` | 现货回撤 2、3 基点，永续回撤 3、4 基点，开仓比例分别为 75%、40%。核对直达二档时只采用最深档。 |
| `daily_size_restore` | 以权益的 40% 为原计划，日亏损 1 基点后减半。换日首单按当时权益重新计算。 |
| `daily_size_mixed` | 初始风险预算为权益的 2 基点。日亏损和日内回撤各限 50%，连亏限 75%，跨日回撤限 60%，核对并列来源、最小比例和剩余限制。 |
| `daily_loss_size_recovery` | 日亏损 1 基点后减半。回到日初权益及以上并连续确认两根后恢复。 |
| `daily_drawdown_size_recovery` | 日内回撤 1 基点后减半。连续两根收盘达到当日高点后恢复。 |
| `daily_loss_size_staged_recovery` | 以日初权益为基准。首档 1 基点限 75%，二档现货 2 基点、永续 4 基点限 40%。亏损收窄至 1、0 基点各确认两根，先退回首档，再解除。 |
| `daily_drawdown_size_staged_recovery` | 同样的两档比例与确认要求，改用当日最高收盘权益。核对更新高点后的每次确认。 |
| `daily_size_retrigger` | 延长持有至 24 根，核对回撤减半、回到当日高点后恢复和再次触线。 |
| `daily_size_recovery_mixed` | 日亏损与日内回撤各限 50%，分别确认两根和三根。连亏 75% 和跨日回撤 60% 继续独立判断。 |

#### 日内减仓

在币安现货和 USD-M 的三日一分钟样本中，按 UTC 日界复算日初权益与当日最高收盘权益。每轮在首次触线时记录实仓，按市场步长向下取整累计卖量，逐笔核对原单、成交和余仓。手续费与资金费按实际入账时刻计入权益。

| 模板 | 重点核对 |
|---|---|
| `daily_loss_reduce` | 日亏损达到 1 基点后卖出 30%。 |
| `daily_drawdown_reduce` | 日内回撤达到现货 2、永续 3 基点后卖出 30%。 |
| `daily_loss_reduce_ladder` | 首档 1 基点，二档现货 2、永续 3 基点。累计卖出 60%。 |
| `daily_drawdown_reduce_ladder` | 二档现货 4、永续 5 基点。首档已成交量计入累计卖量。 |
| `daily_reduce_exit` | 日亏损先减仓，达到现货 2、永续 4 基点后清仓。 |
| `daily_reduce_mixed` | 先止盈卖出现货 20%、永续 10%，再比较日亏损、日内回撤和账户回撤的余仓目标。日内回撤两档现货为 1、2 基点，永续为 3、4 基点。跳档只发一单，按原单归因。 |

#### 日内清仓与恢复

币安现货和 USD-M 永续均使用已发布的 `$close`。每次计划开多 0.01 BTC，买卖限价偏移分别为 1 和 −2 基点，每日最多开仓两次。普通退出需连续十根反向收盘，最长持有 30 根。下表的小阈值用于三日分钟样本验证。

| 模板 | 开仓条件与核对要点 |
| --- | --- |
| `daily_loss_exit` | 收盘下跌时开仓。相对 UTC 日初权益亏损 1 基点清仓。 |
| `daily_drawdown_exit` | 收盘上涨时开仓。相对日内最高权益回撤达到现货 1 基点或永续 3 基点时清仓。 |
| `daily_risk_exit` | 收盘下跌时开仓。两条线均设 1 基点，同时命中时归因于日亏损。 |
| `daily_exit_recovery` | 沿用日内回撤清仓。清仓后冷却 3 根，次日 UTC 00:01 起可按原量的 60% 开仓。 |

逐柱核对日初、当日最高和实际总权益。检查 `DAILY_LOSS_EXIT`、`DAILY_DRAWDOWN_EXIT` 中的首个清仓决策与后续成交。确认当日不再开仓，恢复模板在新日时段开放后按 0.006 BTC 下单。回测对比检查 `daily_exit_ns`。

#### 连续交易限制

两市均可从目录选择以下模板，按原因子绑定、预览和发布流程提交。使用同一三日一分钟窗口，保留模板原始冷却设置。

- `ema_daily` 每日最多开仓一次，日亏损 300 基点或日内回撤 500 基点后当日停止新开仓。
- `macd_session` 每日最多开仓一次，允许 UTC 22:00 至次日 02:00 之前开仓。连续亏损两次后暂停 120 根。

两者均在持仓满 30 根时尝试退出，原退出信号仍有效。按实际成交所在日验证次数，核对费用和资金费后的平仓净盈亏，检查 `ENTRY_RISK`、`ENTRY_BLOCKED` 和 `ENTRY_RESUMED` 返回的时间及对应条件。重点核对跨页查询和 UTC 零点前后的持仓。

#### 条件策略

选择对应市场的条件策略入口。使用 `strategy_from_research` 时，按别名逐项提交本人固定的研究发布。所有输入须对应同一市场、标的、时间窗和有序行情修订。直接编辑时，`factors` 使用相同的别名及本人发布的因子，`blend` 为 null。别名区分大小写，由英文字母、数字、下划线组成，不能以数字开头，最长 32 字符。两组共用 1 至 8 个不同别名。缺少引用或多绑定因子均拒绝。

以下是 `strategy_parameters.conditions` 的布林带回归示例。将 `price` 绑定到收盘价，`lower`、`middle` 分别绑定到 [BBANDS](../examples/tb-lib/indicator/bbands.group.json) 的下轨和中轨，采用相同周期。另填数量和两侧限价。收盘低于下轨时开多，回到中轨时平多。

```json
{
  "entry": {
    "mode": "ALL",
    "items": [
      {"left": {"factor": "price"}, "op": "LT", "right": {"factor": "lower"}}
    ]
  },
  "exit": {
    "mode": "ANY",
    "items": [
      {"left": {"factor": "price"}, "op": "GE", "right": {"factor": "middle"}}
    ]
  }
}
```

[唐奇安通道](../examples/tb-lib/indicator/donchian.group.json) 默认周期为 20，上下轨包含当前柱。突破策略将 `upper`、`lower` 分别绑定到上、下轨，保留 `price`。用 `{"left":{"factor":"price"},"op":"GT","right":{"previous":"upper"}}` 判断开仓，用 `{"left":{"factor":"price"},"op":"LT","right":{"previous":"lower"}}` 判断平仓。第 21 根才具备第一份完整的前窗。

通过 `preview_strategy` 重新核对可编辑计划并保存、发布。用发布指纹准备回测。修改条件或管理参数会改变冻结定义，旧作业仍使用原版本。信号页展示[每项判断及未触发原因](architecture/product-transport-contracts.md)。

#### 单因子阈值

`threshold_spot_strategy` 和 `threshold_usdm_strategy` 从本人已发布因子绑定 `signal`，保留原请求参数并核对 READY、行情字段和预热。开、平仓阈值分别为 `open_threshold`、`close_threshold`，另给买卖限价和对应市场的数量。收盘判定[信号](strategy.md#分钟回测策略)后从下一根具备撮合资格的柱开始观察，窗口结束仍有未成交委托时按原模型到期。

#### 分钟权重组合

1. 用 [组合版本接口](architecture/product-transport-contracts.md#保存与查询组合版本) 选定本人组合修订。使用原 `market` 和 `instrument_id`，分别选择现货 `weighted_spot_strategy` 或 USD-M `weighted_usdm_strategy`。安装探针核对该市场的全部入口均已注册，定时样例只验证市场执行。新增入口要求用当前映像重新验证并签发。
2. [HTTP 和 MCP 策略作者](architecture/product-transport-contracts.md#分钟策略编写与发布)只提交原组合引用和策略参数，服务端装配并核对下述绑定。使用部署管道时，在本地草稿的 `callback` 中填写 `blend_id`、`blend_revision_fingerprint`（所选版本的 `revision_fingerprint`）及 `configuration_fingerprint`。按 2 至 8 个原别名逐一提供因子发布命令、确认命令、修订、精确参数和表达式绑定。核对有效参数、计算图及对应的 READY 证书。可选[已覆盖的收盘信号](factor-program.md#收盘信号)，包括 EMA、ROC、动量和收盘价偏离，也可绑定[多列信号](factor-program.md#多列信号)。组合按预热最长的成员确定首次完整信号，跨日保持递推状态。
3. `definition.params` 对每个别名声明 `weight_q18_<别名>`，用有符号整数表示原十进制权重乘以 10¹⁸。例如权重 `-0.4` 对应 `{"integer":-400000000000000000}`。不能取近似值或自动归一化。另给一组[买卖限价参数](strategy.md#分钟回测策略)及现货 `target_quantity` 或永续 `quantity`。沿用原草稿和发布流程。 可成组给出[开平阈值和方向](strategy.md#分钟回测策略)。
4. 选取本人获准的同市场同标的回测行情，独立核对时间轴、全体别名预热、窗口内逐点信号和恢复检查点。研究引用不决定回测窗口，也不授予执行资格。改权重或研究成员须先另存组合修订并重新发布策略。

#### 准备原件

原准备同时绑定主体、语义库、准备命令、预约的创建命令、市场、profile、策略修订、执行配置、发布清单、原工作和 Generation。按来源角色逐项核验获准的 Integration 及修订、标的、原件、封存证明、时间窗和可见时点。现货使用获准的 Binance USDT 交易对成交柱，按来源的原始 exchangeInfo 复核标的、报价精度、价格和数量步长、上下限及名义金额范围。跨段规则有变化时拒绝整窗执行。永续使用 `BTCUSDT-PERP.BINANCE` 的合约成交柱，另核对 MARK、INDEX 和资金费官方原行。结算 MARK 来自同一资金费记录，不能由普通 MARK 或 INDEX 替代。整日样本按 UTC 开盘归属，规则及资金费模型见[冻结分钟配置](superpowers/plans/2026-12-09-backend-phase-one.md#资金费与分钟模型配置)。模拟规则不证明交易所当时的真实可成交性。

#### 验证与执行

原准备在真实输入轴核对向量与事件因子的逐点等价、可见前缀和必要的恢复证据。验证期间关闭下单。[分钟回测策略](strategy.md#分钟回测策略)只读取已闭合的本市场成交柱因子和获准的交易状态。现货回调返回维持或目标总量，Runtime 核对持仓与在途委托后，只对尚未覆盖的差额按冻结的买卖限价政策生成意图。永续由受信原生回调明确给出合约限价意图，单向净仓平仓须带 `ReduceOnly`。两者均经统一 `OnlyAlphaRuntime` 核验、风控和执行。模拟券商只在开盘时已具备资格的后续柱撮合限价单，按该柱触价与委托限价处理，在该柱闭合时交付成交回报。禁止用当前柱的未来值提前成交，或由 Backend 根据预期成交直接生成账务。

#### 确认与恢复

原验证进程完成回收，实际输入、策略冻结、资格、晋升和工件证据齐全后，才能签发最终准备指纹。首次确认和重放均核对认证主体、显式市场、原准备命令、原预约创建命令与最终指纹，按原件查证 profile、授权和执行绑定。首次确认须在原事务中核对 READY 并消费唯一预约。错市场、错 profile、错修订或缺证均不得创建 Run，也不得返回其他意图的成功回执。结果未知时只查原操作。重启后按[固定发布的回测统计](architecture/product-transport-contracts.md#固定发布的回测统计)精确冷读。

## User path and scope

本节保留 Web 产品场景的范围。下述策略、日期和模拟参数只属于该场景。Backend 一期的实际入口及分钟模型见上文。

The formal Shipping Web path is: select a published exact Factor Revision, save the Strategy Definition, choose a data source, confirm the Strategy and prepare Backtest, wait for READY, separately confirm start, then inspect progress and results. The source selector uses the existing Product source query; Factor selection uses the existing Private Assets registry and exact-revision reader. No Study, Research Run, Agent connection or model call is required. Existing strategy and preparation history remains discoverable after reload, including tasks that have not created a Run.

The initial profile is Binance Spot `BTCUSDT.BINANCE`, one-minute finalized bars and the existing price-volume momentum Factor. Entry is Factor >= 0.001 when flat; exit is Factor <= 0 when held. Position size is 0.01 BTC, initial cash is 10,000 USDT, with one long position and no additions, shorting or leverage. A close signal can execute no earlier than the next open. The existing two-basis-point full-precision slippage and 0.1 percent quote-currency fee model remain explicit. Current captured venue rules are simulation assumptions, not historical venue acceptance.

The Backtest samples bar opens from 2025-01-03 00:00 UTC inclusive to 12:00 UTC exclusive. Its exact graph determines the separate warmup. The protected 2025-01-05 to 2025-01-06 interval is not read. Final open positions are valued at the last available close; no fictitious liquidation, fee or fill is added. Results retain net profit, realized/unrealized profit, return, drawdown, fees, trades, positions and the same-quantity buy-and-hold comparison. Short samples do not acquire annualized performance claims.

## Preparation and original identity

下述 Rust 作者正文、准备输入和 V3 发布清单描述现有现货下一开盘 profile。双市场分钟模型的接入须另行核验相应的策略、来源、规则和执行能力，不能复用该 profile 的固定声明。

Rust Backend 的单标的原生回调使用版本 2 的私有策略作者正文。正式 operator 的 `save_private_strategy_draft` 接收 `command_id`、`strategy_id`、`expected_revision_fingerprint`、`expected_draft_fingerprint` 及 `callback`。两个前任均按确切值比较，首次创建使用 JSON null。`publish_private_strategy_revision` 使用独立 `command_id`、`strategy_id`、`save_command_id` 和 `draft_fingerprint` 发布该次保存。`observe_private_strategy_revision` 用相同发布请求读回原修订。已认证主体拥有其创建的私有策略，读取修订须同时核对原保存及发布记录的主体。

`callback` 固定 `schema_version=2`、`interface_version=onlyalpha:strategy@2.0.0`、`entry_point=moving_average_strategy`、实际加载的 `executable_sha256` 和 `catalog_generation_fingerprint`。`definition` 是 strategy 库的规范 StrategyDefinition 记录，含静态入口清单摘要、原生单标的收盘调度、`fast` 和 `slow` 的版本和表达式摘要、正十进制 `target_quantity` 及冻结输入范围。`factor_publications` 为每个别名保存 `factor_id`、原 `confirmation_command_id`、`publication_command_id` 和确切 `parameters`。保存、发布和原准备均以主体授权的发布原件与同一 ELF 的 READY 构建核对表达式和绑定，并通过已安装 ELF 的 NativeInstrumentRegistry 装载声明。修订指纹为规范 JSON 记录的 SHA-256，正文含版本化契约、策略身份、主体、父修订、原保存命令及草稿指纹和原回调。`describe_private_strategy_callback` 给出安装映像的接口、入口、原生清单摘要和算子目录身份。

查询插件或本地文件的选择使用原 V2 正文。显式录制行情使用 V3，原有 source 字段之外固定 `kind=RECORDED_REVISION`、`market_data_revision_fingerprint`、规范 `bar_semantic` 和以开盘纳秒计的半开区间 `[start_ns,end_ns)`。意图和受理正文的契约后缀分别使用该次输入版本，V2 继续使用原规范字节及预约公式。首次受理按原命令和未来命令协调排他锁，在同一事务核对精确策略、来源授权、目录、发布凭证及当前 Generation，写入 ACCEPTED 和预约。原命令重放或观察依原准备和回执核对冻结输入，不随新发布改变。

Rust 本地 `observe_backtest_preparation` 按当前语义库、认证主体和两条原命令获取主体范围的观察屏障。`ACCEPTED` 返回主体与精确原正文匹配的既有回执。`NO_PREPARATION_FOR_SUBJECT` 确认合资格主体在本次观察时无该次准备，调用方保留原意图并继续观察。`UNRESOLVED` 保留原准备在途或屏障忙。错配和读证失败分别返回所属错误。正式 HTTP 的全局命令观察继续独立证明 `Binding None` 及无操作行。正式写入沿用全局唯一性检查。

Backtest preparation input version 2 carries a tagged origin. `MANUAL_STRATEGY` selects the exact existing private Strategy ID and revision fingerprint; private IDs keep their existing bounded identifier language and are not UUIDs. `FROZEN_STRATEGY` selects exact frozen Strategy, Freeze relation, Qualification Decision and Promotion references. Common source, release, expected Generation and original future Backtest Command remain explicit. Command and reserved Run identities remain UUID4-domain identities under the existing reservation formula.

### 回测行情与市场规则绑定

插件查询和本地文件导入沿用 V2。Backend 按发布的 Integration、精确配置修订、来源、环境、标的和用途核对授权。需要外部查询时，数据源插件接收标的、时间窗与 Bar 周期。本地文件通过独立的 `onlyalpha-data-source-local` 解析 CSV、JSONL 或 Parquet。两路返回同一项目 Bar 类型，保留原始事实身份、事件时间和可见时间。

使用已录制行情时，调用同一 `prepare_backtest` 并提交 V3。它在原 source 字段中增加 `kind=RECORDED_REVISION`、`market_data_revision_fingerprint`、`bar_semantic`、`start_ns` 和 `end_ns`。调用方可通过 `list_recorded_revisions` 按已获准的来源列示候选，明确选择一份修订。Backend 按原 Acquisition 和 Attempt 对应的 COMPLETE 结果与 Seal 校验 PostgreSQL 目录，通过精确 Segment 读取 ClickHouse。请求用左闭右开的 Bar 起点区间，每根闭合 Bar 的事件时间为该根的右端点。Backend 核对完整封存轴后取子窗。后续同窗修订有独立身份。同一准备命令重放仍绑定原修订与窗口。

上述两种准备输入使用同一个 `release_manifest_fingerprint` 字段选择[发布清单 V3](adr/0117-immutable-distribution-runtime-generation-and-new-work-activation.md#本地-backtest-准备发布清单)。
签发、受理、重开和验柱只接受完整的 V3 清单。重放已受理命令仍须查证原回执。
清单缺件时不得补签，不得据此断言原命令未受理。

现货下一开盘模型的 V3 清单只为具备[现货下一开盘执行能力 `/2`](adr/0117-immutable-distribution-runtime-generation-and-new-work-activation.md#有限作业执行能力与原工作绑定)
和 `ONLYALPHA_SPOT_EXECUTION_PROBE_V2` 的安装签发、受理和装配。
准备选择输入及重开装配时，原清单的 Generation、ELF 和算子目录必须与原预约和实际加载的回调一致。
V2、V3 准备输入和 V3 发布清单各自说明数据格式，均不授予执行权。

部署签发时冻结验柱组件、交易组件、同一份单标的规则原件和一次采集时刻。
清单的 `simulation` 使用以下精确值。十进制数量、倍率和费率使用字符串。

```json
{
  "basis": "FROZEN_SIMULATION",
  "reference_policy": "MODEL_NEXT_OPEN",
  "initial_cash": "10000",
  "currency": "USDT",
  "positions": [],
  "buy_multiplier": "1.0002",
  "sell_multiplier": "0.9998",
  "fee_rate": "0.001",
  "fee_currency": "USDT"
}
```

买卖开盘价按对应倍率全精度计算，费用按报价币计。目标量取实际冻结的策略回调，
双均线样本为 0.01 BTC。捕获的规则只用于冻结模拟，不证明交易所在历史时点接受订单。
`validate_backtest_input` 重开原预约、清单、签发凭证和封存样本，把实读的标准 Bar 交给原验柱规则。
缺行、缺证、规则原件改变或授权撤销时，调用方可独立观察原准备回执，并按实际错误处理。

READY 前按原预约核验数据修订、时间窗、验柱证据和交易规则。由原准备把实际
`RunConfiguration`（版本 5，账户检查点版本 6）、账户与簇、策略修订、Generation、标的精度和费率投影至
[`SpotModelConfig`](../contracts/wasm/v3/market.wit)，核对返回的规则、结算、费用及模型指纹。
版本 5 的 `admission_limits` 固定为 `{"schema_version":1,"kind":"NO_CUMULATIVE_LIMIT"}`。
已结束的订单数量不限制后续订单受理。资金、仓位、风险、市场规则、在途责任和资源预算仍逐项核对。
最终准备和 Run 共同绑定这些执行输入与发布清单指纹，由 `OnlyAlphaRuntime` 运行统一交易循环。

The original preparation owns data acquisition/materialization, executable validation, Freeze, Qualification and Promotion. It does not require a not-yet-produced admission in order to accept a manual preparation. Existing source authorization, namespace and physical-session checks remain mandatory. The expected active Generation is the Human-observed compare-and-set predecessor. The existing installed environment producer may prepare and activate the selected release in the same Registry under the original preparation Command; the durable environment output records the actual resulting Generation and original reserved-work binding. Readers and execution bind that actual Generation rather than substituting the predecessor. No new Runtime mode or parallel environment is introduced.

Derived Strategy/Freeze/Qualification/Promotion references may be absent before READY and must never be filled with placeholder hashes. Stable operation checks compare original origin, source, Command and reserved work. READY requires complete re-opened owning proofs and a final preparation fingerprint. Confirmation pins that fingerprint and creates only the original reserved Run. UNKNOWN observes the original operation. After an accepted preparation, only an explicitly proven Start/service refusal with verified non-submission may permit another explicit Start attempt with that same future Command and intent.

### Web 场景的显式拒绝

本节描述 Web 操作的产品要求。当前回环 HTTP 的准备响应和回执查询分别以[传输契约](architecture/product-transport-contracts.md)与 [OpenAPI](../contracts/http/openapi.json) 为准。

The prepare POST has one scoped reply union: the complete accepted preparation view, or `NOT_ACCEPTED` with the original Command, complete typed input and `CONDITIONS_CHANGED` / `SOURCE_UNAVAILABLE`. Only the exact pre-accept release mismatch or Source permission refusal branches construct that reply, after re-reading the original Command binding. An already-accepted original returns its actual view; an admitted/uncertain binding remains UNKNOWN. No post-accept error, generic error code, 404 or absence query can manufacture this reply.

The reply reports that this original HTTP invocation did not start preparation; it does not revoke the Command or create a terminal ledger fact. Web verifies both original Command and every input field before retaining that explicit refusal. A retained refusal never overrides a subsequently accepted original preparation. Fresh context and original-Command observations give that positive authority priority. The user's “return to conditions and confirm again” action queries the original Command first: an actual preparation or Run is restored through the normal successful exact-intent validation and consumption path, with identity retained in its canonical URL and database history; an unavailable or uncertain query retains the auxiliary marker. Only the already-correlated explicit refusal together with the Backtest Command query's successful strict `{schema_version:2,command_id,state:"NOT_ACCEPTED"}` observation matching that exact Command permits that explicit action to discard the still-matching auxiliary intent and refresh conditions. This successful read-only observation is emitted only after verifying the expected semantic namespace, taking the original Command barrier and proving canonical Binding None with no operation row. Admitted, foreign, missing-downstream, driver and integrity failures never use it; generic Research/resource NOT_FOUND behavior remains unchanged. Ordinary `loadPreparation` still requires a complete actual view. No HTTP status, error code, detail or message can manufacture this observation or establish refusal; the private explicit-refusal review path alone parses the strict GET union. A missing/failed query without the previously correlated prepare refusal remains UNKNOWN. A subsequent confirmation is a new logical request. A lost reply or transport uncertainty keeps the original intent/identity and observation path. A stale release is therefore not offered as a retry of permanently stale conditions, and no tombstone, fake cancellation or parallel rejection ledger is introduced.

## 构建认证、作业输入校验和正式发布

本节依据[ADR 0151](adr/0151-postgresql-business-publication-and-memory-work.md)演进；[有限作业契约](job-execution-contract.md)定义冻结输入、精确认证及正式结果成员。Rust Backend 的受理与 Worker 按下列边界交接。

独立构建任务消费精确作者／因子版本、完整类型程序、实现及数值规范，对每个精确参数绑定执行受控的batch/event逐点比较、因果前缀、缺失值、warmup和必要状态恢复认证。创建不可变版本后自动构建默认参数，新参数单独认证。真实Research或手工Backtest准备不重复运行受控案例全集，不以有限样例声明全域证明。

每次作业仍由实际owner核对真实来源权限、精确程序／参数证书、Generation／工件、CH版本／Seal／segment、实际轴／行数／内容、warmup和输出约束。实际数据不满足契约就拒绝；构建就绪不保证任意数据成功。手工准备不创建Research Target或Statistics；信号图不消费未来Target。

原准备Command仍拥有受理、保留Run和冻结意图。有效输入校验及精确构建证书的关系由原Authority持久化到PostgreSQL，不再先发布manifest文件再写引用。普通读取不能伪造producer、完成或Freeze许可。子进程原owner必须正向完成kill/wait/join；未知清理保留原归属并阻止发布。

发布前中断先观察原Command／Run的真实提交与发布；已发布复用，确定未发布且获得新有效Claim才从冻结输入重算。无锁查空、错误码、调用方boolean或自签JSON不能证明未提交。取消终态不发布部分结果；已完成发布不被迟到取消撤销。

### 原准备的推进、确认和取消

下表仅列出现有下一开盘 profile 在认证管道上的操作。外层信封为 `request_id`、`op` 和 `body`。公开请求按[传输契约](architecture/product-transport-contracts.md)转换，接入分钟模型时须将市场一并交给应用层核对。

| 操作 | 请求 | 可观察结果 |
| --- | --- | --- |
| `advance_backtest_preparation` | 原 `preparation_command_id`、完整 `input`。V2 另带原验柱所需的 `market_data_revision_fingerprint`、`bar_semantic`、`start_ns`、`end_ns` | 固定选择、绑定原工作、登记唯一验证代次。并发推进观察已登记状态。 |
| `read_backtest_preparation` | 原 `preparation_command_id`、完整 `input` | 只读返回原准备身份、`state`、`outputs` 和 `preparation_fingerprint`。尚未形成最终指纹时为 null。 |
| `admit_backtest` | 原 `preparation_command_id`、原未来 `command_id`、最终 `preparation_fingerprint` | 按原证明创建唯一排队 Run。重放核对原回执和冻结登记。 |
| `cancel_backtest_preparation` | 原 `preparation_command_id`、原未来 `command_id`、独立 `cancellation_command_id` | 先查已受理 Run。未消费时登记取消。已确认时返回原 Run 回执。八个普通调用位置之外保留一个准备取消位置，超额请求返回 `UNAVAILABLE` 且不落库。 |
| `cancel_backtest` | 原创建命令 `command_id` | 在持有写权的宿主上取消原 Run，执行中须等待实际回收。 |

准备依次保留 `INPUT_SELECTED`、`WORK_BOUND` 和 `VALIDATING`，验证代次绑定第三个修订。验证进程专用用途为 `BACKTEST_PREPARATION_VALIDATION`，不分配 Attempt。父端独立重算，核验原输出、进程状态、EOF 和回收后重锁原准备。验证确定被拒时保留阻断原因。回收不明时不补发验证，不释放工作。

当前进程只使用 `ONLYALPHA_SPOT_PIPE_V2`。验证代次与 `BACKTEST_EXECUTION` 的 Attempt 分别绑定原请求。首次确认须重开原 READY 证据、原工作和实际装配，锁内再查授权后才消费原预约。当前契约下，跨代次的 READY 和已受理 Run 仍归原 Generation。退役声明、探针或组件一律拒绝。新映像不能代为确认、计算或重签。查询原回执和取消继续使用原身份与原授权，无须运行当前探针补件。

签发写入前须再次核对策略、政策、发布原件、来源和原工作持有。确定拒绝时由原生产者把退出凭据与拒绝原因一同保留为 `BLOCKED/VALIDATION_FAILED`，原主体可显式取消。数据库不可达或提交结果不明时，先按原身份查证。监督未决时停止接受新验证，保留原槽。宿主关闭时先释放单写会话，再等待迟到进程和监督任务结束，不以迟到结果补签。

重开历史资格时，按原工作绑定核对留存的执行映像、签发记录和两个市场组件。验证正文保留回调工件清单的原始字节，读取方据此核对原作者修订、原映像的算子目录和已签发的因子证书。切换 Generation 后仍可查验原决定。查验不在当前进程注册或执行历史回调，也不授予新作业执行权。

准备就绪时为 `READY/INPUT_READY`，原事务内经 `RUNNING/CONFIRMING` 到 `READY/CONFIRMED`。最终准备指纹保持不变。受理结果不明时使用原 `observe_run` 与准备读入口核对。取消回执仅代表取消请求。活动验证须经 `CANCEL_REQUESTED` 并核对原代次收尾，已确认回收才可进入 `CANCELLED/OWNER_DRAINED`。提交已确认且预约未消费时，按原生命周期账本精确释放；未绑定不补建。准备与 Run 均不允许换 UUID 来规避未知结果。

取消可能发生在登记验证代次之后、创建子进程之前。只有原监督任务和已提交的启动任务在期限内正常结束，且明确没有创建子进程时，才可用原代次、`validation_failure={"process":null,"reason":"Start"}` 和 `cancellation.exit=null` 证明启动已停止。此时不记录 PID 或进程回收标记。已经创建子进程时必须取得原 PID、实际退出状态、回收与任务结束证据。任务异常、超时、回收未决或仅观察到 PID 消失时，禁止签发、终结取消或释放工作绑定。

## Freeze, Qualification and Promotion

The existing FrozenPlan and publisher derive SourceRevision from the owning verified validation; the new contract binds exact build certification and actual-job input checks, without re-running the controlled certification suite per job. A manual Freeze relation explicitly records its origin and validation reference; it does not fill Research fields with invented values. There is one frozen-revisions store and one Strategy fingerprint formula. Repeated identical semantics may retain distinct valid provenance while preserving the first verified immutable Source representation.

The existing Qualification evaluator gains `MANUAL_STRATEGY_TO_BACKTEST` and `STRATEGY_VALIDATION`. The initial `manual-backtest/1` policy requires `strategy.execution_validation_passed EQ 1`; only the complete owning validation and exact manual Freeze proof can provide that metric. Missing, stale or changed proof yields an error, not a user-supplied value. Manual evidence identifies the validation fingerprint, original preparation UUID and exact Freeze relation. Decision load and source-cut capture re-evaluate the actual original proofs; a Command receipt alone cannot authenticate the evidence.

Promotion records identify manual origin explicitly and target BACKTEST only. A frozen manual precursor is not a new Runtime mode and is not a fictitious Research transition. Existing Research-origin records keep their original bytes and interpretation. Repeated use of an already admitted exact Strategy re-opens the existing qualified admission instead of fabricating another same-stage transition. Any manual attempt to obtain SIM or LIVE admission is rejected.

## Verification boundaries

Correctness checks cover missing or changed graph nodes, mismatched exact revisions/implementations, missing exact build certification/required restore certification, unjoined children, stale source or namespace, publication interruption, original Command recovery, tampered artifacts and DB references, Qualification reevaluation, Promotion origin/target, and cancellation before/after atomic PostgreSQL publication. Immutable Kernel history, UNKNOWN, projection recovery and exact economic results retain their existing tests.

Backend 一期按[一期计划](superpowers/plans/2026-12-09-backend-phase-one.md)验证真实 CLI、HTTP、MCP、Worker、正式发布和恢复。Web 产品场景另按普通用户导航、选择、命令和可见反馈验收，保留并读取原模型配置及两份因子报告。手工策略验证不产生 Research 结果或盈利证明。
