# BOP 和 IBS 官方 Rust 对照

[cases.tsv](cases.tsv) 记录 12 个用例。BOP 的输入列按开、高、低、收排列，IBS 按高、低、收排列。两项均无参数。`NaN` 表示送入官方批量入口的缺值探针。[outputs.tsv](outputs.tsv) 记录 lookback、`beg_idx`、`count` 和每个结果的文本与 binary64 原始位模式，共 36 个输出位置，其中 28 个有限值、8 个 NaN。

参考由 macOS ARM64、Rust 1.99.1 上的 `ta-lib = "=0.8.3"` 与锁定的 `ta-lib-dispatch 0.1.2` 生成，发布包的 VCS 提交为 `62021c1d14ef5499505af5547384cab509adf3fc`。参考工程锁文件 SHA-256 为 `00e93f872b5aeaeef8c5242ed2fe5ef28397282018d478b3af06a0899683f815`，发布包的校验值见[首批对照](../batch-one/README.md)。

复现时，将各输入列解析为 `f64`，给输出缓冲区分配与输入列相同的长度。用 `Core::new()`，对 BOP 调用 `bop_lookback()` 和 `bop(start, end, &open, &high, &low, &close, &mut output)`，对 IBS 调用 `ibs_lookback()` 和 `ibs(start, end, &high, &low, &close, &mut output)`。请求起点见用例，终点为列长减一。记录返回区间，按 `{value:.17e}@{:016x}` 保存缓冲区前 `count` 个元素及其 `value.to_bits()`。

[库内测试](../../../crates/calculation/src/tests/bar_strength_reference.rs) 绑定 [BOP](../../../examples/tb-lib/indicator/bop.json) 与 [IBS](../../../examples/tb-lib/indicator/ibs.json)。对照按 `beg_idx/count` 对齐。常规用例的有限输入在两边数值相同，分子与分母的减法均可精确表示。精确比值直接按 q12 比较。对于 `1/3` 和 `2/3`，binary64 除法误差至多为 `2^-54`，q28 的误差至多为 `5e-29`，都小于精确值距最近 q12 中点的 `1/6 × 10^-12`。这批缺值探针的官方 NaN 位置对应仓内空值。高低价有效且区间非正时，分子字段的逐行缺值仍保留官方常量。

两条 `quote_collision` 用例单列输入表示差异。在 `10^12` 附近，binary64 的间距为 `2^-13`，`0.00001` 的价差小于半个间距。官方看到相等的报价，结果为 BOP 0、IBS 0.5。工程用转换得到的同值报价与官方对照，同时以原始 Decimal 报价验证两项均为 1。原始报价的输出单独断言，不计为官方一致样本。
