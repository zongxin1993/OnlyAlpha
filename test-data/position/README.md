# 持仓与估值参考数据

[持仓用例](../../crates/position/tests/lifecycle.rs)读取[生命周期向量](lifecycle-v1.jsonl)，按既定操作及独立预期核对持仓状态。

[合并估值向量](valuation-v1.jsonl)保留精确成本尾差和 `HALF_EVEN` 中点舍入。盈亏按精确成本核对，不能用舍入后的平均成本替换。[零费用订单契约](valuation-order-contract.json)由[订单夹具用例](../../crates/order/tests/fixtures.rs)从订单快照和费用类型逐字段复核。
