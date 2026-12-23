# MACD 官方 Rust TA-Lib 0.8.3 参考数据

两条用例各有 60 根波动价格。默认 12/26/9 的第一个有效索引为 33，有 27 个输出位置。部分覆盖快慢周期为 8/21 后仍使用默认信号周期 9，第一个有效索引为 28，有 32 个输出位置。两条用例分别按默认请求和部分覆盖请求走实际 MACD 因子组入口。

另有 7 条用例，覆盖快慢线种子对齐、中间精度、快慢互换、相等周期、信号线种子、预热不足及缺值后重新预热。[Calculation 数值对照](../../../crates/calculation/src/tests/moving_average_convergence_divergence_reference.rs)读取共享输入与独立预期。

## 生成和原始记录

在 macOS 26.6.2 ARM64 上用 Rust `1.99.1 (58cf8f9c3 2026-10-13)`，在已有临时参考工程执行 `cargo run --locked --offline -- <cases.tsv>`。工程依赖 `ta-lib = "=0.8.3"`，复用原 Cargo.lock 和 Rust 生成程序。程序以 `Core::new()` 使用默认兼容模式和零额外不稳定期，并将每段连续有效收盘价按 binary64 传给 `Core::macd(0, 段长 − 1, …)`。上游实现见 [TA-Lib 0.8.3 的 MACD Rust 源码](https://github.com/TA-Lib/ta-lib/blob/62021c1d14ef5499505af5547384cab509adf3fc/ta_codegen/output/rust/library/src/ta_func/macd.rs)。

[输入](cases.tsv) 按用例记录周期、逐列绝对误差限值和收盘价，`_` 表示缺值。[输出](outputs.tsv) 为每段保留原输入起点、段长及上游返回的 `beg_idx` 和 `count`。DIF、DEA、BAR 三列依次记录前 `count` 个结果，每个结果同时保留 `{value:.17e}@{bits:016x}`，空列记录为 `-`。Calculation 单测校验十进制浮点文本与原始位模式一致，以该位模式表示的精确数值作比较，并逐位置核对前导空值和缺口。

| 工件 | SHA-256 |
| --- | --- |
| `ta-lib-0.8.3.crate` | `4da552ae932721218c73cf1124610b0ce3d5f27cc1a62342debd370cd161d922` |
| `ta-lib-dispatch-0.1.2.crate` | `726f5cc1f53b7994288221583f9fb7ca535bae2b349b738a01adc75c3bd9ee41` |
| 参考工程 Cargo.lock | `00e93f872b5aeaeef8c5242ed2fe5ef28397282018d478b3af06a0899683f815` |
| 参考工程生成程序 | `9d706a45ea16ad14382a679b019128260c17ccf8a4267cd9fad5bf32daf5261b` |
| [输入](cases.tsv) | `237481b6b5e6c01bd6b368657155de3aa7b61536cc2d533f9c566d4e15bd3974` |
| [输出](outputs.tsv) | `e93ae4da624aa73e4c3c14524f7bceb814b011e32e59d308af1d9d3c674753f1` |

## 逐列误差限值

两个长样本价格介于 64 和 112 之间，均为 1/8 的整数倍。binary64 能精确表示这些输入以及首次 EMA 种子的求和。以 `α = 2/(n+1)` 和 `β = 1−α` 表示 EMA 系数，参考实现将 `β` 舍入到 binary64 后精确计算 `1−β`。设 `u = 2⁻⁵³`。长样本中价格 EMA 每步的误差按 `βe_prev + 48×2⁻⁵⁴ + α×113u + 2⁻⁴⁷` 上界传播。三个增量分别覆盖系数舍入、价格乘积舍入和 FMA 的末端舍入，乘积项留出系数扰动的余量。用最小 `α = 2/27` 得到单个价格 EMA 的误差小于 `1.5e-13`。快慢 EMA 的 binary64 减法精确，故 DIF 的误差小于 `3e-13`。

DEA 的首个 9 期均值中，累加和的绝对值小于 432，累加及除以 9 的舍入合计小于 `3e-14`。DIF 和 DEA 的绝对值均小于 48。代入信号线的 `α = 0.2`，用 `96×2⁻⁵⁴ + 0.2×49u + 2⁻⁴⁸` 约束单步舍入。种子误差和递推舍入的稳态误差均小于 `6e-14`，以此为信号线自身舍入的共同上界。加上随 DIF 传播的输入误差，DEA 小于 `3.6e-13`。BAR 累加两列误差和最后一次减法的舍入后小于 `6.7e-13`。

OnlyAlpha 的 q28 工作舍入远小于这些误差界。计算两库差值时，各列另计公开 q12 输出最多 `5e-13` 的半偶舍入，DIF、DEA、BAR 的绝对误差限值分别取 `1e-12`、`1e-12` 和 `1.3e-12`。已有短样本沿用原精确判定，先将 binary64 按半偶舍入至 q12，再要求逐点相等。OnlyAlpha 自身各执行模式间也要求逐点精确相等。
