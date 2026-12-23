# 交易执行参考数据

本目录的受控输入用于核对交易语义。实际行情、账户和部署状态须另行取证。

| 输入 | 核对内容 |
| --- | --- |
| [订单与费用](domain-inputs.json) | [订单夹具用例](../../crates/order/tests/fixtures.rs)从请求、订单快照和费用契约核对冻结字节。 |
| [成交核算](economics-v1.json) | 非零累计费用下的现金与成本。 |
| [分批平仓](partial-close-v1.json) | 400 单位分两次平仓的数量、成本、现金、已实现盈亏与增量费用。 |
| [线性永续](linear-perpetual.json) | 线性永续合约的受控交易输入。 |
| [对账](reconciliation-v1.jsonl) | 初始状态、成交、浮盈浮亏、平仓盈亏和多 Cluster 舍入差异，见[对账用例](../../crates/execution/tests/reconciliation.rs)。 |
| [回测结果](backtest-result-v1.jsonl) | 无交易的单个和多个 Cluster、零本金、部分成交后撤单的计数、权益及收益率，见[结果用例](../../crates/execution/tests/backtest_result.rs)。 |
