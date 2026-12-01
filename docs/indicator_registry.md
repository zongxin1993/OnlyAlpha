# 声明式指标与 Calculation 状态

金融指标与其他确定性因子使用同一套 `FactorAsset`／`FactorGroup` 导入和绑定入口，在冻结定义中明确来源、精确参数和算子语义。每个资产输出一个值，多路信号由 `.group.json` 组装。算子注册表归 `crates/operators`，因子编译和向量／事件求值归 `crates/calculation`。[架构决定](adr/0154-declarative-indicator-factors.md) · [因子入口](../crates/calculation/README.md#声明式因子表达式与双模式执行器)

## Rust scoped calculation state and readiness boundary

The Rust `calculation` library owns the cursor and immutable last-result projection through `CalculationState`.
Its explicit outcomes are UNINITIALIZED, WARMING, READY, FAILED, UNAVAILABLE and UNKNOWN; `ready` remains a producer fact.
Failed/uncertain state cannot accept new work without explicit reset or fresh exact restore. Snapshots retain previous
committed outputs for diagnosis, never as proof that a failed/current input succeeded. Records strictly validate the complete
binding, cursor/result relationship, tagged scalar outputs, quality flags, outcome and reason before atomic replacement.

`ReadinessPlan` is a pure instance dependency barrier, not a Factor/Strategy executor. Each evaluation must supply an expected
revision, sample position, event nanoseconds and exact batch input digest for every registered instance. Different timeframes
have separate explicit expectations. A slot that has not received any input uses an explicit null/unobserved position; no event is invented. All-optional nonempty plans are permitted and report degradation without required obligations. Missing, stale, warming, unavailable, failed, UNKNOWN or dependency-blocked required nodes
prevent readiness. An optional dependency still blocks its required consumer; unrelated optional non-readiness is visible as
degradation. Foreign/mixed-generation bindings, duplicate/missing dependencies, cycles and incomplete expectation context fail.
A READY barrier is not Source/Generation admission, complete historical input proof, Research Evidence or execution permission.

The worker Rust adapter consumes this state and owns a schema2 checkpoint bundle pairing native worker schema1 bytes and the
Rust state record under one caller-expected SHA-256. Native algorithm output, cursor and local snapshot relations are validated;
restore installs local state only after exact worker acknowledgment. A cancellation or poisoned process withdraws current
snapshots as UNKNOWN, including before the next request. No old-envelope fallback, official checkpoint participant, durable store
or Runtime activation is introduced. See the [state design](superpowers/specs/2026-10-18-rust-calculation-state-design.md).
