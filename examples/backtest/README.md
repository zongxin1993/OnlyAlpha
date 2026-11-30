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

从仓库根目录运行，将三个参数替换为解压后的 CSV、原始规则响应的实际路径，以及对应的 UTC 采集时间。

```bash
cargo run --locked -p onlyalpha-backtest-example -- /path/to/BTCUSDT-1m-2024-01.csv /path/to/exchangeInfo.json 2026-11-30T04:26:09Z
```

示例宿主为本地可执行文件安装一个静态双均线入口，以冻结定义的内容指纹作为本地策略修订。示例输出成交笔数、期末现金、策略资金簇权益和累计费用，以及运行绑定与执行绑定。使用相同的可执行文件、两个原始输入和采集时间可离线重跑，并比较输出中的绑定与结果。
