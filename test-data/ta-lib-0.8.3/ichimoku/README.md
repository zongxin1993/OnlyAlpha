# ICHIMOKU 官方 Rust 0.8.3 对照

在 macOS ARM64、Rust 1.99.1 原生运行 `ta-lib = "=0.8.3"`（源码提交 `62021c1d14ef5499505af5547384cab509adf3fc`）与 `ta-lib-dispatch = "=0.1.2"`。生成器按每行的高低价、三个周期和请求起点调用 `Core::ichimoku_lookback`、`Core::ichimoku` 以及 `Core::ichimoku_display_shift`。记录拒绝状态、`beg_idx/count`、图表位移和官方输出的 binary64 位模式。样本和生成器的摘要保留于工作记录。 [TA-Lib ICHIMOKU 说明](https://ta-lib.org/functions/ichimoku.html)

组内按官方顺序输出转换线、基准线、先行带 A、先行带 B。各线在当前计算时点给值，图表位移依次为 0、0、基准周期、基准周期。三参数默认 9、26、52，各自可覆盖为 2–100000，第一条输出需最长周期完整。换序用例覆盖转换或基准周期最长，非零请求按官方区间裁轴。

16 个样本覆盖默认、短轴、请求起点、参数顺序、等周期、6 条非法参数、缺值、最大周期、正式数值拒绝及恢复。有限常规输入为两库同值的整数，极值中点和两线平均只含整数和有限二进制分数，官方值及独立 Decimal 公式的可用输出严格相同。高价缺值时，官方极值中点会继续返回旧窗值，OnlyAlpha 发出空值并按完整连续窗口重建。向量、面板、事件与恢复后缀逐点一致。公开 q12 超界的事件保持原位。

| 工件 | SHA-256 |
| --- | --- |
| `Cargo.lock` | `001b45d87da38eb09b37b4f7cc81a3a9c85bf0d28309e229db780fad791977c2` |
| `src/main.rs` | `67ef5a273553b7949921103bfe145e7c3485280fe8de38ecfa7ae48dbeb77cfe` |
| `cases.tsv` | `42f891e5449edaa513a25f797e6c223c0d4bc68370b647f36bd35117b5c880f9` |
| `outputs.tsv` | `cbb7f414b384c54e02db67bfa2d257f2466e999b3e981fca9822831e2b25b9c4` |
