# 行情投递参考数据

[路由向量](routing-v1.jsonl)按 `PRIMARY_ONLY` 规则指定订阅标识、周期、主序列、行情 Bar 操作与预期 Cluster 标识。同一时刻属于不同 Cluster 的事件分别投递，不能被全局游标误去重。

[投递用例](../../crates/market-data/tests/delivery_conformance.rs)通过实际状态与投递组件核对路由结果，并在新实例中恢复检查点重放。预期 Cluster 由输入规则独立给出。
