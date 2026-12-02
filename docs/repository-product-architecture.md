# Repository and product architecture

This is the target architecture derived from the Constitution, [ADR 0142](adr/0142-library-product-boundaries-and-independent-releases.md), [ADR 0150](adr/0150-product-layout-and-programmable-quant-assets.md) and [ADR 0152](adr/0152-unified-runtime-dual-kernel-operators-qlib-dag-and-wasm-plugins.md), and retains the flat Rust layout from [ADR 0149](adr/0149-flat-rust-library-layout.md).
It defines ownership, not implementation progress. Existing paths in development maps describe current source until their
atomic migration; this document does not claim that target paths or release guards already exist.

## Repository structure

[ADR 0155](adr/0155-unified-json-schema-and-wasm-plugin-host.md) 确定新增薄 `crates/json`、在 `contracts/json/` 集中结构契约，并在有效消费者迁移后清退 `metadata-json` 与 `integration-contract`。全插件目标统一为由 `wasm-host` 承载的 WASM，I/O 能力由显式宿主端口授予。下列现有目录不代表上述迁移已经完成。

```text
Cargo.toml / Cargo.lock                 one root workspace and development lock
crates/                                 one directory per reusable Rust library
  domain/  clock/  event/  calculation/  strategy/
  market-data/                          pipeline, state and delivery
  market-data-construction/             independent construction rules
  order/  position/  account/  strategy-ledger/  risk/
  fee/  settlement/  margin/  broker/  broker-virtual/  execution/
  integration-contract/  metadata-json/  runtime/
  operators/                            certified Rust operators
packages/
  frontend/                            official Web UI
plugs/                                 market rules, brokers, data sources (Rust preferred, Python second)
contracts/                             canonical versioned Product and cross-boundary protocols
deploy/  scripts/                       deployment and engineering tools
```

Each library directory uses its responsibility name, with a Cargo package name prefixed by `onlyalpha-` and Rust source in
`src/`. Kernel membership follows semantic ownership and dependency direction. SQLite, Python process/transport and
Provider dependencies stay outside the Kernel. Concrete Rust plugins use their own `src/` under `plugs/`. Each independently
deployable unit requires a distinct lifecycle, resource, fault or upgrade boundary.

