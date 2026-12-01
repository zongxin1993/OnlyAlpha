# ATR 官方 Rust 对照

[cases.tsv](cases.tsv) 记录 8 个用例，输入列依次为最高价、最低价和收盘价。每列按逗号分隔，`数值*次数` 表示连续重复。列中 `-` 周期对应官方默认值。最大周期样本含 100002 根行情。前三列分别展开 `2*100001,3`、`1*100002` 和 `1*100002`。[outputs.tsv](outputs.tsv) 包含 16 个有效输出和 2 个参数拒绝。成功行记录 lookback、`beg_idx`、`count` 及可往返十进制文本与原始 binary64 位模式，空输出列记为 `-`。

参考在 macOS ARM64、Rust 1.99.1 上用 `ta-lib = "=0.8.3"`、锁定的 `ta-lib-dispatch 0.1.2` 和默认 `Core::new()` 生成。发布包源码提交为 `62021c1d14ef5499505af5547384cab509adf3fc`，参考锁文件 SHA-256 为 `00e93f872b5aeaeef8c5242ed2fe5ef28397282018d478b3af06a0899683f815`，发布包校验值见[首批对照](../batch-one/README.md)。生成时展开重复项后将报价解析为 `f64`，将周期解析为整数，默认值使用 `Core::INTEGER_DEFAULT`。给输出缓冲区分配与输入相同的长度，调用 `Core::atr_lookback`、`Core::atr`，以 `{value:.17e}@{:016x}` 记录 `count` 前缀及 `value.to_bits()`。请求起点见用例，终点为序列长度减一。

[库内对照](../../../crates/calculation/src/tests/average_true_range_reference.rs) 绑定实际 [ATR 公式](../../../examples/tb-lib/indicator/atr.json)，按官方 `beg_idx/count` 对齐，并按 q12 半偶量化后精确比较这批用例。默认周期的初始波幅和为 54，接下来的三个真实波幅为 2、4、2，均可精确表示。计算链中的 `f64` 舍入误差小于各输出到最近 q12 中点的距离。周期 2 与周期 1 的普通样本在两个数值域均可精确表示。最大周期的首值为 1，下一值为 `100001/100000`，官方浮点误差远小于半个 q12 单位。微小波幅样本的未量化均值为 `5.45e-13`，与 q12 中点相差 `4.5e-14`，远大于 binary64 表示及运算误差。这使仓内最终输出为 `1e-12`，可区分提前量化 TRANGE 后得到的零值。
