# BTCUSDT 双均线回测

[示例入口](src/main.rs) 依次装配虚拟券商、Binance 官方行情、Crypto 现货规则、冻结双均线策略，再执行回测并读取结果。样本是 2024-01-01 UTC 00:20 至 02:00，开盘时间左闭右开。前 20 根 1 分钟 Bar 用于预热。初始资金为 10,000 USDT，目标持仓为 0.01 BTC。下一根 Bar 按开盘价模拟整单成交，成交额的 0.1% 记为模拟场所费用。券商佣金为零。

## 准备输入

下载 Binance 的 [BTCUSDT 2024 年 1 月 1 分钟归档](https://data.binance.vision/data/spot/monthly/klines/BTCUSDT/1m/BTCUSDT-1m-2024-01.zip)。把原始 ZIP 和解出的 CSV 分别放在仓库外的独立目录。解压前用 `shasum -a 256` 核对 ZIP 摘要。示例使用仓库的[归档校验清单](../../test-data/binance/public_archive_certification/source-manifest.json)中的 CSV 摘要、起点和行数校验整份 CSV。

| 文件 | SHA-256 |
| --- | --- |
| `BTCUSDT-1m-2024-01.zip` | `40b78258091a468f8756843f207f5913eafc1d6e756c40a78711320d93fa5e75` |
| `BTCUSDT-1m-2024-01.csv` | `acdcd5dee054732c93d60094c4be319447661dd5cc341fd206a6d9f87eb48c21` |

将 Binance [BTCUSDT exchangeInfo 响应](https://data-api.binance.vision/api/v3/exchangeInfo?symbols=%5B%22BTCUSDT%22%5D) 原样保存到仓库外，记录成功收到响应的 UTC 时刻。规则快照按这个采集时刻绑定，作为 `MODEL_NEXT_OPEN` 历史模拟的假设。历史时点的规则与场所是否会接受订单需要独立证据。

## 执行

在仓库根目录构建 Cargo 包 `onlyalpha-market-crypto-component`。使用固定 Rust 1.99.1 的 `wasm32-unknown-unknown` 目标和 `wasm-tools 1.263.0` 的 `component new` 将 core Wasm 封装成组件。安装期望摘要取自已确认来源的组件。回测执行时校验实际文件 SHA-256、声明和 `onlyalpha:provider/market-provider@1.0.0` 的零导入类型。

```bash
cargo build --locked --release --target wasm32-unknown-unknown -p onlyalpha-market-crypto-component
wasm-tools component new --debug-names=false target/wasm32-unknown-unknown/release/onlyalpha_market_crypto_component.wasm -o /path/to/market-crypto.wasm
wasm-tools component wit /path/to/market-crypto.wasm
cargo run --locked -p onlyalpha-backtest-example -- /path/to/BTCUSDT-1m-2024-01.csv /path/to/exchangeInfo.json 2026-11-30T04:26:09Z /path/to/market-crypto.wasm <已确认的组件SHA-256>
```

示例宿主为本地可执行文件安装一个静态双均线入口，以冻结定义的内容指纹作为本地策略修订。回测执行绑定保留现货规则快照、实际组件摘要及组件燃料上限。示例输出首笔成交、成交笔数、期末现金、策略资金簇权益和累计费用。使用同一可执行文件、实际组件、两个原件和采集时间可离线重跑，并比较绑定和结果。

[离线回放专项](tests/wasm_replay.rs)调用本例的实际可执行文件，并比较重复运行的成交、费用和资金结果。

专项通过 `ONLYALPHA_BACKTEST_MARKET_SHA256` 读取已确认的 Crypto 组件摘要，另通过 `ONLYALPHA_BACKTEST_RULES_SHA256` 读取规则原件摘要。两个值均由装配方从本次冻结的输入清单提供。

## 报价币现货与 USD-M 永续离线示例

在仓库根目录分别运行两个固定样本。包默认目标仍是上面的 BTCUSDT 双均线。

```bash
cargo run --locked -p onlyalpha-backtest-example --bin spot_quote_budget
cargo run --locked -p onlyalpha-backtest-example --bin usdm_perpetual
```

[现货示例](src/bin/spot_quote_budget.rs)通过 `StrategyPort` 提交报价币金额上限，展示本金与手续费预算预留、已成交资产和终态退冻。虚拟场所的成交原件费用为空，手续费预算未使用的余额随终态释放。实际各币种费用走库内原始回报回归。

[USD-M 示例](src/bin/usdm_perpetual.rs)校验冻结的 Contract 历史样本，通过 Binance 插件读回 MARK／INDEX 原页，并将冻结清单与 Contract 捕获摘要绑定到回测输入。MARK／INDEX 由 Binance WASM 组件访问本地受控 TLS 服务，经正式 `FileHistoryRecorder` 写入。清单保存此次采集的三份组件摘要、目录摘要、完整路由和有序页回执。受控 UTC 时钟在 07:58:00 闭合行情窗口，于 07:58:00.000001 发起请求，待本地 TLS 响应完成后记录接收时刻 07:58:01。示例使用该页证据确定参考价可见时刻，首笔下单决策在 07:59。 [冻结清单](../../test-data/crypto-backtest/usdm-reference-history/manifest.json)

示例保留资金费原行及其独立配对 MARK，通过 `backtest_perpetual` 开多和平多，核对两笔成交、一次资金费、0.121 USDT 手续费和 101.867 USDT 期末现金。期末仓位、占用和预留保证金归零。

现有本地 TLS 专项每次都会读回生产记录器写入的样本，并对照固定参考行。需要刷新冻结夹具时，为同一专项设置 `ONLYALPHA_USDM_REPLAY_FIXTURE_OUTPUT`，指向宿主临时目录中尚未创建的绝对路径。专项将原页、清单和参考行写入该路径，供复核后冻结。 [TLS 专项](../../plugs/onlyalpha-data-source-binance/tests/support/wasm_history.rs)

`cargo check --locked -p onlyalpha-backtest-example --bins` 核对示例二进制的接线。相同 USD-M 向量的生产者、市场政策和经济结果，以及现货逐币规则，由仓库库单测验证。

### Binance USD-M 官方归档回测

按[冻结清单](../../test-data/crypto-backtest/usdm-official-archive.json)取得 2026-09-01 BTCUSDT 的 Contract、MARK、INDEX 三份 1m 日包和对应的 `.CHECKSUM`。对照清单确认 ZIP 与校验文件的 SHA-256，再使用 `unzip -p` 按原字节解出各包唯一的 `BTCUSDT-1m-2026-09-01.csv`，放入同一目录，依次命名为 `contract.csv`、`mark.csv`、`index.csv`。保留原 ZIP 和校验文件供复核。示例读取 CSV，并按清单中的独立预期摘要和整日时间网格重新核验。

```bash
cargo run --locked --offline -p onlyalpha-backtest-example --bin usdm_perpetual -- --archive-dir target/usdm-official-archive
```

回放窗口按开盘时刻左闭右开，为 `07:54–07:59 UTC`。Contract 在 K 线闭合时进入模拟时钟，MARK／INDEX 在闭合后一秒可见。策略以已经可见的 Contract 收盘价计算开多和只减仓限价，模拟券商检查下一根闭合 K 线是否触价。MARK 参与估值，INDEX 作为冻结来源证据进入 Run 绑定。示例执行两次，并核对 Run、成交及账本完全一致。窗口止于模拟资金费边界之前，使用固定的模拟手续费、杠杆和保证金参数。官方日包是事后归档，模拟可见时刻只适用于本回测。 [实施方案](../../docs/superpowers/plans/2026-12-09-binance-usdm-archive-backtest.md)

### Binance USD-M 单次资金费模拟

用 `--funding-sim-archive-dir` 指向一次留存采集的根目录。目录应包含 `spot`、`contract`、`mark`、`index` 各自的校验文件、ZIP、解压 CSV 和取回记录，以及 `tardis-target` 的 gzip 响应、解码原行和取回记录。

```bash
cargo run --locked --offline -p onlyalpha-backtest-example --bin usdm_perpetual -- --funding-sim-archive-dir target/binance-replay-funding-2026-12-01/acquisition-20261209T063849.853990Z
```

例程校验 2026-12-01 同日归档，并使用 Tardis 原行中的标记价和费率回放 08:00 UTC 的单次结算。结算配对按模拟时钟于 08:00:20 可见，08:00:21 推进后入账。Tardis 的实际采集时间为 08:05:00.0209327 UTC。独立对账预期为 0.002 BTC 多仓扣款 0.01150301 USDT，并检查重复推进与错误输入。[冻结模拟规则](../../test-data/crypto-backtest/usdm-funding-sim-rules-v1.json) · [运行配置](../../test-data/crypto-backtest/usdm-funding-sim-configuration-v1.json)

市场和账户模拟规则覆盖 `[07:54:00, 08:01:00) UTC`，费表日序从此模拟交易日开始。高保真历史回放仍需证明当时实际生效的交易所规则和数据的实际可见时间。

## 组合策略装配

[库目标](src/lib.rs)挂载实际的[每周动量 Rust 作者文件](../strategy/weekly_momentum_top10.rs)，导出 `WEEKLY_MOMENTUM_TOP10` 静态条目。受信任的宿主将它纳入 `NativePortfolioRegistry` 的静态入口表，按冻结定义装载后交给 `PortfolioCallback`，并提供已绑定的投资域、交易日历、因子、经济端口和场所端口。周动量策略与 Runtime 受控回测共用同一份 Rust 实现。

`cargo check --locked -p onlyalpha-backtest-example --lib` 核对作者文件与原生静态登记的编译装配。上述双均线命令运行单标的回测。