仓内依赖从产品和插件指向基础库。`crates/` 中的库只依赖 `crates/` 成员提供的仓内实现。宿主和具体插件通过公开端口参与装配；涉及工件身份时，由装配方提供可核验的资源描述。各类 Cargo 目标和非 Cargo 引用的约束见[工程指南第 2 节](../AGENTS.md#2-架构边界与工程目录)。

BACKTEST 和 SIM 共用的确定性模拟场所由 [`broker-virtual`](../crates/broker-virtual/README.md) 提供，真实券商协议适配器由 `plugs/` 中的插件实现。插件职责、实际装配限制及发行单元对应关系见[插件能力与历史边界](plugin-capabilities.md)。

Backend 实现已退役。目标产品宿主负责权限、正式 API、持久化和生命周期；量化计算与交易执行由 `OnlyAlphaRuntime` 提供。

### Rust 库的内部目录与说明

`crates/<lib>/` 只允许以下一级目录，按需创建，不要求空目录占位：

| 目录 | 职责 |
|---|---|
| `src/` | 库实现、随模块组织的单元测试及编译所需资源 |
| `tests/` | Cargo 集成测试及专用测试数据、辅助代码 |
| `examples/` | 使用公开接口的可运行示例 |
| `benches/` | Cargo 性能基准及专用数据 |

每个库的独立单元测试文件统一集中在 `src/tests/`，按被测职责命名；专用辅助文件放在
`src/tests/support/`，不再为每个业务模块创建物理测试目录。内联单元测试无需拆出。
测试文件仍由原业务模块挂载，保留原测试模块名与 `#[cfg(test)]`，通过精确 `#[path]` 引用保持逻辑模块归属和
私有访问能力；不得为移动测试而扩大公开接口，也不得改为统一从 `lib.rs` 挂载而改变所属模块。
现有供集成测试复用的辅助文件保留原归属；仅供私有单元测试使用的文件一并集中，不能借辅助目录保留私有测试用例。`src/tests/` 是库内部单元测试；库根 `tests/` 是 Cargo 集成测试目标，属于工程的功能测试。测试分类与入口见 [工程指南](../AGENTS.md#4-测试与验收)。

`Cargo.toml`、`README.md` 等必要文件位于库根目录。多个库或工程共享的参考数据仍位于根目录
`test-data/`，不因内部目录约束复制。Domain 的固定 TZif 资源及许可位于
`crates/domain/src/resources/tzdata/2026.3/`，随实际使用它的库编译。

每个库的中文 `README.md` 必须包含五个非空二级章节：目的与职责、边界与依赖、公开接口、状态与生命周期、
使用与验证。内容明确负责与不负责的范围、事实归属、输入输出、主要公开模块/类型/trait/函数、错误及约束、
直接依赖和适用的持久化恢复语义，并链接实际 Rust 公开入口。没有状态或持久化能力时明确说明。
README 是职责和调用导航，详细签名以源码及 Rust 文档为准，不创造另一份正式契约或验收 Authority。
修改公开接口时同步维护 README。产品目录现保留 Frontend。Agent 通过正式 API 操作，依赖服务的产品流程暂停。发行元数据见[发行规则](release-versioning.md)。

## Root Python source retirement

The owner freezes root `src/` as of 2026-10-29, including uncommitted changes. Its final state is deletion, not a permanent
Python reference/backend tree. This concerns root `src/`, not Rust `crates/**/src/` or Product `packages/**/src/` directories.
No new files or implementation/functionality may be added under the legacy root. Only deletion and the minimum consumer/import
rewiring required to retire existing implementations are allowed there. Backend gaps and fixes belong directly to their Rust owners.

For each complete capability, migrate real consumers and valid independent assertions, verify the affected closure, then remove
obsolete Python implementation, exports, dependencies, entry points and build/deployment wiring. Relocation alone is not migration;
Python business hidden behind an SDK, worker, plugin or forwarding facade does not satisfy the target. Still-required consumers
must migrate before deletion; they do not justify expanding legacy implementations.

Python remains permitted only for plugin or tooling implementations that retain their own boundary; factor and strategy
authoring is no longer a Python boundary (ADR 0152). Their source must reside in the appropriate `packages/`, `plugs/` or `scripts/`, never back in root
`src/`. This creates no extra release line and does not transfer backend Authority or recovery into Python. Completion requires
root `src/` absent and no active runtime/install/test/build/deploy/discovery dependency on that tree. Exact archived artifacts remain
subject to their original contracts. AGENTS.md §2 governs execution and acceptance; this section owns target placement.

## Library and module boundaries

| Boundary | Responsibilities and allowed direction |
|---|---|
| Domain | Canonical values; no Runtime, backend, DB, network or concrete plugin dependency |
| Predicates, Clock, Event, Calculation, Strategy | Retain their owning semantic contracts and explicit lower-layer dependency closures |
| Operators and Indicators | Dual-kernel operator registry (`VectorKernel` / `EventKernel`) with equivalence certification; indicators and factors compose certified operators only, with no hand-written rolling state or Python authoring |
| Market Data and Market Data Construction | Preserve construction/value reuse without forcing plugin/Strategy consumers to import Pipeline or process code |
| Order/Position/Account/Ledger/Risk/Fee/Settlement/Margin/Broker | Separate component owners; no direct mutation of another owner's private state |
| Execution | Pure planning and ordered commit/recovery coordination through owning ports; no concrete persistence/venue driver |
| Integration and metadata libraries | Shared SPI, exact normalization/fingerprints; never depend on Product business |
| Runtime | The sole abstract facade `OnlyAlphaRuntime`: research vector engine, unified Backtest/SIM/LIVE event engine, deterministic snapshot/replay and typed ports; no HTTP, authentication, storage driver or Product admission |
| Plugins | Concrete external rules and algorithms through public contracts; no backend-internal dependency |

Calculation parameters, graph, registry and recovery remain internal modules of Calculation. Allocation/reservations/valuation
remain with their appropriate Position/Account/Risk owners; performance remains with its owning Account/Ledger/Execution
contract. Do not extract generic reservation, checkpoint, recovery or worker-manager crates merely because names recur.

Backend's `transport` calls Application Commands/Queries; it does not bypass them to mutate DB/Kernel state. Backend is a thin product shell: it assembles ports and supervises lifecycle but does not own quantitative calculation, factor/strategy semantics, a second research or backtest driver, or a second trading event loop (ADR 0152). Product persistence
implements owning business storage without exposing databases as cross-node integration APIs. `execution` assembles library
ports; `workers` coordinates existing Run/Attempt/Generation authorities rather than creating another status or binding store.
Bootstrap owns configuration and construction. Agent clients use the formal API, and client-side provenance does not grant
backend authority. Reusable libraries never import backend modules. Internal library targets for binary reuse do not create
separate release units or external control APIs.

## Processes and lifecycle

原产品进程及其服务和 Worker 角色已退役。未来的产品宿主仍须在资源、安全和生命周期边界内监督获准的工作，避免重复认领或重复派单。

API/control remains responsive during bounded execution load. Execution workers claim only work admitted to their exact
implementation/Generation. Agent clients use the formal versioned API.
External IO plugins (broker and data source) target the controlled I/O WASM profile in ADR 0155, loaded by wasm-host
through versioned WIT. The composition supplies actual I/O, credentials and durable-owner ports; pure computation
plugins keep zero external imports. A loaded component or capability declaration is not execution authorization.
Where another boundary genuinely requires a native child process, spawning/supervision belongs to its host;
the following child-drain rules apply to those real children, not to a parallel broker/data-source subprocess backend.
Checkpoint candidate reconstruction uses an explicit caller-supplied connector, not a hidden policy
inside library adapters. Failed kill/wait retains the same child and capacity until a positive join; explicit drain recovers
that owner without retrying work. New hosts bind their actual version and artifact bytes without rewriting immutable history.

Cross-process interactions use explicit contracts and owning durable admission/claim APIs, not arbitrary DB integration.
On crash, recover from existing durable facts/leases/reconciliation. Preserve cancellation, observation, UNKNOWN and risk
reduction; no blind retry, second order identity or inferred success. Deterministic fault tests cover API restart, worker
termination, child failures and interrupted durable boundaries. Role/permission checks precede claim and execution.

激活与回退仅影响新任务；已绑定的工作保留原工件、读取能力、事实及密钥。进程重启不能替代交接协议。

## 原工程职责与退役边界

前端位于 `packages/frontend`，交易语义归 [Runtime](../crates/runtime/README.md)。冻结回放通过 `OnlyAlphaRuntime::backtest` 进入同一交易主循环。行情、因子、策略和经济组件按各自公开接口装配。

旧 Backend 的服务端、私有算法客户端、Python SDK、随包资源和 Gateway v1 协议已退役，见 [ADR 0153](adr/0153-retire-gateway-v1.md)。正式业务准入、工件验证、Generation 的不可变工作绑定、数据库发布和恢复仍属产品宿主的职责。
Use one authoritative dependency description per actual installation closure; package metadata and deployment
must agree. Do not resolve latest packages on startup or use the host venv/node_modules as container dependencies.

不可变因子版本以声明式表达式加载，策略版本绑定 Python／Rust 回调的 WASM 工件或受信任 Rust 原生入口。正式运行通过工件、Catalog 和 Runtime Generation 契约绑定所用版本。使用已注册算子的表达式可以在同一进程加载。

Changing bundled
plugin or executor content requires the owning release. No algorithm child may own backend Product stores, Commands,
trading state or Generation selection.

现有 Rust 库、前端和插件按各自发行边界绑定精确源码、工件、锁文件、工具链和目标平台。Frontend/backend
compatibility requires API-contract evidence for declared
combinations, not matching version numbers. See
[release versioning](release-versioning.md) for metadata, tags and refusal rules.

Every selected Rust migration includes removal of obsolete Python code when its actual callers and semantic/product/recovery
gates permit. Preserve independent expected vectors and fault/replay assertions; delete obsolete dual-implementation-only
wiring after replacing its useful assertions. Retain the minimal Python algorithm API where still genuinely needed, not an
entire second Kernel. Exact historical artifact/readers remain under their owning contracts, without new legacy loaders or
source shims. [The work program](repository-migration-work-program.md) defines sequencing and required proofs; it does not
declare a module migrated or authorize deletion by directory name.

## 内置算子、指标与因子表达

目标架构（[ADR 0152](adr/0152-unified-runtime-dual-kernel-operators-qlib-dag-and-wasm-plugins.md)）中，`crates/operators`
是唯一算子底座。每个原子算子声明算子 ID、版本、输入／输出类型签名、warmup、null／除零边界、资源预算与确定性
数值规范，并成对实现 `VectorKernel`（列式批处理，可 SIMD 并预留异构后端）与 `EventKernel`（增量状态机，含
`capture_state`／`restore_state`）。每个算子必须通过独立数值 golden、`VectorKernel == EventKernel` 逐点等价、
多前缀因果性、warmup／null 边界及检查点恢复后缀一致认证。

金融指标以声明式因子资产发布，并与其他因子共用编译和执行入口。公式只能组合已认证算子，滚动状态和分段状态由算子内核负责。TA-Lib 公式按技术指标、K 线形态和统计函数分别收录在 `examples/tb-lib/indicator/`、`examples/tb-lib/pattern/` 和 `examples/tb-lib/statistic/`。每份因子输出一个信号，多路输出使用组清单。[ADR 0154](adr/0154-declarative-indicator-factors.md)
因子与 Research 评估标签使用声明式因子表达式编写，解析为类型化算子 DAG 与紧凑指令流：`FactorExpr` 在编译期
拒绝前视偏移 `Ref($x, n)`（`n < 0`）及账户、仓位、资金、成交等非确定输入，通用于 Research、Backtest、SIM、LIVE；
`TargetExpr` 仅用于 Research 评估标签，禁止进入交易路径。不可变版本绑定规范化表达式、算子注册表版本、精确参数、
数值规范与认证证书。

[工程指南 §2.2](../AGENTS.md#22-因子和策略)规定单个因子声明一个标量信号。多个相关信号分别声明为因子，由 `<组名>.group.json` 组合。Calculation 的[因子资产和组清单读取入口](../crates/calculation/README.md#声明式因子表达式与双模式执行器)负责校验文件名和结构，计算定义读取入口校验单输出端口。

数值规范沿用 `DECIMAL28_HALF_EVEN_Q12_V1`：每步十进制运算 28 位有效数字、HALF_EVEN 舍入，输出量化 12 位小数，
零统一为正零；平方根和自然对数使用精确整数比较或可证明的上下界；截面汇总采用冻结平面的规范 Instrument 顺序。
禁止以二进制浮点或运算重排改变结果，也不得据此修改资金、数量或 Ledger 的所属精度。截面算子要求调用方证明同一
事件时刻的完整规范平面，时间序列不能冒充截面。

已注册算子的定义、实现清单与执行工件绑定见[计算库](../crates/calculation/README.md#原生计算适配器)。正式运行必须核实宿主提供的工件身份。旧 Python AST 因子接口的历史背景见 [factor-program.md](factor-program.md)。

## Research／回测存储与信号边界演进

[ADR 0151](adr/0151-postgresql-business-publication-and-memory-work.md)及[有限作业契约](job-execution-contract.md)明确新框架：业务发布／控制／正式内容在PostgreSQL，K线实体在ClickHouse，有限作业未发布过程在内存；业务SQLite／文件Source退役。Runtime提供typed会话与纯持久化port，具体PostgreSQL接线属于Backend。原表中Runtime的store/replay职责不要求保留旧介质或逐Bar恢复。

Research 与交易共用同一套因子表达式定义与双内核算子语义：Research 以 `FactorExpr` 在冻结列式切片上向量化计算，Backtest／SIM／LIVE 以同一因子的 `EventKernel` 进入统一事件主循环，逐点结果一致。Research 不绑定策略修订或信号图；只读仓位、资金、风险和买卖意图属于后续交易环节。因子表达式解析、静态因果校验与数值执行均由 Rust 拥有，不再提供 Python 因子编写前端。开发阶段所有任务不提供历史代码、接口或开发数据兼容；不兼容开发状态直接成套删除并按当前契约初始化，不增加旧格式读取或迁移层。当前版本事实和恢复不变量仍须验证，不能用清空数据代替修复。实现与验证以当前源码和实际证据为准。
