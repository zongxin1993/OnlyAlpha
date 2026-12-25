# BTCUSDT 双均线回测

[示例入口](src/main.rs) 依次装配虚拟券商、Binance 官方行情、Crypto 现货规则、冻结双均线策略，再执行回测并读取结果。样本是 2024-01-01 UTC 00:20 至 02:00，开盘时间左闭右开。前 20 根 1 分钟 Bar 用于预热。初始资金为 10,000 USDT，目标持仓为 0.01 BTC。下一根 Bar 按开盘价模拟整单成交，成交额的 0.1% 记为模拟场所费用。券商佣金为零。

## 准备输入

下载 Binance 的 [BTCUSDT 2024 年 1 月 1 分钟归档](https://data.binance.vision/data/spot/monthly/klines/BTCUSDT/1m/BTCUSDT-1m-2024-01.zip)。把原始 ZIP 和解出的 CSV 分别放在仓库外的独立目录。解压前用 `shasum -a 256` 核对 ZIP 摘要。示例使用仓库的[归档校验清单](../../test-data/binance/public_archive_certification/source-manifest.json)中的 CSV 摘要、起点和行数校验整份 CSV。

| 文件 | SHA-256 |
| --- | --- |
| `BTCUSDT-1m-2024-01.zip` | `40b78258091a468f8756843f207f5913eafc1d6e756c40a78711320d93fa5e75` |
| `BTCUSDT-1m-2024-01.csv` | `acdcd5dee054732c93d60094c4be319447661dd5cc341fd206a6d9f87eb48c21` |

整日样本使用[工程内冻结的单标的响应](../../test-data/crypto-backtest/binance-2026-12-01/spot/exchangeInfo.json)及其[采集时标](../../docs/audits/spot_next_open_2026_12_01_linux_rules.md#官方样本)。另行采集时，将 Binance [BTCUSDT exchangeInfo 响应](https://data-api.binance.vision/api/v3/exchangeInfo?symbols=%5B%22BTCUSDT%22%5D) 原样单独保存，记录成功收到响应的 UTC 时刻。规则快照按采集时刻绑定，作为 `MODEL_NEXT_OPEN` 历史模拟的假设。历史时点的规则与场所是否会接受订单需要独立证据。

## 执行

以下命令说明示例用法。Backend 验收在[独立 Linux 容器](../../docs/adr/0159-linux-container-deployment-and-verification.md)中使用冻结只读源码、已核准的工具与独立输出。Mac 快测不代替正式工件证明。

在仓库根目录构建 Cargo 包 `onlyalpha-market-crypto-component`。使用固定 Rust 1.99.1 的 `wasm32-unknown-unknown` 目标和 `wasm-tools 1.263.0` 的 `component new` 将 core Wasm 封装成组件。安装期望摘要取自已确认来源的组件。回测执行时校验实际文件 SHA-256、声明和 `onlyalpha:provider/market-provider@1.0.0` 的零导入类型。

```bash
cargo build --locked --release --target wasm32-unknown-unknown -p onlyalpha-market-crypto-component
wasm-tools component new --debug-names=false target/wasm32-unknown-unknown/release/onlyalpha_market_crypto_component.wasm -o /path/to/market-crypto.wasm
wasm-tools component wit /path/to/market-crypto.wasm
cargo run --locked -p onlyalpha-backtest-example -- /path/to/BTCUSDT-1m-2024-01.csv /path/to/exchangeInfo.json 2026-11-30T04:26:09Z /path/to/market-crypto.wasm <已确认的组件SHA-256>
```

示例宿主为本地可执行文件安装一个静态双均线入口，以冻结定义的内容指纹作为本地策略修订。[示例装配](src/market.rs)提供安装声明、16 个句柄、每次调用 50,000,000 fuel、规则原件与来源、日历和场所标识。[SpotMarket](../../crates/wasm-host/src/spot_market.rs) 核对安装与快照，使用本次回测配置和模拟费率生成策略执行所需的市场政策，并复核费用。回测执行绑定保留现货规则快照、实际组件摘要及组件燃料上限。示例输出首笔成交、成交笔数、期末现金、策略资金簇权益和累计费用。使用同一可执行文件、实际组件、两个原件和采集时间可离线重跑，并比较绑定和结果。

## 离线回放专项

在仓库根目录运行 `python3 scripts/issue_tests.py --area backtest-example`。入口核对原件与组件后，为 `wasm_replay` 启用 `wasm-test`。[回放用例](tests/wasm_replay.rs)先核对错误的组件摘要会被拒绝，再用相同原件调用两次示例可执行文件，核对成交、费用、现金、权益与重复输出。

| 环境变量 | 用途 |
| --- | --- |
| `ONLYALPHA_BACKTEST_INPUT_DIR` | 存放原始 `BTCUSDT-1m-2024-01.csv`、`exchangeInfo.json` 和以 UTC 时间文本记录采集时刻的 `exchangeInfo.at` |
| `ONLYALPHA_WASM_CORE_DIR` | 存放上述构建生成的 `onlyalpha_market_crypto_component.wasm` |
| `ONLYALPHA_BACKTEST_RULES_SHA256` | 规则响应原件的 SHA-256 |
| `ONLYALPHA_BACKTEST_MARKET_SHA256` | 封装后的 Crypto 组件的 SHA-256，与 core Wasm 的摘要不同 |

两个摘要均由装配方从本次冻结的输入清单独立提供，使用 64 位小写十六进制。入口在临时副本中完成回放，原件目录可以只读。缺少输入、摘要不符、用例为空或被忽略均以非零状态退出。此专项不需要数据库或网络。

## 整日现货性能测量

[spot_day](benches/spot_day.rs) 使用 2026-12-01 UTC 的 BTCUSDT 官方现货日包。按[测试规范](../../docs/testing.md#功能测试与专项验证)准备 `ONLYALPHA_BACKTEST_DAY_EVIDENCE_DIR`，其 `spot/` 下须有 `official-zip.body`、`official-checksum.body` 和 `original.csv`。三个原件均须匹配[当日清单](../../test-data/crypto-backtest/usdm-official-day-sources-2026-12-01.json)。将 `ONLYALPHA_BACKTEST_RULES` 和 `ONLYALPHA_BACKTEST_MARKET_WASM` 分别指向与已核实 V3 清单一致的只读 `exchangeInfo` 原件和现货组件。基准独立核对原件摘要、固定采集时刻对应的规则指纹、安装声明和资源预算。只提供这三项输入，不传数据库配置、签发目录或密钥。

在仓库根目录按[组件复现](../../docs/audits/spot_next_open_2026_12_01_linux_rules.md#组件复现)准备执行件。Cargo 从示例包目录运行基准，启动前按仓库位置解析输入路径。

```bash
ONLYALPHA_BACKTEST_DAY_EVIDENCE_DIR="$PWD/test-data/crypto-backtest/binance-2026-12-01" \
ONLYALPHA_BACKTEST_RULES="$PWD/test-data/crypto-backtest/binance-2026-12-01/spot/exchangeInfo.json" \
ONLYALPHA_BACKTEST_MARKET_WASM="$PWD/target/spot/spot-probe.wasm" \
cargo bench --locked --offline -p onlyalpha-backtest-example --bench spot_day
```

默认验证完整的 1,440 根分钟线。也可将 `ONLYALPHA_BENCH_BARS` 设为 `136`、`360` 或 `720`，每次从当日首根独立装配。使用 `RunConfiguration::next_open_cash_backtest`、回放时钟、冻结规则、2 和 3 根的收盘均线、10,000 USDT 初始资金和 0.01 BTC 目标，按下一开盘模拟整笔成交。买卖价格系数分别为 1.0002 和 0.9998，模拟费率为 0.001。基准不连接业务库或取得正式执行权。

新实例完成正文复核后，[基准校验](benches/spot_day/mod.rs)按[独立核算表](../../test-data/crypto-backtest/spot-next-open-2026-12-01-v1.csv)逐根核对均线、信号、委托、开盘成交、费用、资金、仓位、估值与收盘曲线，另核对每次账户变动和最大回撤。预期第 136 根完成第 49 笔成交，第 360 根截断时卖出意图因 `INPUT_EXHAUSTED` 取消，完整一天成交 523 笔，保留 0.01 BTC。任何意外拒单、缺失事实、字段不符或中间反例漏检均非零退出。输入身份、计算过程及各窗口期末值见[独立核算与认证说明](../../docs/audits/spot_next_open_2026_12_01_linux_rules.md)。

单次执行按微秒输出 `us`。`read` 包含归档校验和可执行文件摘要，`assemble` 包含规则安装与回放装配。`create`、`run`、`count_commands`、`finish` 分别记录任务创建、主循环、原始订单命令计量和含复演的收尾。随后 `encode`、`retain_and_release`、`reassemble`、`verify` 分别记录正文编码、保留核对所需信息并释放原结果、独立重装和原字节复核。`create_to_verified` 覆盖这八段，`total` 还包含读件和首次装配。`post_verify` 单列复核后的结果对照与黄金断言。编译、进程启动、打印和可选导出另计。首次执行单列，在相同构建、输入、负载下保留至少三次热运行的逐次值、中位数及范围，失败也保留。

`us.measure` 单列对照完成后的统计开销。`intervals` 用纳秒记录主循环相邻回调的间隔，首段从进入 `run` 开始。`venue` 和 `market` 按本次回调类型分组，`bars` 按连续收盘回调划分，再按开盘结果汇总到 `filled`、`no_pending`、`rejected`。两种分组的总和各加最后一根回调后的 `tail` 都须等于 `intervals.run`。每个非空分组给出均值、P50、P95、最大值及最慢的柱号，柱号从 1 开始。间隔还包含上根收盘后的记账、读取、开盘处理、估值和事件推进，不能单独用作撮合耗时。

`resources` 按已复核原件核算执行事实、输入、绑定、回放、完成正文、解析工作量和检查点。累计事实、字节和节点只报告 `used`。单件和解析工作量按各自边界核对。`account` 和 `position` 分别列出原始命令及段数、累计字节、最大单件和最大段规模。正文长度与各部分编码之和必须相符。进程实际内存和候选复制量另行测量。

`resources.execution_preflight_peak` 分别报告通过容量预检的候选事实数 `facts` 和输入字节 `input_bytes` 峰值。按[原件推导的预期](../../docs/audits/spot_next_open_2026_12_01_linux_rules.md#样本容量与预检峰值)核对留存量与预检峰值。无拒单样本两者相等。两组资金不足样本中，拒绝前的最后一次预检比留存量多一条候选，字节峰值也必须更大。`resources.order_commands` 只统计已提交前缀（`scope=committed`）。`maximum` 为单条命令预算，`bytes` 按 15 种操作逐条记录原命令紧凑编码长度，`peak` 给出各操作最大值。未触达的操作分别保留空数组和 `null`，例如 `FEE` 与 `SPOT_FEE` 分列。

默认输出 `purpose=OFFICIAL_GOLDEN` 并逐根比对。仅在完整日可设置 `ONLYALPHA_BENCH_G16` 选择可选的经济与计量对照样本，格式为 `快线/慢线@目标BTC数量`。只接受 `2/3@0.00009`、`2/3@0.1`、`2/3@0.10226`、`2/4@0.01`、`2/4@0.11662`、`2/4@0.168`、`2/4@0.16844`、`3/4@0.01`、`3/4@0.11286`。这些样本核对独立推导的成交笔数、拒单、期末现金、权益和费用，输出 `purpose=G16_MEASUREMENT` 和 `golden=null`。

只有 `2/4@0.16844` 预期零成交。按全日最低开盘价 59,298.45 USDT 计入买入滑点，本金和费用分别半偶取到 8 位，共需 10,000.21879274 USDT，超过初始资金。逐根比较最近两根与前两根的收盘价之和，预期 707 次买入通过模拟市场规则后因资金不足被拒，首笔在第 8 根，另有 733 根开盘无待执行意图。末根新买入意图随输入耗尽取消。全程无订单、持仓或手续费，现金和权益均为 10,000 USDT。`resources.position=null` 表示检查点仓位字典为空，账户与仓位命令引用均为零。回放事件、场所来源和完成正文均记录实际用量。独立的买入持有基准按首根开盘及末根收盘核算，期末权益为 10,002.02174379 USDT。该报价不产生订单。`2/4@0.168` 仍要求两笔成交和 706 次资金拒单。两组资金拒单都必须证明资金不足。完整日逐根核算、Worker 独立交接与隔离诊断故障分别验证。

`open` 统计成交、无待执行信号和拒绝情况，出现拒绝时错误包含首根拒绝柱号及原因计数。`golden` 给出核算表摘要、账户权益点数、最大回撤、盈亏、期末持仓及末根取消方向。`sha256` 是完成正文摘要，须结合 `executable`、`binding` 和样本长度比较。需要逐项定位时，将 `ONLYALPHA_BENCH_COMPLETION` 指向源码外尚不存在的文件。新实例复核通过后，基准在黄金比对前独占写出原字节，便于在比对失败时诊断。导出文件只证明该步已完成。不同构建分别核对身份变化与经济结果。真实 Worker 的认领、进程回收和失权重算仍由接管验证覆盖。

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

回放窗口按开盘时刻左闭右开，为 `07:54–07:59 UTC`。Contract 在 K 线闭合时进入模拟时钟，MARK／INDEX 在闭合后一秒可见。策略以已经可见的 Contract 收盘价计算开多和只减仓限价，模拟券商检查下一根闭合 K 线是否触价。MARK 参与估值，INDEX 作为冻结来源证据进入 Run 绑定。示例执行两次，并核对 Run、成交及账本完全一致。窗口止于模拟资金费边界之前，使用固定的模拟手续费、杠杆和保证金参数。官方日包是事后归档，模拟可见时刻只适用于本回测。

### Binance USD-M 单次资金费模拟

单次资金费的两项受控金样由 Binance 数据插件的正式集成测试维护。输入为币安官方结算正文以及显式冻结的模拟时钟和规则。测试入口与目标日原件准备见[测试规范](../../docs/testing.md#功能测试与专项验证)。

## 组合策略装配

[库目标](src/lib.rs)挂载实际的[每周动量 Rust 作者文件](../strategy/weekly_momentum_top10.rs)，导出 `WEEKLY_MOMENTUM_TOP10` 静态条目。受信任的宿主将它纳入 `NativePortfolioRegistry` 的静态入口表，按冻结定义装载后交给 `PortfolioCallback`，并提供已绑定的投资域、交易日历、因子、经济端口和场所端口。周动量策略与 Runtime 受控回测共用同一份 Rust 实现。

`cargo check --locked -p onlyalpha-backtest-example --lib` 核对作者文件与原生静态登记的编译装配。上述双均线命令运行单标的回测。
