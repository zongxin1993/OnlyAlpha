# 订单参考数据

[订单夹具](domain-inputs.json)保留冻结字节。[夹具核对](../../crates/order/tests/fixtures.rs)使用实际订单快照及费用领域构造器重建契约，逐项比较订单、执行、券商、保证金和多 Cluster 估值所用的输入。零费用只适用于明确给出的受控场景。

[生命周期向量](lifecycle-v1.jsonl)为[订单用例](../../crates/order/tests/lifecycle.rs)提供独立的状态与数值预期。
