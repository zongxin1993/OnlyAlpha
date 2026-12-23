# 账户现金与收益参考数据

[现金向量](cash-v1.jsonl)由现金守恒独立推导。[账户生命周期用例](../../crates/account/tests/lifecycle.rs)按预留和成交顺序核对现金、剩余预留、费用、已实现盈亏和权益，并检查每笔成交后重建账户的结果。返佣超过买入成本时保留负净费用，仍按成交消耗原预留。

[收益向量](performance-v1.jsonl)给出初始与期末权益、盈亏、费用、外部现金流和收益率的预期，供[收益核算用例](../../crates/account/tests/performance.rs)读取。
