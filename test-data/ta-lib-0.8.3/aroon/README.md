# AROON、AROONOSC 官方 Rust 0.8.3 对照

macOS ARM64、Rust 1.99.1，固定发布包 `ta-lib = "=0.8.3"`（源码版本 `62021c1d14ef5499505af5547384cab509adf3fc`），`ta-lib-dispatch = "=0.1.2"`。调用 `Core::aroon`、`Core::aroonosc` 及相应 lookback。输出保留源轴起点、数量、往返文本和 binary64 位模式。参数默认 14，范围 2–100000。

两条轨道按下轨、上轨顺序发布。设周期为 p，在当前根和过去 p 根中取最近的最低价、最高价，两条轨道各为 100×(p−极值年龄)/p。并列极值选择最近一根。振荡器对两条年龄作差后缩放，最终量化一次。图表位移均为零。

八组输入包括最大周期、两条参数拒绝、短轴、并列极值、非零锚点和高低价各自缺值。官方在缺价时仍可能给出数值，OnlyAlpha 按连续完整窗口重置受影响的列。振荡器在两列同时就绪时出值。缺值其余位置保留官方实际位模式，仓内另有独立的完整窗口期望。正常共同有效点的差异包括 binary64 比例、乘法一次舍入及半个 q12 单位，绝对上界 6e-13。向量、单标的面板、逐事件和序列化恢复后缀与独立十进制结果逐点相等。

固定版参考工程以 `cargo run --locked --offline -- aroon-cases.tsv` 两次运行。完整产物含 T3 调研输出。归档表保留以 `aroon_` 开头的结果行，并补充列标题。两次完整产物逐字节相同。

| 工件 | SHA-256 |
| --- | --- |
| `Cargo.lock` | `f08c102d75bd4211f0df7150f38dc375444ea14b2207e5a0b62dd128b0be87e7` |
| `src/main.rs` | `54e7db5bccf84e7e0cd4f025937a050273d2d894db7b61ff6d7cdab9023c9664` |
| `cases.tsv` | `2fa857077c02a6d5b734bbd0270cac13770290f8d73c677870d0d9538c109ec8` |
| `outputs.tsv` | `93b1c5e2471c8ca09ffa81f5b8fc08761bf679f2f42e1d4c7f21c60376efccae` |

- [AROON 官方定义](https://ta-lib.org/functions/aroon.html)
- [AROONOSC 官方定义](https://ta-lib.org/functions/aroonosc.html)
