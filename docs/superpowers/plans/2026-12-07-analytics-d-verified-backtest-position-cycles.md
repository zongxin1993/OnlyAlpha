# Analytics D 正式回测仓位周期与收盘点接入

## 目标与范围

把已批准的 D 批次计算接到真实 Callback 回测的**已验证运行事实**。本次申请范围为单标的、单策略簇、单币种、单位乘数的只做多现金现货。交付按已闭合分配仓位周期统计的 Win Rate、Profit Factor、Expectancy、Holding Period，以及明确标注固定步长 RAW Bar 收盘点口径的 MAE、MFE。受控原生 Callback 回放用来验证运行事实到计算入口的组装。正式供应商数据、F1–F3 的真实原件验收、账户级多簇合并、Bar 区间极值、Tick、卖空及反手、SIM/LIVE、产品发布和远端合并保留为独立范围。 [D 批次计算契约](2026-12-06-analytics-trades-excursions.md) · [ADR 0156](../../adr/0156-financial-performance-analytics.md)

工作目录为 `/Volumes/workspace/.codex/worktreee/analytics-planning/OnlyAlpha`，复用 `codex/analytics-foundation` 隔离工作树。F3 本地基线为 `d36a941319e66c155cdffd912f26b93698944188`。GitHub 远端 `master` 已核对为 `09a19b73e687096376fc805c758c8d99268dd533`，该提交已在分支历史内。授权工作区内未发现新增的 F1、F2、F3 真实验收原件及配套回执。D 的受控运行链可独立推进。

## 事实来源与接线决定

