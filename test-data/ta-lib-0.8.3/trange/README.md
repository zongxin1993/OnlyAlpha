# TRANGE 官方 Rust 对照

[cases.tsv](cases.tsv) 记录六个用例，输入列按最高价、最低价、收盘价排列，包含请求起点及原始十进制报价。[outputs.tsv](outputs.tsv) 记录 16 个有效输出，列顺序为用例、lookback、`beg_idx`、`count` 及输出。每个值记录可往返十进制文本和原始 binary64 位模式。短序列输出数为零时用 `-` 表示空列。

参考在 macOS ARM64、Rust 1.99.1 上用 `ta-lib = "=0.8.3"` 和锁定的 `ta-lib-dispatch 0.1.2` 生成。官方发布包记录的源码提交为 `62021c1d14ef5499505af5547384cab509adf3fc`。参考工程锁文件的 SHA-256 为 `00e93f872b5aeaeef8c5242ed2fe5ef28397282018d478b3af06a0899683f815`，发布包校验值见[首批对照说明](../batch-one/README.md)。

复现时把输入文本解析为 `f64`，令 `start` 为用例起点，`end` 为序列长度减一。即使只有一根，也按输入长度分配输出缓冲区。生成器使用下列官方入口，并以 `{value:.17e}@{:016x}` 记录有效区间内的十进制和 `value.to_bits()`。

```rust
let core = ta_lib::Core::new();
let lookback = core.trange_lookback().unwrap();
let mut output = vec![f64::NAN; high.len()];
let range = core
    .trange(start, end, &high, &low, &close, &mut output)
    .unwrap();
let values = &output[..range.count];
```

OnlyAlpha 的[库内对照](../../../crates/calculation/src/tests/true_range_reference.rs) 读取 [TRANGE 公式](../../../examples/tb-lib/indicator/trange.json)，按 `beg_idx/count` 对齐。可精确表示的样本按 q12 比较。大价格偏移用例同时验证实际 binary64 报价的精确十进制表示和原始报价。后者的输入转换误差最多为两个半 ULP，合计 `2^-13`。该样本在两种工作算术中做减法均为精确，并为两边最终的 q12 量化各计半个量化单位。仓内可空值场景使用独立预期，并对向量、事件、前缀和检查点恢复逐点精确比较。
