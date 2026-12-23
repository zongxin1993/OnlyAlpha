# ADR 0070: Calculation Contract and Verification Closure

Status: Accepted

Date: 2026-08-13

## 决策

计算定义、图和标量按 [Calculation](../../crates/calculation/README.md) 的正式版本读写。未知字段、缺失、错误类型与不支持的版本均拒绝。数值和字符串保持类型区别。用于持久化的标记不能另立语义身份。

One pure compatibility authority validates data type, nullability, dimensions, semantic type and unit exactly. Implicit numeric
coercion, dimension conversion, unit conversion and missing-value normalization remain unsupported; future conversions require
explicit Calculation nodes.

注册表按类型、精确语义版本和执行能力核对可用性。已有任务继续使用冻结的算子与参数。指标和其他因子统一通过[声明式资产与计算状态](../indicator_registry.md)进入计算。按 [ADR 0152](0152-unified-runtime-dual-kernel-operators-qlib-dag-and-wasm-plugins.md) 与 [ADR 0154](0154-declarative-indicator-factors.md) 核对独立数值、预热、时间戳、重复与乱序、重置、检查点恢复和向量／事件逐点一致性。
