# FRACTAL 官方 Rust 0.8.3 对照

macOS ARM64、Rust 1.99.1，固定发布包 `ta-lib = "=0.8.3"`（源码版本 `62021c1d14ef5499505af5547384cab509adf3fc`）和 `ta-lib-dispatch = "=0.1.2"`。使用 `Core::fractal`、`Core::fractal_lookback`、`Core::fractal_display_shift`。参考执行 `cargo run --locked --offline -- cases.tsv` 两次，输出逐字节相同。官方结果保存起点、长度、图表位移、两个有符号整数信号和失败码。

左右窗口默认各 2 根，分别允许 1–100000。确认根索引为 `t` 时，比对 `t-right_bars` 的枢轴和左、右两窗观测。严格高于两窗全部最高价时高点信号为 100，严格低于两窗全部最低价时低点信号为 100，其余有效点为 0。并列排除。两个信号独立，同一外包线可以同时输出 100。右窗最后一根形成后才在当前轴发出信号，图表位移是 `-right_bars`。

12 组样本包含 4 条参数拒绝、左／右分别最大、默认五烛、两臂不等、非零锚点、短轴、并列、同根双信号及各列缺价。有限可比价格以同值映射。整数信号与官方严格逐点相同，缺相应价格时仓内该列保留空值，直到该窗口重新完整。仓内各执行形态另与独立直接扫描窗口的结果严格相同，验证无前视、公共前缀和检查点复现。

| 工件 | SHA-256 |
| --- | --- |
| `Cargo.lock` | `b84a6c549d53c93ecb91c616fc667acf279d3e1b18a8dd28ac5ad6970889dd2c` |
| `src/main.rs` | `9565d9845d510aea159cce290795051fdf0b1eed73b9df5cf876ee76c2979ad9` |
| `cases.tsv` | `a14644c0d29cbe244e2b0700b385814240e519e0ea55f4a294bc105511e425de` |
| `outputs.tsv` | `b08c71c8e6a4e8328fd6019e780eff863252fb7aed8e42204a40140d339ed692` |

[TA-Lib FRACTAL 定义](https://ta-lib.org/functions/fractal.html)
