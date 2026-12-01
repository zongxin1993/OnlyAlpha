# SWAK_HP 官方 Rust 0.8.3 对照

以 macOS ARM64、Rust 1.99.1、`ta-lib = "=0.8.3"`（源码版本 `62021c1d14ef5499505af5547384cab509adf3fc`）及 `ta-lib-dispatch = "=0.1.2"` 调用 `Core::swak_hp_lookback` 和 `Core::swak_hp`，两次执行 `cargo run --locked --offline -- cases.tsv` 的输出一致。参考工程同时生成 SWAK_2PHP，用例及结果按名称拆分保存。

单极点高通的增益 α 是 2sin(h)/(cos(h)+sin(h))，h=π/N。固定版使用相同增益的另一种半角等价式。状态递推为 yₜ=(1−α)yₜ₋₁+(1−α/2)(xₜ−xₜ₋₁)，首根从当根收盘价与零状态开始。默认周期 20，合法范围 5–100000，零额外不稳定期在请求起点始发，位移为零。

10 组含默认、非零起点、两个合法周期端点、平窗、首根、缺值、超界和两个非法周期。90 位十进制独立递推并量化到 q12。缺值时固定版延续 NaN，仓内在下一个连续区段重新以零初始化。公开超界验证向量、面板拒绝及事件失败原位；其余用例对照所有模式及序列化恢复。

普通有限样本最长 12、价格绝对值不超过 8。与固定版比较时，对半角增益、价差乘积和融合乘加的每步误差保守取 5e-14，12 步传播再计 q12 半个单位，使用 8e-12 绝对界。最大周期有 1024 根波形，价格和官方输出绝对值小于 24，每步系数和计算误差取 8e-14，按反馈系数小于 1 传播，加量化余量，绝对界 1e-10。

| 工件 | SHA-256 |
| --- | --- |
| `Cargo.lock` | `c8fdd8c5ff94c399cc25b475801535f244a0c703f24046f45e8f04b1a9bfec40` |
| `src/main.rs` | `3e455a5113d364b8de4248f5fc66fed6fe381d0fde0a7cbe63d5122b3fd6f93b` |
| `cases.tsv` | `d12d486932c8ece8fc4f1e63e3f29643d19be6fb3281b20161758c352e4ac686` |
| `outputs.tsv` | `da201e458a2fa3d1d894262c20722404ec98da68ed06f16343d274ecf6781a7e` |
| `expected.tsv` | `5a12dc4a35b3b32bb19a8610cbcb657d20811636764416df174b44f490cc94ee` |

[TA-Lib SWAK_HP 定义](https://ta-lib.org/functions/swak_hp.html)
