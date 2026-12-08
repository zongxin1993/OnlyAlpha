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

[USD-M 示例](src/bin/usdm_perpetual.rs)校验冻结的 Contract 历史样本，使用点式 MARK 与普通资金费原行、冻结市场政策及受信任原生策略，走 `backtest_perpetual` 开多和平多。期末现金的独立期望为 101.867 USDT，仓位和保证金均归零。[冻结夹具](../../test-data/crypto-backtest)

`cargo check --locked -p onlyalpha-backtest-example --bins` 核对示例二进制的接线。相同 USD-M 向量的生产者、市场政策和经济结果，以及现货逐币规则，由仓库库单测验证。

## 组合策略装配

[库目标](src/lib.rs)挂载实际的[每周动量 Rust 作者文件](../strategy/weekly_momentum_top10.rs)，导出 `WEEKLY_MOMENTUM_TOP10` 静态条目。受信任的宿主将它纳入 `NativePortfolioRegistry` 的静态入口表，按冻结定义装载后交给 `PortfolioCallback`，并提供已绑定的投资域、交易日历、因子、经济端口和场所端口。周动量策略与 Runtime 受控回测共用同一份 Rust 实现。

`cargo check --locked -p onlyalpha-backtest-example --lib` 核对作者文件与原生静态登记的编译装配。上述双均线命令运行单标的回测。
