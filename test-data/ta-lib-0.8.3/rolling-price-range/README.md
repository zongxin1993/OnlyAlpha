# MIDPOINT、MIDPRICE、DONCHIAN 官方 Rust 对照

[cases.tsv](cases.tsv) 记录 33 个用例和 6 个参数拒绝。每条输入记录包含指标、周期、请求起点及输入列。MIDPOINT 传入收盘价，其余两项按最高价、最低价传入。周期为 `-` 时传 `Core::INTEGER_DEFAULT`，`值*次数` 展开为重复样本。将 `NaN` 按 IEEE NaN 传入官方接口。

[outputs.tsv](outputs.tsv) 记录 lookback、`beg_idx/count` 和输出列。每个结果同时保留可往返的十进制文本与 binary64 位模式，DONCHIAN 按上轨、中轨、下轨排列。无有效结果时各列记为 `-`。有限输入共 102 个返回位置，含 6 个因官方加法产生舍入的中点位置及 6 个只有官方能输出的超界位置。NaN 探针另外返回 25 个位置，其中 6 个值为 NaN。

## 复现

使用 macOS ARM64 的 Rust 1.99.1，在独立工程锁定 `ta-lib = "=0.8.3"` 和 `ta-lib-dispatch = "=0.1.2"`。发布包记录的源码提交为 `62021c1d14ef5499505af5547384cab509adf3fc`。发布包摘要见[首批参考](../batch-one/README.md)。

创建 `Core::new()`，对每条用例分别调用 `Core::midpoint_lookback`、`Core::midprice_lookback` 或 `Core::donchian_lookback`。有效参数继续调用对应的同名批量入口，结束索引为输入长度减一，输出列缓冲区按输入长度分配，只读取返回的 `count` 个值。用 `{value:.17e}@{bits:016x}` 记录 `value` 和 `value.to_bits()`。拒绝用例记录官方返回的 `BadParam`。

| 工件 | SHA-256 |
| --- | --- |
| 参考工程 Cargo.lock | `1b9b16d85d77ab502dedf9495baa8a05e97192de7c40dc0997a97362f02849ff` |
| [cases.tsv](cases.tsv) | `9c67a4abac1e64a66260b8966e2d815566129af14cc80d4ce2a95e516813492b` |
| [outputs.tsv](outputs.tsv) | `57c4c469900a4c10f9ba485b43d26bbc3ecd4e8b818b839dada576ea2ad56eb4` |

## 仓内验收

[声明式因子单测](../../../crates/calculation/src/tests/rolling_price_range_reference.rs) 绑定实际 JSON 资产，按官方索引对齐并校验原始位模式。最大周期 100000 使用 100002 根输入，从索引 99999 产生首个输出。标量向量、单标的面板、逐事件和恢复后的后缀逐点一致。

常规有限输入可以精确表示为 binary64。其极值与中点的官方输出按十进制精确值比较。两组大数中点另有独立的十进制期望：

- 极值为 `4503599627370496` 与 `4503599627370497` 时，官方先加后除。和值的半 ULP 为 1，除以 2 精确，所以中点差值最多 0.5。仓内的精确中点为 `4503599627370496.5`。
- 极值为 `9999999999999998` 与 `10000000000000000` 时，和值的半 ULP 为 2，所以中点差值最多 1。仓内中点 `9999999999999999` 在 q12 输出范围内。DONCHIAN 上轨超过此范围，下轨仍可精确比较。

窗口中的两根报价均为 `10^16` 时，官方返回该值。仓内 q12 结果的系数需要 29 位，各公开入口拒绝输出。逐事件执行验证拒绝前后的步数与检查点一致。

官方缺值探针保留全轴观测。仓内空值使对应输入列独立重新预热，只有两侧极值同时有效时才输出中点。
