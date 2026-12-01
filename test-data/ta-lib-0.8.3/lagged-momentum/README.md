# MOM、ROCP、ROCR、ROCR100 官方 Rust 对照

[cases.tsv](cases.tsv) 记录 36 个用例，包含函数名、周期、请求起点和收盘价。周期的 `-` 表示默认值，`值*次数` 表示重复观测，`NaN` 为官方批量入口的缺值探针。[outputs.tsv](outputs.tsv) 记录 72 个输出位置，含 63 个有限值、9 个 NaN，另有 8 个参数拒绝。每条成功记录包含 lookback、`beg_idx/count` 和结果的可往返十进制文本及 binary64 原始位模式。无有效输出时用 `-` 记录空列。

参考由 macOS ARM64、Rust 1.99.1 上的 `ta-lib = "=0.8.3"` 和锁定的 `ta-lib-dispatch 0.1.2` 生成。发布包记录的源码提交为 `62021c1d14ef5499505af5547384cab509adf3fc`。参考锁文件 SHA-256 为 `00e93f872b5aeaeef8c5242ed2fe5ef28397282018d478b3af06a0899683f815`，发布包校验值见[首批对照](../batch-one/README.md)。

复现时将收盘价展开为 `f64`，默认周期使用 `Core::INTEGER_DEFAULT`。创建 `Core::new()`，根据函数分别调用 `mom_lookback`、`rocp_lookback`、`rocr_lookback` 或 `rocr100_lookback`。有效周期继续调用同名批量入口，例如 `core.mom(start, close.len() - 1, &close, period, &mut output)`。输出缓冲区按输入长度分配。用 `{value:.17e}@{:016x}` 记录返回 `count` 前缀和 `value.to_bits()`。拒绝用例记录 `BadParam`。

[库内对照](../../../crates/calculation/src/tests/lagged_momentum_reference.rs) 通过实际 JSON 绑定四个因子并按官方区间对齐。有限输入均为小整数，减法在 binary64 和 q28 中精确。非整数输出的二进制误差小于 `8e-14`。这包含比值绝对值不超过 4 时的除法误差 `2^-51`，以及乘 100 时不超过 `2^-45` 的另一次舍入。q28 的中间误差小于 `2e-26`。用例中的精确比例为二进制可表示的分数或分母为 3 的分数，离最近 q12 舍入中点至少 `10^-12 / 6`，因此可在 q12 量化后精确比较。

缺值用例核对原轴位置。只有当前及滞后端点影响计算，中间缺值继续占一个位置。滞后价为零时，三个比率在当根缺值时仍输出零。官方实际输出的 NaN 在本批映射为工程空值。
