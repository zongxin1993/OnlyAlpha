# MACDFIX 官方 Rust 0.8.3 对照

macOS ARM64、Rust 1.99.1，固定发布包 `ta-lib = "=0.8.3"`（源码版本 `62021c1d14ef5499505af5547384cab509adf3fc`）和 `ta-lib-dispatch = "=0.1.2"`。调用 `Core::macdfix_lookback` 和 `Core::macdfix`。执行 `cargo run --locked --offline -- cases.tsv` 两次，输出逐字节相同。保存有效起点、长度、可往返文本及 binary64 位模式。

快线与慢线在同一根就绪，分别以最近 12 根和 26 根的算术均值初始化。后续递推使用固定增益 0.15 和 0.075。信号线是快慢线之差的 EMA，柱值为两者之差。三列依次为 DIF、DEA 和柱值，首个有效索引为 `25 + signal_period - 1`，图表位移均为零。信号周期默认 9，可覆盖为 1–100000。取 1 时 DIF 与 DEA 相同，柱值为零。

10 组参考覆盖默认周期、自选周期、非零请求锚点、周期 1、最大周期、缺值、平窗、短轴、公开 q12 超界和参数拒绝。普通有限价格均为 1 到 8 的整数，均值种子中的整数和精确可表示。固定版的每级 EMA 为权重和，乘加和系数误差在该幅度内单步小于 8e-15，误差按收缩权重传播。普通轴取 2e-12 绝对界，包含 DIF、DEA、柱计算及半个 q12 单位。最大周期的 DIF 与信号种子在常量段都为精确零，分别以两个非零尾点检查递推及同一误差界。各执行路径另与独立十进制递推的 q12 期望逐点严格比较。

缺值样本保留固定版 NaN 位模式，仓内按连续有效价格恢复。超界样本在向量和面板路径拒绝，事件路径失败原位，可在同一位置提交正常值继续。最大周期跨预热检查序列化恢复。

| 工件 | SHA-256 |
| --- | --- |
| `Cargo.lock` | `21e67ef81f964cf92b3fb5ab69cdd1d6fbfced73873116b0fa9960629243e802` |
| `src/main.rs` | `7d23b43a4aee3716c7e2c79e455d0577d71941064f963d0dcdec3a17721bda23` |
| `cases.tsv` | `ce4390e0a874f9c7a14f9aea5393e503cc7f0c1b119fe37e138a9ea20f4c7f18` |
| `outputs.tsv` | `5646cb6c84ba9153c7fd57bf06df8897bbce5d5e7b67ea908a5993040b4c0fba` |

[TA-Lib MACDFIX 定义](https://ta-lib.org/functions/macdfix.html)
