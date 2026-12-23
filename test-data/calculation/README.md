# 计算契约参考数据

[定义与参数用例](../../crates/calculation/tests/contracts.rs)读取 [definitions-v1.jsonl](definitions-v1.jsonl) 和 [parameters-v1.jsonl](parameters-v1.jsonl)。定义记录按类型标记和规范数值文本编码，对键排序后的 UTF-8 字节独立计算 SHA-256。[状态用例](../../crates/calculation/tests/state.rs)读取 [state-v1.jsonl](state-v1.jsonl)。

[产品读取用例](../../crates/calculation/tests/product_readers.rs)用 [product-readers-v1.jsonl](product-readers-v1.jsonl) 核对 Definition2 与 Graph1 的原始输入、规范记录、语义载荷和指纹。保留 Decimal 小数位、尾零和带符号的零。Definition2 的指纹按原载荷计算，不能用内部 Definition3 的归一化结果替换。图别名只用于展示。读取成功不表示实现已具备执行或冻结资格。
