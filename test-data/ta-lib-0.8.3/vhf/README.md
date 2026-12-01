# VHF 官方 Rust 0.8.3 对照

使用 macOS ARM64、Rust 1.99.1、`ta-lib = "=0.8.3"`（源码版本 `62021c1d14ef5499505af5547384cab509adf3fc`）和 `ta-lib-dispatch = "=0.1.2"`。执行两次 `cargo run --locked --offline -- cases.tsv`，调用 `Core::vhf_lookback` 与 `Core::vhf`，输出逐字节相同。保留有效起点、长度及原始 binary64 位模式。

最近 N 根收盘价取极差，以最近 N 次相邻收盘价的绝对变动和归一化。变动和为零时输出零。两种窗口都包含当前根，变动的基期向前多一根，所以首个可用索引为 N。周期默认 28，允许 2–100000，输出无位移。

9 组包括默认、非零请求起点、跨窗基期、平窗、缺值、短轴、最大周期和两条参数拒绝。有限对照输入均为小整数，变动与窗口和在 binary64 精确，仅除法有不超过半个 ULP 的浮点误差。极差不大于变动和，加上 q12 量化至多半个单位，采用 6e-13 绝对界。缺值样本在固定版的无效窗口返回零，仓内保留空值，等连续完整窗口后恢复。向量、面板、逐事件及检查点恢复另与独立十进制期望严格逐点比较。

| 工件 | SHA-256 |
| --- | --- |
| `Cargo.lock` | `21e67ef81f964cf92b3fb5ab69cdd1d6fbfced73873116b0fa9960629243e802` |
| `src/main.rs` | `84112a9ddef95b05c30ed832bad458f274595483dcbb58e11ab1db6af59e46dd` |
| `cases.tsv` | `3dad545d5619fd95060ea6e30358a478e508a02207c63877db260b76d9b8402c` |
| `outputs.tsv` | `b68330363c8e2894ccc7093dc443da6d260b235c1f5d2909e36c5c4c18b04448` |

[TA-Lib VHF 定义](https://ta-lib.org/functions/vhf.html)
