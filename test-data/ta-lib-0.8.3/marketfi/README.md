# MARKETFI 官方 Rust 0.8.3 对照

使用固定发布包 `ta-lib = "=0.8.3"`、`ta-lib-dispatch = "=0.1.2"` 和原生 macOS ARM64 Rust 1.99.1。生成器由输入行读取请求起点、高、低、成交量，以输入尾索引为结束点，调用 `Core::marketfi_lookback` 和 `Core::marketfi`。归档 `beg_idx`、`count`、原始 binary64 位模式和能往返解析的文本。锁文件、生成器和运行记录保留于工作记录。 [TA-Lib MARKETFI 说明](https://ta-lib.org/functions/marketfi.html)

九条用例覆盖 带符号零、正负交易量、反向价差、缺值、非零请求起点、极小成交量、单行和公开数值越界。该指标不需要参数，无预热，零成交量时输出正零。有限输入在两库可同值表示。普通分数样本的整数价差可精确表示，单次除法误差小于 `2^-53`，离最近的半 q12 单位大于 `1e-14`，因此 q12 严格相同。极小量样本以价差 `2^-52` 除以成交量 `2^-104`，精确输出 `2^52`。越界样本的官方值为 `2^54`，OnlyAlpha 的公开结果按数值契约拒绝，失败事件不推进。

缺值探针中，成交量为零时仍输出零。成交量未知，或已知非零成交量缺少高、低价时，官方 NaN 位模式和 OnlyAlpha 空值按位置核对。单标的向量、面板及逐事件输出逐点一致，各恢复点推进至输入末尾。

| 工件 | SHA-256 |
| --- | --- |
| `Cargo.lock` | `df70bdb86ff5729c7c7a0af021517930ae3a9696a41f8cb9bf0bd8094479f46a` |
| `src/main.rs` | `3eabd472f47f03c1a8125b7b4a82b0049b1c199f1be5b83e0a852e2a1ea10b60` |
| `cases.tsv` | `23548a383dffcdabf2db37b30a04bc43fe88424b35347c79a7e503e28075a4ed` |
| `outputs.tsv` | `95b06ce6c54c10601abd50885df80601470f6e42b1972ec849057e29df29a1c7` |
