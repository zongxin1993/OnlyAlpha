# 金融绩效分析

## 目的与职责

根据已提供的权益观测和同口径周期收益，计算累计收益、CAGR、Sharpe、Sortino、Calmar、Omega 和回撤区间。提供现金流调整后的累计 TWR 和年化 MWR，以及基准比较和历史尾部风险指标。每次计算使用显式输入，结果可独立复算。

## 边界与依赖

Account 和 Strategy Ledger 分别拥有账户和策略权益。Execution 核对运行来源。调用方负责估值、现金流、币种、交易周期及其来源，并负责选择基准及验证其冻结工件、周期切点和收益口径。本库输出派生指标，对资金、订单、仓位和交易授权无所有权。依赖 Domain 的十进制和币种类型，以及 Operators 的有界有理数幂。基础算术沿用工作区锁定的 BigDecimal 和 BigInt。

## 公开接口

- [`analyze_equity`](src/drawdown.rs) 接收按时间及事件序号排序的 `EquityPoint`，返回原始权益的最大回撤和对应区间。原始权益包括出入金影响。若期末未恢复，持续时间截至期末观测，恢复时点和恢复时间为空。正权益路径没有实际回撤时返回零和空区间。
- [`analyze_returns`](src/returns.rs) 接收 `PeriodAxis`、`PeriodReturn` 和 `ReturnSettings`。固定步长按每个区间校验，交易日历周期由调用方验证。收益期须覆盖冻结窗口中每个周期。结果含计算版本、币种、周期频率、预期和实际样本数以及投资收益曲线的回撤。CAGR 按 ACT/365F，Sharpe 用样本标准差，Sortino 用全样本下行均方根。Calmar 采用同窗口的 CAGR 和最大回撤，在输出时才舍入。Omega 使用每期目标收益计算。
- [`equity_change_rate`](src/numeric.rs) 计算期末权益相对基准权益的简单收益，或以高水位作基准计算单点回撤，最终只进行一次八位小数 half-even 舍入。基准非正时返回不可用。
- [`analyze_cash_flows`](src/cash_flows.rs) 接收单币种的起止权益、逐笔有符号外部现金流，以及可选的同一时刻流前流后权益。累计 TWR 在每笔非零流量边界链接子区间。任一非零流量发生时权益归零，TWR 不可用。无流量且期初为正、期末归零可计算为 `−100%`。年化 MWR 按 UTC 日期合并投资者方向现金流，用 ACT/365F 计算；仅在证明唯一根及发布舍入时返回结果。中途估值缺证时仍可计算 MWR，起止估值缺证影响两个指标。
- [`ReturnSeries`](src/returns.rs) 将有序的 `PeriodReturn` 与 `ReturnSeriesMetadata` 一起传给基准、尾部入口。元数据包含调用方声明的序列标识、冻结来源引用、币种、价格收益或含分配总收益，以及费用口径说明。每项文本最多 256 UTF-8 字节，必须非空且首尾无空白。报告保留声明信息和实际消费的周期边界。
- [`analyze_benchmark`](src/benchmark.rs) 接收同一冻结 `PeriodAxis`、策略和基准的 `ReturnSeries`，以及常数周期无风险收益和每年周期数。按每期起止严格配对，要求两组收益币种和价格／总收益口径一致。Beta 与周期 Alpha 分别为超额收益单基准回归的斜率和截距，年化 Alpha 为周期截距乘每年周期数。年化 Information Ratio 为主动收益均值除以其样本标准差，再乘每年周期数的平方根。零基准方差影响回归，零主动收益方差影响 Information Ratio。报告含两边样本数和配对数，缺周期时指标不可用。
- [`analyze_tail_risk`](src/tail_risk.rs) 接收 `PeriodAxis`、被分析的 `ReturnSeries` 和显式置信度 `c`。VaR 为损失经验分布的 `c` 分位数，CVaR 为最差 `1−c` 权重的平均损失。两者对应单周期，损失为正，收益为负。Tail Ratio 为收益上下分位数绝对值之比，用 Type 7 插值。要求 `0.5 < c < 1`、完整周期和至少一个整样本的尾部权重。下侧分位数为零时 Tail Ratio 不可用。

`Metric::Unavailable` 区分空样本、缺少周期、样本不足、零分母、估值缺证、非正资本基数以及 IRR 无根、根不定、未证明唯一和超出范围等情况。`AnalyticsError` 区分输入契约与数值错误。

## 状态与生命周期

计算以输入切片为限，无 I/O，也不保存账本或缓存。周期收益、权益观测或现金流输入的数量上限为 100,000。MWR 单独限制窗口为 36,600 个 UTC 日、4,096 笔非零流量和有界求根预算。新指标的十进制输入最多 28 位且最多 18 位小数，工作财富每步舍入至 28 位有效数，发布时以 half-even 保留至多 18 位小数。兼用于现有 Account 的八位权益变化入口沿用自身的系数与指数界限。

## 使用与验证

已经按期取得简单收益时，先准备冻结的周期边界和每期收益，再调用 `analyze_returns`。增加同一轴上的可比基准序列后可以调用 `analyze_benchmark`。用完整策略序列及显式置信度调用 `analyze_tail_risk`。仅有账户权益观测时调用 `analyze_equity`。以宿主机运行 `python3 scripts/unit_tests.py`，通过本库手算样本和 Account、Execution 的模块单测核对当前结果及正式来源。
