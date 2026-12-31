# onlyalpha-calculation：计算契约与状态

## 目的与职责

定义计算类型、参数解析、图拓扑、实现注册、执行绑定和游标，维护计算输出状态及 readiness 证据。

本库是 `crates/` 下的 Rust 库，供其他库、后端或插件通过 Rust 公开接口复用。
职责依据[仓库架构](../../docs/repository-product-architecture.md)和各语义所属契约；此说明不新增 Authority，也不替代正式契约。

## 边界与依赖

计算定义与执行绑定沿用本库契约，具体算法由 `onlyalpha-operators` 提供。因子作者文件使用 `onlyalpha-json` 严格解析并按精确 ID 离线校验结构。Calculation 校验文件中的参数词法、成员关联、公式约束和冻结身份。绑定通过 Rust 类型传入资产或组身份和参数。进程传输和正式 Runtime 准入由宿主负责。内部 Definition 与 product 线协议读取模型分别管理。
完整依赖、特性及编译配置见 [Cargo.toml](Cargo.toml)。调用方只能通过公开接口集成，不直接访问私有模块或修改所属状态。

## 公开接口

[`BoundFactorAsset::from_group_member`](src/factor_expr/asset.rs) 从已校验的组绑定按名称取得单一成员，保留组的参数和计算图。成员不存在时拒绝绑定。

[`finite_input::requirements`](src/finite_input.rs) 以及同模块的 `node_execution_starts` 分别计算图的累计预热长度、外部输入引用和每节点首次执行前的上游阻塞长度，不处理行情时间轴、权限、Target 未来窗口，也不执行受控案例。

TypeReference / TypeDefinition / Definition 和 Graph 构造可指纹化定义；Registry 注册解析 Provider。ExecutionBinding、ExecutionCursor、CalculationState 通过 prepare / commit / capture / restore 管理执行位置及输出；ReadinessPlan 评估明确要求。[`product`](src/product.rs) 模块读取当前产品计算记录。`product::Graph::from_record_with_work` 返回已校验的图和扫描、小数展开实际计入的工作量，便于调用方在多份记录间共享上限。

公开入口以 [`src/lib.rs`](src/lib.rs) 为准；以下为当前公开模块和重导出，详细签名、方法和前置条件以源码及 `cargo doc` 为准。Rust 库接口不等同于面向 Web / Agent 的版本化控制 API。

