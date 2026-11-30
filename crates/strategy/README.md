# onlyalpha-strategy：策略执行契约

## 目的与职责

定义策略作者回调、只读上下文、目标决策和工件绑定。现有有限回测通过本库的信号图执行接口生成决策和检查点。

本库是 `crates/` 下的 Rust 库，供其他库、后端或插件通过 Rust 公开接口复用。
职责依据[仓库架构](../../docs/repository-product-architecture.md)和各语义所属契约；此说明不新增 Authority，也不替代正式契约。

## 边界与依赖

本库接收调用方提供的回调定义及现行回测使用的信号图修订。产品宿主负责策略冻结发布和正式 Runtime 准入，账户持仓与订单派发由对应模块负责。

直接依赖的仓内库：[`onlyalpha-domain`](../domain/README.md)、[`onlyalpha-calculation`](../calculation/README.md)、[`onlyalpha-market-data-construction`](../market-data-construction/README.md)。
完整依赖、特性及编译配置见 [Cargo.toml](Cargo.toml)。调用方只能通过公开接口集成，不直接访问私有模块或修改所属状态。

## 公开接口

[`callback`](src/callback.rs) 提供 `InstrumentStrategy::on_bar` 和 `PortfolioStrategy::on_rebalance`。上下文分别提供当前标的或该期候选截面、已绑定因子、策略归属持仓和未完结订单、账户摘要及冻结参数。宿主应从同一可见截止点取得上下文事实，并按回调契约统一顺序和十进制表示。单标的决策可维持或指定目标总数量。组合决策可维持或指定完整目标权重。`PortfolioDecision::target_weights_unlisted_zero` 接收当期候选集，校验提交的每个标的及权重后去掉零权重行。显式填零和省略目标等价，空表表示清仓。候选集内的并列值按标的 ID 排序。决策构造器统一目标数量和权重的十进制表示。未知因子别名及非法目标返回 `StrategyError`。

[`CallbackStrategy`](src/callback.rs) 是 Rust 宿主的回调端口，提供已核验的策略定义、执行绑定指纹及两种回调。WASM 宿主实现此端口。原生单标的示例由受信任的宿主核验可执行文件 SHA-256，并通过 `NativeInstrumentRegistry::install` 一次性安装该工件的完整静态入口表。注册表拒绝同名入口和二次安装。`artifact_manifest` 将可执行文件摘要与已登记的 `ENTRY_POINT` 绑定。`load` 核对冻结定义中的清单摘要、触发类型和因子声明，再用登记时绑定的回调执行。回测参数来自冻结上下文。同一工件须始终使用同一入口表，宿主负责该关联的真实性，作者负责原生回调的确定性。

