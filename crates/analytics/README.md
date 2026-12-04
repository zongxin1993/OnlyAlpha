# 金融绩效分析

## 目的与职责

根据已提供的权益观测和同口径周期收益，计算累计收益、CAGR、Sharpe、Sortino、Calmar、Omega 和回撤区间。每次计算使用显式输入，结果可独立复算。

## 边界与依赖

Account 和 Strategy Ledger 分别拥有账户和策略权益。Execution 核对运行来源。调用方负责估值、现金流、币种、交易周期及其来源。本库输出派生指标，对资金、订单、仓位和交易授权无所有权。依赖 Domain 的十进制和币种类型，以及 Operators 的有界有理数幂；基础算术沿用工作区锁定的 BigDecimal 和 BigInt。

## 公开接口

- [`analyze_equity`](src/drawdown.rs) 接收按时间及事件序号排序的 `EquityPoint`，返回原始权益的最大回撤和对应区间。原始权益包括出入金影响。若期末未恢复，持续时间截至期末观测，恢复时点和恢复时间为空。正权益路径没有实际回撤时返回零和空区间。
- [`analyze_returns`](src/returns.rs) 接收 `PeriodAxis`、`PeriodReturn` 和 `ReturnSettings`。固定步长按每个区间校验，交易日历周期由调用方验证。收益期须覆盖冻结窗口中每个周期。结果含计算版本、币种、周期频率、预期和实际样本数以及投资收益曲线的回撤。CAGR 按 ACT/365F，Sharpe 用样本标准差，Sortino 用全样本下行均方根。Calmar 采用同窗口的 CAGR 和最大回撤，在输出时才舍入。Omega 使用每期目标收益计算。
- [`equity_change_rate`](src/numeric.rs) 计算期末权益相对基准权益的简单收益，或以高水位作基准计算单点回撤，最终只进行一次八位小数 half-even 舍入。基准非正时返回不可用。

`Metric::Unavailable` 区分空样本、缺少周期、样本不足、零分母和未形成正权益基准。`AnalyticsError` 区分输入契约错误与运算超限或无法证明舍入结果。

## 状态与生命周期

计算以输入切片为限，无 I/O，也不保存账本或缓存。周期收益或权益观测的数量上限为 100,000。新指标的十进制输入最多 28 位且最多 18 位小数，工作财富每步舍入至 28 位有效数，中间值指数限在 `[-96, 96]`，发布时以 half-even 保留至多 18 位小数。兼用于现有 Account 的八位权益变化入口沿用自身的系数与指数界限。

## 使用与验证

已经按期取得简单收益时，先准备冻结的周期边界和每期收益，再调用 `analyze_returns`。仅有账户权益观测时调用 `analyze_equity`。以宿主机运行 `python3 scripts/unit_tests.py`，通过本库手算样本和 Account、Execution 的模块单测核对当前结果及正式来源。
