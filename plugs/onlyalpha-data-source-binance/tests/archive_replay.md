# Binance 归档回放与现货基准

在仓库根目录运行。三项验证均使用冻结样本和模拟时钟，无需数据库、账户凭据或外部行情连接。只有受控 TLS 采集会启动本机回环服务。回放验证插件与 Runtime 的公开接口，基准用于核对经济结果和测量开销。正式 Backend 的受理、执行、发布与重启读回另按[测试规范](../../../docs/testing.md#功能测试与专项验证)验收。

## 离线回放专项

已有认证市场执行 core 时，把 `ONLYALPHA_WASM_CORE_DIR` 指向含 `onlyalpha_market_crypto_component.wasm` 的目录，运行以下命令。需要复编时先按[复现市场工件](#复现市场工件)准备。

```sh
python3 scripts/issue_tests.py --area archive-replay
```

[专项](archive_replay.rs)只需外部提供上述执行 core。请在无凭据的环境中运行，勿传入其他 `ONLYALPHA_*` 变量。[调度器](../../../tests/issue/offline.py)只读打开[归档目录](../../../test-data/crypto-backtest/replay/)下的 `spot/`、`contract/`、`mark/`、`index/`。各目录保留 Binance 原始 ZIP 和对应的 `.CHECKSUM`，分别命名为 `official-zip.body` 和 `official-checksum.body`。调度器核验原件，将每份归档的唯一 CSV 成员按原字节展开到临时目录供测试读取。缺件、摘要不符、缺少必需用例、忽略或失败均非零退出。

| 用例 | 输入与独立预期 |
| --- | --- |
| [现货月档](support/archive_spot.rs) | 按[官方来源清单](../../../test-data/binance/public_archive_certification/source-manifest.json)核对 BTCUSDT 2024 年 1 月的 44,640 根分钟线。1 月 1 日 UTC 开盘区间为 `[00:20, 02:00)`，此前 20 根预热。5/20 双均线、初始 10,000 USDT、目标 0.01 BTC、下一开盘成交、模拟费率 0.001。错误组件摘要或窗口外的 CSV 改动均须拒绝。同一输入回放两次，首笔价格 42,459.31 USDT，共 6 笔，累计费用 2.54891380 USDT，期末现金与权益均为 9999.16808620 USDT。 |
| [USD-M 日档](support/archive_usdm_day.rs) | 按[官方归档清单](../../../test-data/crypto-backtest/usdm-official-archive.json)核对 2026-09-01 的 Contract、MARK 和 INDEX。按开盘取 UTC `[07:54, 07:59)`，Contract 闭合时可见，MARK 和 INDEX 延后 1 秒。开多后只减仓平多，两笔成交、无资金费，期末现金 99.81178570 USDT。两次回放的绑定、经济结果与账户检查点须一致。 |
| [USD-M 受控 TLS 记录](support/archive_usdm.rs) | 重开[冻结清单及原页](../../../test-data/crypto-backtest/usdm-reference-history/manifest.json)，核对 Contract 捕获、MARK 和 INDEX 页回执、资金费原行及其配对 MARK。两笔成交、一次资金费，手续费 0.121 USDT，期末现金 101.867 USDT，仓位、占用和预留保证金归零。 |
| [周动量](../../../examples/strategy/weekly_momentum_top10.rs) | 受信测试宿主编译 Rust 作者文件，经 `NativePortfolioRegistry` 登记并按冻结定义装载，复核定义和重复装载的执行指纹。 |

日档的可见时刻与[现货规则快照](../../../docs/audits/spot_next_open_2026_12_01_linux_rules.md#官方样本)仅用于冻结模拟，不能证明交易所历史时点的发布时刻或实际准入规则。[Runtime 单测](../../../crates/runtime/src/tests/spot_backtest_port.rs)另行核对现货报价币本金、手续费预留与终态退冻。2026-12-01 官方结算正文驱动的单次资金费金样由[回测输入专项](support/backtest_funding_goldens.rs)独立核对。

## 复现市场工件

[组件再认证记录](../../../docs/audits/spot_next_open_2026_12_01_linux_rules.md#组件复现)对应提交 `aee9d24936c672de19762820de71f97ad99f664d`。后续 `wasm-guest` 和 `json` 的改动会改变工件摘要。仅从该提交导出源码和原锁文件，在独立目录复编市场执行 core。专项宿主和基准仍从当前工作树构建。摘要不符时停止，勿用本次产物更新预期。

使用 Rust 和 Cargo 1.99.1、已安装的 `wasm32-unknown-unknown` 目标及已缓存的锁定依赖。以下命令在同一终端中依次执行。子进程内的路径映射只用于此次复编。

```sh
build_dir="$(mktemp -d "${TMPDIR:-/tmp}/onlyalpha-replay.XXXXXXXX")"
(
  set -eu
  mkdir "${build_dir:?}/source"
  git archive --format=tar --output="$build_dir/source.tar" aee9d24936c672de19762820de71f97ad99f664d
  tar -xf "$build_dir/source.tar" -C "$build_dir/source"
  cd -P "$build_dir/source"
  echo 'f4b07f8a3269ea43077b8a453c8c7a3d58da84ad1841b04a155c39d5abb428b7  Cargo.lock' | shasum -a 256 -c -
  export CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUSTFLAGS="--remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo --remap-path-prefix=$(rustc --print sysroot)=/rust --remap-path-prefix=$PWD=/source"
  cargo build --target-dir target/execution --release --locked --offline \
    --target wasm32-unknown-unknown -p onlyalpha-market-crypto-component
  cd target/execution/wasm32-unknown-unknown/release
  echo '2463adb686ef3c16eacb12bf1699f83278a15652f5ff5bb5ac4f4330808d6408  onlyalpha_market_crypto_component.wasm' | shasum -a 256 -c -
)
export ONLYALPHA_WASM_CORE_DIR="$build_dir/source/target/execution/wasm32-unknown-unknown/release"
```

专项在测试宿主中封装执行 core。下文的 `spot_day` 另需用 `wasm-tools 1.263.0` 封装并核对执行组件。对照[市场 WIT](../../../contracts/wasm/v3/market.wit)的 `market-provider` world 检查组件无外部导入，仅导出 `onlyalpha:provider/market@1.0.0`。仅使用通过复核的只读执行件。

```sh
(
  set -eu
  mkdir "${build_dir:?}/spot"
  cd "$build_dir/spot"
  wasm-tools component new --debug-names=false \
    "$ONLYALPHA_WASM_CORE_DIR/onlyalpha_market_crypto_component.wasm" -o spot-probe.wasm
  wasm-tools validate spot-probe.wasm
  wasm-tools component wit spot-probe.wasm
  echo '50684bc0082fefea49b3b8af49e0652ad35769d5f9c415b888e995203db97aa5  spot-probe.wasm' | shasum -a 256 -c -
  chmod a-w spot-probe.wasm .
)
```

## 受控 TLS 采集

归档回放直接读取留存的页。如需验证采集链，另用当前源码构建 Binance 数据源组件及两件验证器。下方命令仅为该用例切换 core 目录。

```sh
cargo build --locked --offline --release --target wasm32-unknown-unknown --target-dir target/replay-source \
  -p onlyalpha-data-source-binance-component -p onlyalpha-data-source-binance-lookup-verifier \
  -p onlyalpha-data-source-binance-reference-verifier
ONLYALPHA_WASM_CORE_DIR="$PWD/target/replay-source/wasm32-unknown-unknown/release" \
  python3 scripts/plug_tests.py --package onlyalpha-data-source-binance --test wasm_artifacts \
  --case history::usdm_tls_pages_are_confirmed_reopened_and_bound_to_the_original_request
```

[受控 TLS 用例](support/wasm_history.rs)通过本地 TLS 对端和 `FileHistoryRecorder` 记录并读回 MARK、INDEX 页，核对原请求、回执和[预期参考行](../../../test-data/crypto-backtest/usdm-history-reference-rows.json)。模拟 UTC 时钟在 07:58:00 闭合窗口，07:58:00.000001 发起请求，07:58:01 收到响应，回放于 07:59 首次决策。

需导出供复核的夹具时，[夹具写出入口](support/usdm_replay_fixture.rs)读取 `ONLYALPHA_USDM_REPLAY_FIXTURE_OUTPUT`，要求宿主临时目录下尚不存在的绝对路径。常规插件调度不会转传此变量。导出仅用于复核，不能自动替换冻结原件。

## 整日现货性能测量

[spot_day](../benches/spot_day.rs)按[当日清单](../../../test-data/crypto-backtest/usdm-official-day-sources-2026-12-01.json)读取 2026-12-01 UTC 的现货日包、校验文件和 `original.csv`，另核对规则响应、采集时标、组件、安装声明及资源预算。使用绝对路径，Cargo 在插件目录运行基准。

```sh
ONLYALPHA_BACKTEST_DAY_EVIDENCE_DIR="$PWD/test-data/crypto-backtest/binance-2026-12-01" \
ONLYALPHA_BACKTEST_RULES="$PWD/test-data/crypto-backtest/binance-2026-12-01/spot/exchangeInfo.json" \
ONLYALPHA_BACKTEST_MARKET_WASM="$build_dir/spot/spot-probe.wasm" \
cargo bench --locked --offline -p onlyalpha-data-source-binance --bench spot_day
```

默认从首根开始跑完整 1,440 根，输出 `purpose=OFFICIAL_GOLDEN`。使用 2/3 收盘均线、初始 10,000 USDT 和目标 0.01 BTC，按下一开盘整笔撮合，买卖价格系数分别为 1.0002 和 0.9998，模拟费率 0.001。新实例独立复演后，[基准校验](../benches/spot_day/mod.rs)按[逐根核算表](../../../test-data/crypto-backtest/spot-next-open-2026-12-01-v1.csv)核对信号、委托、成交、费用、账户、估值、收盘曲线与最大回撤。第 136 根完成第 49 笔成交，截到第 360 根时卖出意图因 `INPUT_EXHAUSTED` 取消。全天 523 笔，期末持有 0.01 BTC。

| 可选环境变量 | 取值与边界 |
| --- | --- |
| `ONLYALPHA_BENCH_BARS` | 仅接受 `136`、`360`、`720`、`1440`。各窗口均从当日首根独立装配。 |
| `ONLYALPHA_BENCH_G16` | 仅完整日可选，格式为 `快线/慢线@目标BTC数量`。只接受 `2/3@0.00009`、`2/3@0.1`、`2/3@0.10226`、`2/4@0.01`、`2/4@0.11662`、`2/4@0.168`、`2/4@0.16844`、`3/4@0.01`、`3/4@0.11286`。默认样本需取消此变量。 |
| `ONLYALPHA_BENCH_COMPLETION` | 指向源码外尚不存在的文件。独立复演成功后、黄金比对前独占写出完成正文。文件存在只证明已执行写出步骤。 |

G16 输出 `purpose=G16_MEASUREMENT` 和 `golden=null`，仍核对成交、拒单、现金、权益与费用。`2/4@0.168` 成交 2 笔，资金不足拒单 706 次。`2/4@0.16844` 即使按最低开盘价也需 10000.21879274 USDT，预期零成交、707 次资金拒单，现金与权益保持 10,000 USDT，`resources.position=null`。独立买入持有基准仅提供对照，不产生订单。

- `open` 统计成交、无待执行信号及拒绝。`golden` 记录逐根核算摘要、权益点、最大回撤、盈亏、持仓和末根取消方向。比较完成正文 `sha256` 时同时核对 `executable`、`binding` 与窗口长度。
- `us` 按微秒分段。`create_to_verified` 从创建至独立复验，`total` 另含读件和首次装配。`post_verify` 与 `measure` 分列结果对照和统计开销。`intervals` 按纳秒记录相邻回调间隔，按回调类型和按柱分组各自加 `tail` 应等于 `intervals.run`。间隔包括记账、估值和推进，不能直接当作撮合耗时。
- `resources` 报告原件用量、账户与仓位分段、已提交订单命令及[容量预检峰值](../../../docs/audits/spot_next_open_2026_12_01_linux_rules.md#样本容量与预检峰值)。资金拒单样本的预检候选比留存事实多一条。进程实际内存另测。首次执行单列，相同条件下保留至少三次热运行的逐次值、中位数、范围及失败记录。测量值不作为交易准入条件。
