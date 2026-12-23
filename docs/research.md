# 因子研究、统计与展示

纯因子研究检验给定信号在指定样本和方法下的表现。它不要求策略修订，不执行策略回调，也不维护交易账户、订单或仓位。研究结果不能直接授予回测或实盘资格。

## 输入与计算

1. 明确研究假设，选择获准的数据来源、确切行情版本、标的范围、样本与预热区间。固定[因子修订](factor.md)、精确参数、评估标签及统计计划。
2. [Runtime](../crates/runtime/README.md) 组织冻结输入和计算。[Calculation](../crates/calculation/README.md) 按向量路径执行因子和标签。研究可以使用未来收益作标签，标签不能回流到因子或交易决策。
3. [研究统计库](../crates/research-statistics/README.md) 根据输入与计划生成报告。截面相关、分层收益、换手和衰减等统计各有适用条件。单标的[时序关联与不确定性](research-time-series-statistics.md)单独解释。明确样本数、缺失、预热、样本外边界和方法，样本不足不能展示为零。参数搜索、调优和优选由外层研究流程负责。

## 结果与复盘

[有限作业](job-execution-contract.md)区分任务、执行尝试、内存候选和[正式发布](postgresql-job-publication.md)。研究报告、计算值、统计与因果证据须属于同一次发布。查询或导出不能触发研究重算。

[Web 工作台](architecture/web-workbench.md#图表与时间语义)按正式结果呈现因子曲线、分布、相关性与分层统计。成交、费用、权益、回撤和基准来自相应[回测结果](backtest_result.md)。临时图表指标只供观察。浏览器不重算正式数值，也不把收益图当作因子统计。

研究候选经核验、冻结和准入后可以进入回测。另有[手工回测路径](manual-backtest-strategy-validation.md)，允许从已发布的确切因子修订准备策略。手工执行验证不产生研究报告。现有入口与待接入服务见[产品传输契约](architecture/product-transport-contracts.md)。
