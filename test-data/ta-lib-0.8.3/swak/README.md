# SWAK Butterworth 和 Gaussian 官方 Rust 0.8.3 对照

使用 macOS ARM64、Rust 1.99.1 及固定发布包 `ta-lib = "=0.8.3"`（源码版本 `62021c1d14ef5499505af5547384cab509adf3fc`）和 `ta-lib-dispatch = "=0.1.2"`。参考来自 `Core::swak_butter`、`Core::swak_gauss` 和各自的 lookback 调用。两项在 `Core::new()` 的 lookback 均为 0，参数默认 20，允许 2–10000，非零请求也从起点收盘价的稳态初始化。固定版缺值会传播 NaN，OnlyAlpha 在下一段有效输入重新初始化。

固定版使用二阶直接形式。令 β=4.83 sin²(π/N)，α=√(β²+2β)−β，两个相同的一阶极点串联后分母系数为 2(1−α)、−(1−α)²。可复用两次 AdaptiveFilter，输入和种子均传当前级的信号，α 作为常量。Gaussian 的第一级直接输入 close。Butterworth 先计算 FIR [1,2,1]/4，轴起点在每个连续段重复首根。该 FIR 可组合现有算子：令 w=PartialRollingSum(RequireValid(1,$close),2)，m=PartialRollingSum($close,2)/w，u=PartialRollingSum(m,2)/w。前两点依次为 x₀ 与 (x₁+3x₀)/4。第三点起是完整三点对称加权。新增能力仅涉及生成确定性的十进制极点系数，避免把固定版公式整个搬进新指标算子。

实跑了 11 组输入，两种滤波各 9 条成功（含缺值和公开 q12 超界）及 2 条参数拒绝。十进制独立参考用超过 70 位的精度推导增益，并进行两次一阶递推。8 根及更短的普通轴最大差小于 1e-14。周期 10000、4096 根的直接形式与高精度递推最大差约 1.9e-10。

### 对照误差界

普通轴至多 10 根，有效有限输入在 [0,10]。固定版每步的直接形式包括两个融合乘加，Butterworth 另有单位增益的 FIR。按系数变化和直接形式的短误差卷积计局部舍入，再计半个 q12 单位，短轴采用 2e-12 的绝对界。

长轴周期为 10000，输入为 1 到 23 周期重复。精确计算的极点为 ρ=1−α，α≈0.000975947376597307。直接形式的单位脉冲权重为 (j+1)ρ^j，累积放大至多为 α^-2 < 1.06e6。上游系数误差、乘法和两个融合乘加生成的逐步误差在 |值|≤24 时合计小于 3e-14，连同十进制和 q12 量化，使用 4e-8 的绝对界。原始官方输出可逐点验证此前提。仓内各形态另与独立的高精度两级递推量化值严格比较。

周期 2、收盘价为 `[1,50000000000000000]` 时，两条公式的第二点均超出公开 q12 可表示范围。仓内向量和单标的面板均拒绝，事件路径保留上一个检查点，同位置改传正常报价后按原状态推进。

参考工程运行 `cargo run --locked --offline -- cases.tsv`，两次结果逐字节一致。输出按各函数的有效轴保存索引、数量、回读十进制文本、binary64 位模式及拒绝码。

| 工件 | SHA-256 |
| --- | --- |
| `Cargo.lock` | `9022f0cfbb22d9452840716c91ceff0ee8cfff8b1ba13f098427102fe65c5e2e` |
| `src/main.rs` | `a33289e8fdd61ead8413f0df1c2e49c90d8dd3a6b4a63be52decb1c45d5c252d` |
| `cases.tsv` | `a0e530f5cdbeee19cccbe852da4c4d6c81fbe726553060042f96b984983dbab7` |
| `outputs.tsv` | `9f9b786190179a5c5d24d8b550658a6d3b78048c7806195a60b0e4eaf68fa91a` |

- [固定版发布包](https://crates.io/crates/ta-lib/0.8.3)
- [Butterworth 定义](https://ta-lib.org/functions/swak_butter.html)
- [Gaussian 定义](https://ta-lib.org/functions/swak_gauss.html)