[`Definition`、`TypeDefinition`](src/definition.rs) 与 [`product::Definition`、`product::TypeDeclaration`](src/product.rs) 按[工程指南 §2.2](../../AGENTS.md#22-因子和策略)要求 `FACTOR` 恰有一个输出端口。Graph 读取继承计算定义的端口校验。

```rust
pub use definition::{Definition, TypeDefinition, TypeReference};
pub use execution::{ExecutionBinding, ExecutionCursor, MAX_BATCH, PreparedBatch};
pub use graph::Graph;
pub use registry::{Backend, Registration, Registry};
pub use readiness::{ReadinessBarrier, ReadinessPlan, ReadinessRequirement, ReadinessStatus};
pub use state::{
    CalculationSnapshot, CalculationState, InputPosition, StateOutcome, normalize_result_outputs,
};
pub mod factor_expr;
pub mod finite_input;
pub mod native_operators;
pub mod product;
pub use implementation_artifact::ImplementationArtifact;
```

库根直接声明：`CalculationError`、`Result`。

### 原生计算适配器

- [`OperatorCalculation`、`OperatorStream`](src/native_operators.rs) 按注册表类型、版本和参数解析计算定义、生成目录与实现清单，支持批量求值及逐点推进。标量交易端口支持时序算子，截面算子要求完整截面输入。滚动分位数要求正整数 `period` 和 `[0, 1]` 内的十进制 `quantile`。递推平滑 `sma` 要求 `1 ≤ weight ≤ period`。`regression_residual3` 至少需要 5 期，`conditional_beta` 至少需要 2 期，`cum_product_if` 按标的保存累计乘积。流检查点绑定包含规范参数的定义指纹。
- 原生 `rolling_min_age` 与 `rolling_max_age` 在提交事件前检查窗口序列化后的大小。超出检查点预算时，保留此前的窗口和步数，调用方仍可捕获或恢复该状态。
- [`ImplementationArtifact`](src/implementation_artifact.rs) 使用发行目录内规范相对路径及 64 位小写十六进制 SHA-256 标记宿主核验的工件。非法输入返回 `IMPLEMENTATION_ARTIFACT_INVALID`。路径和字节摘要共同参与实现指纹。算子清单中的 `entrypoint_identity` 是参与哈希的稳定标识，独立于 Rust 导入路径。`native_operators::provider_record` 接收提供方内容版本和宿主发行名、发行版本。工件路径或字节变化需要新的提供方内容版本，仅更换发行来源可沿用原内容版本。

宿主核对实际加载工件，并负责资产权限、READY 证据和发布准入。

### 声明式因子表达式与双模式执行器

[`FactorExpr::vector_pages`](src/factor_expr/mod.rs) 创建单序列 `VectorPages`。`evaluate` 逐页接收与 `evaluate_vector` 相同的输入列，成功后保留所有节点的未截断状态。支持无状态计算及 ExactRollingMean、ExactRollingStd、Delay、EMA 对应的 ExponentialFilter、WilderFilter、SignedAccumulation 和 CumSum。截面或不支持的有状态节点在创建时拒绝，任一页失败均不推进状态。

[`factor_expr`](src/factor_expr/mod.rs) 实现 ADR 0152 规定的声明式因子表达式解析、静态因果校验与双模式 DAG／指令流执行器，全部算子语义直接复用 [`onlyalpha-operators`](../operators/README.md) 已认证双内核。

- `FactorExpr::instructions()` 返回只读的[指令序列](src/factor_expr/compile.rs)。指令相等要求字段、常量、比较、输入索引、参数和算子内核（含中间计算精度）逐项相同。核对输出还需比较规范表达式，核对资产身份仍须使用绑定指纹。
- 顶层类型静态区分 `FactorExpr` 与 `TargetExpr`：`FactorExpr` 在编译期强制拒绝一切前视偏移（如 `Ref($x, -n)`、`Lead($x, n)`、负窗口期）与账户／持仓／资金／成交／时钟／随机数／未来标签输入，并支持单序列 `evaluate_vector`、`event_executor` 以及对齐多标的面板 `evaluate_panel`、`panel_event_executor`；`TargetExpr` 仅限 Research 评估标签，允许显式有界前瞻偏移，类型系统禁止其构造事件执行器或进入交易引擎。
- `CSScale(x)` 用当日有效截面的绝对值之和归一化，`GroupDemean(x, group)` 按当日数值分组去均值，两者通过面板执行。`Product(x, n)` 计算完整窗口的连乘，`SMA(x, n, m)` 从首个有效值按整数权重 `m/n` 递推，`Pow(x, y)` 逐点计算幂。窗口和权重须为编译期常量，递推权重随 DAG 指纹绑定。
- `FactorExpr::evaluate_panel_with_membership` 接收按「时间、标的」排列的成员矩阵，`PanelEventExecutor::step_with_membership` 接收单拍成员行。每个截面算子只取当期成员，时序算子继续消费完整行情。调用方负责验证标的轴、时间轴、成员覆盖及回放时的成员输入绑定。行数或列数不符时返回 `FACTOR_EXPR_INPUT_LENGTH_MISMATCH`，事件步数和状态保持原值。
- 成员证据缺失时，`PanelEventExecutor::step_without_cross_section` 继续推进原始行情。截面节点及其下游在该拍输出缺值，依赖截面的滚动节点按缺测处理该拍。
- `RegressionResidual3(y, x1, x2, x3, n)` 求滚动三元回归的末点残差，`ConditionalBeta(y, x, cond, n)` 在最近 `n` 个事件内按条件求回归斜率，`CumProductIf(value, cond)` 从 1 开始按条件累乘。后二者以条件值等于 1 为真。回归窗口下限分别是 5 和 2，窗口计算预算累计每个输入列的访问量。
- 编译阶段完成公共子表达式去重（CSE）、静态预热长度与资源预算计算、规范表达与 SHA-256 指纹绑定；`EventExecutor` 与 `PanelEventExecutor` 支持事务化 `step` 与 `DagState`／`PanelDagState` 检查点恢复（含规范 JSON 编解码与指纹绑定校验）。
- q28 时序向量及面板执行可将列的最后一份实参直接交给算子，并原地量化最终输出。预检按逻辑数值槽位计入同时存活的列、当前输出、实际实参副本和声明的状态槽。同一指令重复使用的列只有最后一份实参可以接管原列。容器及分配器容量不属于该计量，工作量上界仍按全轴保守计入算子及所有实参。
- [`FactorAsset::from_json`](src/factor_expr/asset.rs) 读取宿主传入的 `<因子名>.json` 文件名和正文，要求唯一的非空 `expression` 字符串。资产可带 `description`。通过 `compile` 或 `compile_with_allowed_fields` 将公式编译为单输出 `FactorExpr`，后者按授权行情字段校验。
- 因子 JSON 结构见[独立资产](../../contracts/json/factor/asset.schema.json)、[组清单](../../contracts/json/factor/group.schema.json)和[组成员](../../contracts/json/factor/member.schema.json)。文件里的参数值采用 JSON 数字或字符串，具体规则由参数声明决定。整数参数使用原始整数字面量，例如 `12`。资源预算耗尽返回 `FACTOR_JSON_BUDGET`，校验目录不可用返回 `FACTOR_JSON_SCHEMA_UNAVAILABLE`。
- [`FactorBindingRequest`](src/factor_expr/binding.rs) 用于绑定已导入的资产或组。请求给出因子集、版本、资产或组的标识，并可覆盖具名参数。参数类型为 `FactorParameter::Integer` 或 `FactorParameter::Decimal`。Calculation 核对身份、参数类型、范围和精度，再冻结有效参数及指纹。
- [`FactorGroup::from_json`](src/factor_expr/group.rs) 接收 `<组名>.group.json` 文件名、正文和至少两份独立成员文件，校验清单名、组身份、成员及非空说明。MACD 使用 `bind` 合并默认值和具名整数覆盖，`bind_with_allowed_fields` 同时校验普通行情字段。成功后返回有序成员、有效参数及冻结指纹。组内用 `:名称` 和 `#名称` 引用参数及子式。说明文本随成员返回，供展示使用。[MACD 组示例](../../examples/tb-lib/indicator/macd.group.json)
- `precision: "q28"` 的独立资产使用 `FactorAsset::bind` 或 `bind_with_allowed_fields`，传入资产身份、可选 `parameters` 与各声明依赖的文件名和正文。`BoundFactorAsset::record` 保留规范化来源摘要、实参和所选运行图指纹，`expr` 供向量及事件入口共用。依赖同属一个因子集版本，按同名传入参数。工件中的子式、导入及参数通过 `#名称`、`:名称` 引用。所有分支经过静态因果和行情字段校验，再按参数选择运行图。[独立资产接口](src/factor_expr/asset.rs) · [MA 示例](../../examples/tb-lib/indicator/ma.json)
- 多信号使用 `FactorGroup::bind_with_dependencies` 绑定组，布林带通过 `imports` 使用 MA 的原始公式值。周期和均线类型使用 `FactorParameter::Integer`，偏差倍率使用 `FactorParameter::Decimal`。省略参数时使用声明中的默认值。组冻结记录保留全部有效实参，`parameters()` 提供其中的整数值。公式、完整依赖来源和有序成员参与冻结身份，说明用于展示。[组接口](src/factor_expr/group.rs) · [BBANDS 组示例](../../examples/tb-lib/indicator/bbands.group.json)
- [`factor_expr_dag`](tests/factor_expr_dag.rs) 覆盖编译期前视拒绝、禁区输入拒绝、独立 golden、`Vector == Event` 与面板逐点等价、多前缀因果、warmup/null 边界、检查点恢复与解析预算边界。[`alpha158`](tests/alpha158.rs) 从[示例清单](../../examples/factor/qlib/alpha158/manifest.json)读取 158 份表达式，核对定义摘要，并将面板批量、逐事件和检查点恢复后的输出与冻结的十进制预期值逐点比较。

## 状态与生命周期

批次提交绑定 revision、输入摘要及显式时间；恢复检查绑定一致性。状态由调用方持久化，注册或单次读取成功不能被当作正式可交易证明。

## 使用与验证

在调用方 `Cargo.toml` 声明本库路径依赖，从上述入口选择类型或端口；配置、输入记录与身份必须按对应正式契约构建。

当前没有独立 Cargo 示例目标；可从公开入口和所属测试查看调用方式。

在仓库根目录执行：

```sh
python3 scripts/unit_tests.py --package onlyalpha-calculation
python3 scripts/func_tests.py --package onlyalpha-calculation
cargo doc -p onlyalpha-calculation --no-deps
```

集成测试位于 [`tests/`](tests/)，独立单元测试统一集中在 `src/tests/`，仍由原业务模块挂载并保留私有访问；内联测试可保留。 无外部服务依赖的库验证可在宿主机运行并记录平台；数据库或运行中应用验证使用固定 `onlyalpha-dev` 环境。

一级目录仅允许 `src/`、`tests/`、`examples/`、`benches/`，按需创建。编译资源归入 `src/`，专用测试数据随测试组织，共享参考数据使用根目录 `test-data/`。

性能基准入口与口径见 [BENCHMARK.md](BENCHMARK.md)。

### 新框架的接口边界

[有限作业契约](../../docs/job-execution-contract.md)说明本库与共同信号、类型化执行及完成证据的边界。宿主通过本库公开接口装配执行，并负责冻结输入、数据库、权限和发布。
