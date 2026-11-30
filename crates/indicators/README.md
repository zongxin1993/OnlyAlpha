# onlyalpha-indicators：金融指标

## 目的与职责

在通用算子之上表达稳定金融含义，提供均线、波动率、动量、成交量及价格区间指标。

所有内置指标均通过 [`compose`](src/compose.rs) 组合 [`onlyalpha-operators`](../operators/README.md) 的双内核算子，共享 `DECIMAL28_HALF_EVEN_Q12_V1` 数值契约。组合指标以 `evaluate_vector` 批量计算，通过 `event_stream` 返回的执行器逐事件 `step`。[`UtcSessionVWAP`](src/builtin/utc_session_vwap.rs) 直接接收带时间戳的事件。两类事件接口均提供 `capture_state` 和 `restore_state`。

本库是 `crates/` 下的 Rust 库，供其他库、后端或插件通过 Rust 公开接口复用。
职责依据[仓库架构](../../docs/repository-product-architecture.md)和各语义所属契约；此说明不新增 Authority，也不替代正式契约。

## 边界与依赖

纯 Rust 库，无 Python 接口；不负责因子假设、策略买卖、行情获取、图调度或运行准入。

直接依赖的仓内库：[`onlyalpha-operators`](../operators/README.md)。
完整依赖、特性及编译配置见 [Cargo.toml](Cargo.toml)。调用方只能通过公开接口集成，不直接访问私有模块或修改所属状态。

## 公开接口

`compose` 提供纯算子组合 DAG 及两种执行入口。`ComposedIndicator` 提供 `evaluate_vector`、`event_stream` 和输入、输出、预热元数据。`IndicatorDefinition` 公开只读组合节点与输出位置，供因子编译器复用。`ComposedStream` 提供 `step`、`capture_state`、`restore_state`。

`builtin` 按指标名称组织源码。库根导出以下指标构造器和判定类型。

首批 `sma`、`ema`、`roc`、`macd`、`bbands`、`obv` 采用 [TA-Lib v0.8.3](https://github.com/TA-Lib/ta-lib/releases/tag/v0.8.3) 的默认计算口径和工程十进制值。组合内部以 28 位有效数字半偶舍入，公开结果量化为 12 位小数。周期上限为 100,000。SMA、EMA、ROC 周期最小为 1，MACD 快慢周期最小为 2、信号周期最小为 1，BBANDS 周期最小为 2。SMA 和 EMA 从完整窗口出值，ROC 结果以百分数表示。MACD 的结果按快慢线差、信号、柱值排列。`bbands` 接收分别绑定的上下轨倍数与 `MovingAverage`，输出按上轨、中轨、下轨排列。OBV 输入按收盘价、成交量排列，从首条成交量开始累计。六项指标在必需输入缺值时结束当前有效区段，下一段重新预热。

第二批 `wma`、`trima`、`dema`、`tema`、`hma`、`zlema`、`rma` 和 `ma` 同样采用 TA-Lib 0.8.3 的默认计算口径。接收一列价格和显式周期（1 到 100,000），输出一列按原事件对齐的值。缺值当步为空，下一有效区段重新预热。`ma` 可选择 `MovingAverage` 的全部 16 种取值。`Default` 选择 SMA，`Disabled` 和任意周期为 1 的入口将原始输入直接量化到 q12。周期超过上限返回 `BudgetExceeded`。

公开入口以 [`src/lib.rs`](src/lib.rs) 为准；以下为当前公开模块和重导出，详细签名、方法和前置条件以源码及 `cargo doc` 为准。Rust 库接口不等同于面向 Web / Agent 的版本化控制 API。

```rust
pub mod builtin;
pub mod compose;

pub use builtin::{
    MACDCross, MovingAverage, RSIZone, UtcSessionVWAP, UtcSessionVwapState, atr, bbands, dema, ema,
    hma, ma, macd, obv, rma, roc, rolling_volatility, rsi, sma, stochastic, tema, trima, vwap, wma,
    zlema, zscore,
};
pub use compose::{ComposedIndicator, ComposedStream, IndicatorDefinition, IndicatorNode, IndicatorState, Result};
pub use onlyalpha_operators::algebra::{Columns, Decimal, Error as IndicatorError};
```

## 状态与生命周期

`ComposedIndicator` 是不可变定义，可反复执行向量批处理或派生独立的 `ComposedStream`。`IndicatorState` 是由执行器捕获的只读内存快照，绑定组合身份、步数与整份算子状态的完整性。`UtcSessionVWAP` 额外记录单调时间戳边界。各节点先计算本步候选值，整步成功后一起提交。恢复先校验定义与候选状态，再替换当前状态。向量准入计入执行过程同时驻留的列、算子状态和整批工作量。事件在绑定时校验状态、初始化成本和单步工作上界。

## 使用与验证

在调用方 `Cargo.toml` 声明本库路径依赖，从上述入口选择构造器与执行形态；配置、输入记录与身份必须按对应正式契约构建。

当前没有独立 Cargo 示例目标；可从公开入口和所属测试查看调用方式。

在仓库根目录执行：

```sh
python3 scripts/unit_tests.py
cargo doc -p onlyalpha-indicators --no-deps
```

[`src/tests/talib_indicators.rs`](src/tests/talib_indicators.rs) 校验首批指标的参考输出、BBANDS 均线选择、双模式逐点等价和检查点恢复。其他指标和 `UtcSessionVWAP` 的公开接口覆盖见 [`tests/certification.rs`](tests/certification.rs)。

[`talib_rust_reference`](src/tests/talib_rust_reference.rs) 使用 TA-Lib 0.8.3 官方 Rust 的[首批参考数据](src/tests/support/talib_rust_v0_8_3/README.md)和[第二批均线参考数据](src/tests/support/talib_rust_v0_8_3_moving_averages/README.md)，核对参数、输出位置和数值。`talib_moving_averages` 补充手算边界、大窗口、双模式逐点等价及检查点恢复。

一级目录仅允许 `src/`、`tests/`、`examples/`、`benches/`，按需创建。编译资源归入 `src/`，专用测试数据随测试组织，共享参考数据使用根目录 `test-data/`。