[`StrategyDefinition`](src/definition.rs) 提供规范记录的构造及读回校验、工件 SHA-256 和回调声明比对。记录绑定 WIT 版本、触发范围、因子版本、参数、投资域、Bar 语义、交易日历和可见规则。通过 [WASM 宿主](../wasm-host/README.md#公开接口) 装载实际组件。

[`freeze`](src/freeze.rs) 接收调用方从原归属取得的不可变作者修订、构建证据、源码和 WASM 字节、各别名对应的因子修订及表达式摘要。作者修订提供已校验的生效参数和精确输入约定。`FreezeMaterial::prepare` 核对源码及工件摘要、作者与构建关联和完整因子集合，构造 `StrategyDefinition`，通过 `ArtifactVerifier` 取得工件验证绑定，再返回定义、冻结来源和验证绑定三份材料。`FreezeMaterial::verify` 重建以上材料，与留存原件逐项比对；缺少因子、正文或来源不匹配、宿主拒绝等情况返回 `FreezeError`。作者与构建来源不参与定义指纹。调用方负责从权威处取得和认证原始记录；正式 Freeze 命令、策略身份发布、持久化和 Run 准入仍由产品边界承接。

[`SignalExecution`、`ResearchRun`、`CompletedResearch`](src/finite.rs)复用原 `Executor` 及 `Program`。共同信号输入只含行情、因子和显式参数；仓位、资金、风控与成交不进入信号计算。Research 的有限输入与 Backtest 的逐事件输入调用相同 `process`，保留交易过滤前的 eligibility／entry／exit 和完整图类型输出。

有限 Research 构造时由实际 Executor 核对初始 chain、节点、receipt 和 producer frontier，拒绝预热或恢复过的执行器。Research 过程按行数和编码预算有界，失败或输入未耗尽时拒绝完成；最终一次调用原 Executor 的 capture barrier，核对实际节点状态。`CompletedResearch` 仅证明信号／图数学完成，不能代替 Target、统计、报告、任务回收或 PG 发布的完成证明。各次作业的窗口状态独立，过程丢失后重新执行。

`Revision`、`Scope` 和 `Program` 绑定图、策略和执行上下文。`Program::new` 根据类型化修订和执行上下文计算绑定与指纹。`CompletedResearch::program` 返回本次执行的 `&Program`。`SignalExecution::receipts` 按最近成功输入的 trace 顺序返回原始 Calculation 回执，BLOCKED 节点对应 `null`。`Program::verify_finite_completion` 校验同一次有限执行的有序冻结行情、决策、回执和 schema 2 结束检查点之间的关联。调用方需从原执行和不可变发布中确认这些证据的来源及身份。

NodePort / NodeRequest 定义节点执行边界。`Revision::new` 核对投资域、行情语义、信号图、节点实现和三个信号输出。Executor::new / process 接收程序与行情并返回 Outcome。capture_checkpoint / restored_candidate / restore_checkpoint 处理恢复。

[`ProgramNodes`](src/program_nodes.rs) 将[计算库](../calculation/README.md#原生计算适配器)的原生算子和谓词接入 `NodePort`。`ProgramNodes::new` 接收策略程序、计算定义及宿主核验的工件身份，核对原生定义、实现指纹和状态能力，发现不匹配时返回 `NodeFailure`。正式准入及发布资格由宿主核验。

公开入口以 [`src/lib.rs`](src/lib.rs) 为准；以下为当前公开模块和重导出，详细签名、方法和前置条件以源码及 `cargo doc` 为准。Rust 库接口不等同于面向 Web / Agent 的版本化控制 API。

```rust
pub mod callback;
pub mod definition;
pub mod freeze;
pub use execution::Executor;
pub use finite::{CompletedResearch, ResearchRun, SignalExecution};
pub use model::*;
pub use program_nodes::ProgramNodes;
```

## 状态与生命周期

Executor 保留每个标的的结果和失败状态，恢复先核对候选及绑定。`ProgramNodes` 按作用域、标的和节点维护状态，恢复时核对算子检查点与已提交回执的指纹绑定，并按游标样本数校验窗口。运行状态由调用方持久化。相同策略版本在回测、模拟与实盘中的决策含义保持一致。

## 使用与验证

在调用方 `Cargo.toml` 声明本库路径依赖，从上述入口选择类型或端口；配置、输入记录与身份必须按对应正式契约构建。

两份 Rust 作者示例通过库的公开接口表达[双均线目标数量](../../examples/strategy/moving_average_strategy.rs)和[每周动量前十目标权重](../../examples/strategy/weekly_momentum_top10.rs)。由宿主提供上下文。

在仓库根目录执行：

```sh
cargo test -p onlyalpha-strategy
cargo doc -p onlyalpha-strategy --no-deps
```

集成测试位于 [`tests/`](tests/)，独立单元测试统一集中在 `src/tests/`，仍由原业务模块挂载并保留私有访问；内联测试可保留。 无外部服务依赖的库验证可在宿主机运行并记录平台；数据库或运行中应用验证使用固定 `onlyalpha-dev` 环境。

一级目录仅允许 `src/`、`tests/`、`examples/`、`benches/`，按需创建。编译资源归入 `src/`，专用测试数据随测试组织，共享参考数据使用根目录 `test-data/`。

性能基准入口与口径见 [BENCHMARK.md](BENCHMARK.md)。
