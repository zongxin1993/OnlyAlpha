# ADR 0156：共享金融绩效计算

- Status: Accepted
- Date: 2026-12-04

## 背景

Account 从所属日志生成账户绩效，Execution 将其绑定到已验证的运行来源。部分收益和回撤公式可供多个库复用。ADR 0023 中的 Analytics 负责从正式 Backtest Result 生成分析，ADR 0034 定义账户和策略绩效各自采用的正式来源。

## 决策

新增 [`onlyalpha-analytics`](../../crates/analytics/README.md) 提供确定性的金融绩效计算。库使用类型化数据，校验计算输入与口径，返回可复算的派生指标。账户、策略和运行来源仍由 Account、Strategy Ledger 和 Execution 各自负责。Analytics 无运行生命周期、持久化、订单或资金权限。

Account 通过该库计算简单收益和原始权益回撤，继续校验并封装正式结果。Execution 沿现有 Account 入口消费绩效。ADR 0023 所述 Result 消费层可以复用共享公式，继续只读正式 Result。运行阶段通过 Account 复用公式时，依赖只指向本 ADR 的计算库。账户与策略绩效的来源仍按 [ADR 0034](0034-fixed-capital-multi-cluster-performance-authority.md) 绑定。

原始权益与投资收益曲线分别使用明确的计算入口。外部出入金保留在原始权益路径中。投资收益及年化统计使用已对齐的完整周期收益，纳入计算的区间、频率和数值口径随结果可核对。现金流调整收益需要另行定义经验证的输入及接入方式。