| 事实 | 当前能力与接线 |
| --- | --- |
| 成交和归属 | 正常 Callback 有限验证逐条匹配 Broker 原件、成交输入和 Execution 前缀。现行路线在此回放使用 `WorkingState`，普通 Callback 成交一次对应核验过的本委托数量。首期的分次平仓用多个真实委托产生。以经过验证并实际应用的 `FILL`、成交 ID、交易时间及 Runtime 事实顺序为开平仓依据。策略簇、修订、账户、标的、币种和运行输入 pin 来自冻结绑定。 [Callback 有限验证](../../../crates/runtime/src/trading/backtest/finite.rs#L47) · [Callback 成交匹配](../../../crates/runtime/src/trading/backtest/finite.rs#L639) · [成交事实归属](../../adr/0033-committed-execution-fact-as-runtime-local-trade-authority.md) |
| 仓位和费用 | Position 分配账本在零仓开仓、减仓到零以及后来重开时更新周期。采用同一簇的授权分配仓位 Book 身份、数量、剩余成本和 `realized_exact`。Execution 从已应用费项得出收费及回扣，校验关联成交、订单、簇及币种。F 批归因窗口只有两端和窗内费用；D 的周期从经验证的空仓起点跟踪全量成交，统计窗前的开仓和费用仍属该周期。 [Position 周期及毛盈亏](../../../crates/position/src/manager.rs#L488) · [Execution 费用复核](../../../crates/execution/src/reconciliation.rs#L339) · [F 窗口](../../../crates/execution/src/attribution.rs#L93) |
| 持仓期间行情 | `MarketInput` 绑定收盘已完成、RAW 原件和冻结来源。Runtime 已核开盘、成交、对应 Bar、正式收盘估值和外层事件顺序。输入的序号和条数仅证明冻结输入集合，允许实际 Bar 时间有间隔。完整性须另用冻结日历、会话和已声明采样周期核验。 [行情冻结](../../../crates/runtime/src/trading/backtest/inputs.rs#L70) · [回放统一顺序](../../../crates/runtime/src/trading/backtest/finite.rs#L95) · [正式收盘估值](../../../crates/runtime/src/trading/backtest/finite.rs#L729) |

**复用现行 Callback 有限复核。** `verify_playback` 已驱动 `WorkingState` 从同一运行的空仓状态重建、完成 `finish` 及结果比对。增加可选的只读周期证据采集，沿合法 `WorkingStep` 从 Execution 取得同一执行封印下的成交前后分配仓位。只在完整复核成功、已应用 Fee Application 和成交关系经现行完成路径核对后生成不可由调用方构造的运行证据。用一个按需的 Callback 完成入口和读取口供 Backtest Analysis 消费。现行 F 双切点可以独立选择。另一套有限结果验证器虽已持有成交前后状态，但正常 Callback 当前沿 Runtime 复核链。方案在现有链路内采集，完成后生成 D 报告只读使用同一证据。 [Execution 封印](../../../crates/execution/src/working.rs#L14) · [完成时完整前缀和费项](../../../crates/execution/src/working.rs#L378) · [Runtime 完成复核](../../../crates/runtime/src/trading/backtest/finite.rs#L157) · [独立有限结果验证](../../../crates/execution/src/finite_result.rs#L1593)

## 投影与缺证行为

1. **周期。** 统计窗口必须受已验证的样本期覆盖，按最终归零成交的实际纳秒选入 `[start_ns, end_ns)`。稳定键绑定已验证运行、策略簇、标的和 Position Book ID。从首笔 `0 → 正` 到最终 `正 → 0`，保留开平场成交键。部分减仓保留原周期，归零后重开以新 Book 另计，仍有数量的周期保留为未闭合。时间相同用 Runtime 已核验的外层事件序号判先后，禁止用订单终态或提供者各自的序号推断。完整窗口没有闭合样本才可使用 `EmptySample`，无完整运行证明的请求需报告缺证或错配。 [周期结构](../../../crates/analytics/src/position_cycle.rs#L42) · [事件序号核对](../../../crates/runtime/src/trading/backtest/finite.rs#L209)
2. **金额。** 归零取所属 Book 的累计精确毛已实现盈亏，期间变化以同一 Book 的 `realized_exact` 为依据。重开从新 Book 的起始基数算。逐笔累加整个周期已应用的收费与回扣，显式零可使用。Account 的记账舍入、外部资金流和资金费沿各自归属。若单项所需证明不足，保留现有缺证状态；发现确定错归属、重复成交或金额矛盾按归属层现行拒绝规则处理。Backtest Analysis 只转换为现有 D 输入并调用 `analyze_closed_trades`，持有时间始终使用实际首末成交键。 [精确部分平仓](../../../crates/position/src/manager.rs#L529) · [交易统计入口](../../../crates/analytics/src/trade_statistics.rs#L68)
3. **收盘点路径。** 首期只接入固定步长、窗口宽度等于步长、SessionStart 对齐的 RAW 完整 Bar 收盘点。记录核验通过的原 Bar 标识、收盘事件时间和序号、执行前缀及当时分配状态，选取严格位于开平仓事件键之间的点。每一观察采用同簿时点的 `已实现毛盈亏 + 剩余数量 × RAW 收盘价 − 剩余成本`。已有精确十进制工具负责转换与校验，`analyze_excursions` 使用开仓零锚、平仓毛盈亏锚和合格收盘点。报告标明频率、价格口径和数据版本。 [正式收盘估值](../../../crates/runtime/src/trading/backtest/finite.rs#L729) · [MAE、MFE 入口](../../../crates/analytics/src/excursions.rs#L58)
4. **行情同经济口径证明。** Backtest Analysis 的公开分析入口接受装配方注入的只读行情证据读取接口。生产证明由标的所属交易所、发行人或获授权的行情和公司事项归档提供。受信读取器须依据经核验的覆盖凭证确认周期全程的 RAW 收盘价与 Position 成本采用同一经济口径，包括按已验证口径可用的公司事项覆盖或明确无事项。RAW、会话连续或回测未处理公司事项均无法独立提供该证明。独立回执绑定证据来源、不可变修订与原件摘要，并核对已验证的运行、输入 pin、日历指纹、规范标的与币种、RAW 来源与数据版本，以及从开仓至平仓的完整事件键区间（含两个锚点）。报告保留确定的证明引用，重读原修订。回执缺失、不可读或覆盖未证时标明对应的原因，MAE、MFE 返回 `MissingExcursionPath`，已证交易统计和持有时长照常。确定的来源、修订、摘要、标的或区间错配拒绝。受控正例通过同一个公开分析入口注入绑定该合成回放的独立模拟回执，分别验齐证、欠证和错配。 [行情输入约束](../../../crates/runtime/src/trading/backtest/inputs.rs#L70) · [现有只读取证接口参考](../../../crates/backtest-analysis/src/sources.rs#L163)
5. **覆盖与同刻相位。** 从冻结交易日历和允许行情的会话逐日形成收盘点网格。实际观察点仍须按严格的统一事件键落在两个成交之间。预计收盘点按 `(开仓成交纳秒, 平仓成交纳秒]` 枚举，因为当前 Callback 的前一收盘先于同刻下一开盘成交。开仓纳秒的前根收盘在持仓之前；平仓纳秒应先出现的前根收盘在持仓之内，缺该 Bar 时即使没有实际事件序号也须记为缺点。午休、周末和节假日按冻结会话处理。默认复用 `market-data-construction` 的有界取样网格能力，采用一条直接的 workspace 内公开依赖，保持供应商获取在适配方。无法证明固定网格与覆盖、出现缺整日或盘中缺点时保留 `MissingExcursionPath`。错误的 Bar 标识、日历身份和已验证事件关联须拒绝。首期按观察点处理开平仓边界，整根 Bar 的高低和区间裁剪须有另一份范围证明。 [会话映射](../../../crates/domain/src/calendar.rs#L239) · [有界网格](../../../crates/market-data-construction/src/resolution.rs#L453) · [收盘与下一开盘的核验顺序](../../../crates/runtime/src/trading/backtest/finite.rs#L95)

宪章影响为补充可复验的只读消费路径。Runtime 负责冻结运行、统一相位与复核。Execution、Position、Fee 仍提供各自事实，Backtest Analysis 校对作用域与采样覆盖，Analytics 复用现有公式。采用内部 Rust 类型和原有标识校验，运行正文和检查点的正式格式沿用当前契约。

## 实施任务与验收

| 责任和任务 | 独立验收 |
| --- | --- |
| **D1 源投影与交易统计。** 在 Execution 和 Runtime 的现有复核路径提供最小只读证据，Backtest Analysis 按窗口装配 D 样本。 | 受控 Callback 买 `2@100` 收费 `2`，先卖 `1@110` 收费 `1`、回扣 `0.5`，最终卖 `1@95` 收费 `1`，只有一个闭合周期，精确毛盈亏 `5`、净盈亏 `1.5`。再验两个重开的净额 `−0.5`、`0`，胜率 `1/3`、Profit Factor `3`、Expectancy `1/3`。覆盖周期在统计窗前开仓、最终成交恰落右端、仍有余仓、前一 Book 的累计毛额和费项不串入新 Book、重复或错归属成交、明确零费项。同刻先平后开用能合法产生该顺序的归属层用例，原生 Callback 用例验证同纳秒收盘和下一开盘成交。删改完成回放必需的费项证明应被复核拒绝，消费层允许的部分证明走明确缺证分支。通过同一入口对照冻结运行或执行前缀被替换的拒绝行为。 |
| **D2 收盘点和缺证。** Runtime 提供同轨收盘证据，Backtest Analysis 验证行情口径证明、固定采样与持仓态并复用 Analytics 极值。 | 用受控 T+0 现金现货会话，`11:28` 开 `2@100`，`11:29` 收 `95` 得毛盯市 `−10`，同纳秒下一开盘卖 `1@110`，`11:30` 收 `112` 得 `10+12=22`，`13:00` 开盘卖余 `1@95`。通过同一公开入口注入齐证回执，预期 MAE `−10`、MFE `22`、最终毛盈亏 `5`，持有 `92` 分钟。保持样本行情，依次移除、设为不可读及替换口径证明的来源或范围，分别验证欠证、读回失败和确定错配。另用连续会话删去 `11:29–11:30` Bar，重新封装合法回放，保留较早有效持仓收盘点，经下一可用开盘于 `11:30` 归零；缺失的 `11:30` 预期收盘使 MAE、MFE 不可用，交易统计仍按实际成交计算。用齐证回放核对同刻前收盘先于平仓，开仓同刻的前一收盘在持仓前。对照合法午休、缺整交易日、部分持仓变化、Bar 高低及错会话。保留已有消费层独立性用例，有充分毛盈亏与路径证据时，收费／回扣欠证仍可得极值。 |
| **D3 公开入口与验证边界。** 通过原生 Callback 和分析库公开入口回放，更新受影响库 README。 | 回放完成后多次分析得到相同样本、证据与计算值，读取时策略调用计数保持一致。原有完结结果校验及 F 归因用例继续通过。受控 T+0 和受控行情的验证边界写入 README。真实市场路径或其它运行模式建立专门证据后另行验收。 |

NautilusTrader 的 Position snapshotting 用来对照平仓后重开应保存独立周期。LEAN 有将加仓之前的极值算进新份额的复现，用来设计窗口和实际仓位的反例。OnlyAlpha 采用已经批准的分配仓位全周期和收盘点口径。 [NautilusTrader 周期归档](https://github.com/nautechsystems/nautilus_trader/blob/develop/docs/concepts/positions.md#position-snapshotting) · [LEAN 极值归属复现](https://github.com/QuantConnect/Lean/issues/9944)

审批后先做独立计划审查，在现有工作树实施。macOS arm64、仓库固定 Rust 1.99.1，唯一测试命令为 `python3 scripts/unit_tests.py`，新用例按库归属放在 `src/tests/`。同一源码快照和原始日志通过独立代码审查、守卫无缺项后本地提交。若现有执行所有者无法证明完整周期或同经济口径，保留相应不可用状态；超出本计划的事实归属或产品契约变更另行审批。本轮仅调查和规划，未运行工程单测。
