# Repository and product architecture

This is the target architecture derived from the Constitution, [ADR 0142](adr/0142-library-product-boundaries-and-independent-releases.md), [ADR 0150](adr/0150-product-layout-and-programmable-quant-assets.md) and [ADR 0152](adr/0152-unified-runtime-dual-kernel-operators-qlib-dag-and-wasm-plugins.md), and retains the flat Rust layout from [ADR 0149](adr/0149-flat-rust-library-layout.md).
本页说明长期职责和目录归属。[ADR 0157](adr/0157-rust-backend-root-layout.md) 记录 Rust Backend 一期的根目录安排，ADR 0150 记录原产品目录决定。

## 工程基本准则

以下准则适用于产品、插件、构建和测试工具，遵循项目宪章的[插件边界](../PROJECT_CONSTITUTION.md#7-plugin-boundary)和[基础设施边界](../PROJECT_CONSTITUTION.md#11-infrastructure-boundary)。

1. **Docker 只提供运行环境。** 它可以承载构建、测试、部署和依赖服务。业务逻辑、资源监控和任务状态归 OnlyAlpha 管理。Docker 镜像可以封装发行件，镜像标签、容器标识和退出码不能代替工件身份、作业结果或交易事实。
2. **后端发布 Rust 编译的原生可执行文件，插件发布编译好的 WebAssembly 二进制。** 按目标操作系统和架构构建 `OnlyAlpha`。独立插件以 `.wasm` 交付，由 `wasm-host` 按版本化 WIT 契约核验并加载。使用方无需现场编译源码。内置算子和声明式资产保留各自的归属。工件版本、摘要和来源见[发行规则](release-versioning.md)。
3. **所有资源监控均为工程内部功能。所有监控和系统接口必须跨平台。** 工程统一定义指标含义、单位、作用范围、可用性和错误语义。进程生命周期、信号、时钟、文件和资源采集等平台差异封装在适配层。业务代码通过统一接口使用这些能力，不依赖 Docker 命令、特定系统工具或内核文件路径。容器上限和宿主余量须分别标识。
4. **优先复用成熟实现。** 可以引入跨平台第三方依赖，按[工程选型规则](../AGENTS.md#31-复用简化和选型)核对支持平台、许可、安全、维护和接入成本。各支持平台须验证同一接口的正常、缺失和失败行为。无法采集或能力不足时明确返回不可用及原因，禁止以零值或成功代替。必要的安全条件无法确认时停止受影响的操作，保留观察、对账和恢复能力。
5. **按影响范围验证。** 主要功能开发期先验证改动的行为、公开边界及受影响的调用方。按[测试规范](testing.md#日常开发)选择库、Backend、插件或对应专项。主线代码推送异步执行常规离线回归，重要集成节点核对跨模块行为。issue 和 release 专项须由负责人明确指定，Linux A/B 双映像验证归入 release。阶段验收与发行分别保留约定的覆盖要求。HTTP/OpenAPI 和 MCP 分别从正式入口验收，未接入时明确报告未就绪。普通编译、库单测和无凭据快测直接运行，不要求全机内存采样、固定编译并发或数据库锁。只在实际共享可变状态时隔离或互斥。受控任务按用途落实资源、权限和真实环境要求，局部结果不能抵扣正式验收。
6. **开发阶段只保留当前契约。** API、认证、配置或工件变更时，全部调用方同批切换，删除退役入口、兼容解析、别名、回退路径和失效示例。保留拒绝反例与审计记录。当前契约下的不同用途、原工作绑定和恢复证据仍须独立校验。[清退规则](../AGENTS.md#5-兼容发行与质量规则)
7. **以业务正确性决定验收条件。** 每条门槛明确事实、边界和正反例。把上游缺陷转为最小回归。合法交易历史按段保存、按帧交接、按原件独立复演。样本大小、诊断预算和性能目标不限制累计交易。按[工程指南](../AGENTS.md#4-测试与验收)复用不可变输入和同条件证据，局部修复先验证受影响范围。

具体部署目标和实际验证范围见[部署说明](deployment.md)。单个平台的验收结果只证明该平台的行为。

## Repository structure

本仓库面向后端研发。Rust 工程使用根目录的 Cargo workspace。下方列出当前目录和 Backend 一期规划中的目录。[ADR 0155](adr/0155-unified-json-schema-and-wasm-plugin-host.md) 确定由 `crates/json` 提供统一 JSON 读写，适用的正式对外 JSON Schema 集中在 `contracts/json/`。插件由 `wasm-host` 按 WIT 装载与核验。I/O 能力通过显式宿主端口授予。

```text
Cargo.toml / Cargo.lock                 root workspace and onlyalpha package, one development lock
src/                                    Rust Backend for the OnlyAlpha binary (phase one)
crates/                                 one directory per reusable Rust library
  domain/  clock/  event/  calculation/  strategy/
  market-data/                          pipeline, state and delivery
  market-data-construction/             independent construction rules
  order/  position/  account/  strategy-ledger/  risk/
  fee/  settlement/  margin/  broker/  broker-virtual/  execution/  analytics/
  wasm-host/  wasm-guest/  json/  runtime/
  operators/                            certified Rust operators
plugs/                                 market rules, brokers, data sources (Rust preferred, Python second)
contracts/                             external JSON Schema and versioned plugin WIT
examples/                              factor, strategy and backtest examples
database/  deploy/                      SQL migrations and development database configuration
tests/                                 Backend tests by entry point (api, mcp, issue, release) and shared support
test-data/                             shared test reference data
tests-data/                            planned Backend-only fixtures (phase one)
scripts/                               test entry points for libraries, plugins and Backend
```

Each library directory uses its responsibility name, with a Cargo package name prefixed by `onlyalpha-` and Rust source in
`src/`. Kernel membership follows semantic ownership and dependency direction. SQLite, Python process/transport and
Provider dependencies stay outside the Kernel. Concrete Rust plugins use their own `src/` under `plugs/`. Each independently
deployable unit requires a distinct lifecycle, resource, fault or upgrade boundary.

仓内依赖从产品和插件指向基础库。`crates/` 中的库只依赖 `crates/` 成员提供的仓内实现。宿主和具体插件通过公开端口参与装配；涉及工件身份时，由装配方提供可核验的资源描述。各类 Cargo 目标和非 Cargo 引用的约束见[工程指南第 2 节](../AGENTS.md#2-架构边界与工程目录)。

第三方注册表依赖的精确版本和默认特性开关集中在[根清单](../Cargo.toml)的 `[workspace.dependencies]`。根包、库和插件通过 `workspace = true` 继承。各包在实际使用处指定额外特性、可选性、依赖类别和目标条件，避免把宿主能力带入 WASM。仓内依赖仍在调用方声明相对路径。

BACKTEST 和 SIM 共用的确定性模拟场所由 [`broker-virtual`](../crates/broker-virtual/README.md) 提供，真实券商协议适配器由 `plugs/` 中的插件实现。插件职责、实际装配限制及发行单元对应关系见[插件能力与历史边界](plugin-capabilities.md)。

产品宿主负责权限、正式 API、持久化和生命周期，量化计算与交易执行由 `OnlyAlphaRuntime` 提供。版本化 HTTP API 供 CLI 和 UI 调用，OpenAPI 契约从实际路由生成。MCP 只登记获准的研究和回测工具。两种入口共用应用层的准入、权限和业务操作，JSON 读写采用统一的 `onlyalpha-json` 边界。本期目标限于现货和永续合约的因子研究及回测。

根 `Cargo.toml` 同时声明 workspace 与 Backend 包 `onlyalpha`，二进制名为 `OnlyAlpha`，源码在根 `src/` 按职责划分。当前 `cli` 提供帮助、版本、常驻和单批执行入口及参数错误退出，测试位于 `tests/issue/test_cli_*.rs`，通过 `python3 scripts/func_tests.py --package onlyalpha --test cli` 运行。`storage` 负责 PostgreSQL 和 ClickHouse 接线，Runtime 通过公开端口装配。[HTTP、OpenAPI 和 MCP](architecture/product-transport-contracts.md)复用正式应用入口。

### Web 工程与宿主边界

新 Web 获准后与 Rust Backend 共用 Git 仓库，独立位于根目录的 `web/`。Node.js LTS 与 pnpm 仅用于前端开发和构建，Web 产出静态资源。Rust 使用 Cargo。两端独立管理依赖与发行身份，共用版本化的公开契约。不得从基础库引用 Web、宿主或插件实现。

人经 Web 使用正式 API，研究 Agent 经获准的 MCP 工具使用同一应用层能力。查询与业务命令采用 HTTP，连续推送按需增加 WS。Web 不读取内部数据表、执行检查点或控制 Worker。具体入口见[产品传输契约](architecture/product-transport-contracts.md)，目标结构、生成与恢复规则见[工作台设计](architecture/web-workbench.md)。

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
修改公开接口时同步维护 README。Agent 经正式 API 工作。依赖运行服务的能力按已批准的一期范围分批接入和验证。发行元数据见[发行规则](release-versioning.md)。

## 编写语言与宿主职责

Python 可用于职责明确的工具和经正式边界承载的插件实现。因子以声明式表达式编写，策略作者可使用 Python 或 Rust 回调，实际工件遵循 [ADR 0152](adr/0152-unified-runtime-dual-kernel-operators-qlib-dag-and-wasm-plugins.md) 和现行开发指南。示例放在 `examples/`，通过正式公开入口使用相应组件。实施和验收适用 [工程指南](../AGENTS.md#2-架构边界与工程目录)。

## Library and module boundaries

| Boundary | Responsibilities and allowed direction |
|---|---|
| Domain | Canonical values; no Runtime, backend, DB, network or concrete plugin dependency |
| Clock, Event, Calculation, Strategy | Retain their owning semantic contracts and explicit lower-layer dependency closures |
| Operators | Dual-kernel operator registry (`VectorKernel` / `EventKernel`) with equivalence certification. Indicators and factors are declarative expressions over certified operators. |
| Market Data and Market Data Construction | Preserve construction/value reuse without forcing plugin/Strategy consumers to import Pipeline or process code |
| Order/Position/Account/Ledger/Risk/Fee/Settlement/Margin/Broker | Separate component owners; no direct mutation of another owner's private state |
| Execution | Pure planning and ordered commit/recovery coordination through owning ports; no concrete persistence/venue driver |
| [JSON](../crates/json/README.md) | Shared strict JSON decoding, canonical encoding and validation of applicable external JSON Schema. Semantic identities are defined by their owning components. |
| [WIT](../contracts/wasm/) and [WASM host](../crates/wasm-host/README.md) | WIT defines versioned component interfaces. The host verifies and loads artifacts and enforces resource and I/O boundaries. |
| Runtime | The sole abstract facade `OnlyAlphaRuntime`: research vector engine, unified Backtest/SIM/LIVE event engine, deterministic snapshot/replay and typed ports; no HTTP, authentication, storage driver or Product admission |
| Plugins | Concrete external rules and algorithms through public contracts; no backend-internal dependency |

Calculation parameters, graph, registry and recovery remain internal modules of Calculation. Allocation/reservations/valuation
remain with their appropriate Position/Account/Risk owners; performance remains with its owning Account/Ledger/Execution
contract. Do not extract generic reservation, checkpoint, recovery or worker-manager crates merely because names recur.

[`analytics`](../crates/analytics/README.md) 根据调用方提供的类型化权益观测和周期收益计算派生指标。Account 与 Strategy Ledger 保留各自的金融事实归属，Execution 验证运行来源。Backtest Result 的分析消费层可以复用公式。见 [ADR 0156](adr/0156-financial-performance-analytics.md)。

In the target Backend, `transport` calls Application Commands/Queries through the application layer. Backend is a thin product shell: it assembles ports and supervises lifecycle but does not own quantitative calculation, factor/strategy semantics, a second research or backtest driver, or a second trading event loop (ADR 0152). Product persistence
implements owning business storage without exposing databases as cross-node integration APIs. `execution` assembles library
ports; `workers` coordinates existing Run/Attempt/Generation authorities rather than creating another status or binding store.
Bootstrap owns configuration and construction. Agent clients use the formal API, and client-side provenance does not grant
backend authority. Reusable libraries never import backend modules. Internal library targets for binary reuse do not create
separate release units or external control APIs.

## Processes and lifecycle

一期按 [ADR 0159](adr/0159-linux-container-deployment-and-verification.md) 依据实际能力部署和验收，通用入口不预设操作系统或 CPU 架构。需要核对实际映像、权限隔离、信号或进程回收的操作，由相应平台适配实现并提供实测证据。缺少适配时只停止依赖它的操作。开发复用本机已有的 PostgreSQL 和 ClickHouse，开发 Compose 只托管这两项服务。构建和发现无凭据，部署签发、业务、计算和独立观察按用途隔离。容器重启与副本不能改变原 Run 的归属或单写会话。

根包同时提供[常驻宿主和单批 Worker](cli.md#常驻宿主与批处理)。两者使用同一调度器认领研究、现货下一开盘回测及[现货和 USD-M 线性永续分钟回测](job-execution-contract.md#双市场分钟回测的冻结与交接)，监督计算进程、续租、处理取消并复核候选。父端无法独立复算时保留原尝试和进程证据，停止派发并等待按原身份查证。完整候选经原控制会话[原子发布](postgresql-job-publication.md)，后台可按原 Run 独立读回。产品宿主须在资源、安全和生命周期边界内监督获准的工作，防止重复认领或重复派单。阶段验收仍按[存储计划](superpowers/plans/2026-12-10-backend-stage-3-storage.md#34-原子发布与独立读回)单独取证。

[内存管理](../src/memory.rs)在 Worker 控制宿主内协调逻辑字节额度。[作业资源](../src/worker/job_memory.rs)从重开原件前开始预留，随排队输入、监督任务和未发布候选移交。双槽并发许可、数据库执行权和内存预留分别核验。可重建缓存按领域管理，计算工作区按任务隔离，交易运行状态继续由 Runtime 及各业务组件维护。详见[作业内存管理](job-execution-contract.md#作业内存管理)。

研究受理与 Worker 重开原件时都保留[输入失败原因](job-execution-contract.md#生命周期和失败分类)。单项超限不得裁剪样本，宿主临时容量不足时延后准备。已确认的发布可在原获胜许可下复核幂等性。提交结果未知时撤销不确定的会话，按原 Run 查证，禁止重发。任务进度、子进程正常退出和缓存命中均不能证明发布成功。

按批接管时，受理宿主释放单写锁后由 Worker 接管。[4.1 常驻服务](superpowers/plans/2026-12-25-backend-stage-4-service.md)由同一控制宿主托管[应用用例](../src/admission/application.rs)和作业，复用现有计算子进程。网络传输和浏览器不持有写会话，放弃等待不取消已受理任务。按[控制调度约束](adr/0158-worker-heartbeat-and-control-session.md)保留唯一写会话、续租和收尾时隙，限制等待的普通请求。耗时的行情读取和输入装配在写事务外完成，短事务内重新确认授权、修订、冻结绑定及执行代际。按[产品传输契约](architecture/product-transport-contracts.md)分别查询原提交、Run 与当前 Attempt、指定发布的内容。每次按主体和资源授权，状态查询不读取完整报告，不另建任务状态表。由[工作绑定](../src/runtime_generation/work.rs)在本机追加前后核实原件与完整台账。只有同宿主对其他工作的合法绑定和释放可以更新在途作业的台账文件引用。外部替换、激活变化或本工作被释放仍令原证明失效。已登记的现货验证持有退出证据直至取得普通位置收尾。普通请求、输入准备和报告读取各有上限，资源不足不得裁剪样本或占用续租与收尾位置。正式服务只暴露已核验的执行能力，双市场整日模型在第五阶段接通。

The target control API must remain responsive under bounded execution load. Execution workers may claim only work admitted to their exact implementation/Generation. Agent clients use the formal versioned API.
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

## 运行与交付边界

交易语义归 [Runtime](../crates/runtime/README.md)。冻结策略回调的回测通过 `backtest_callback` 进入统一交易主循环，自行装配端口的调用方使用 `backtest_with_ports`。完整接入方式见 [Rust 回测契约](rust-backtest-replay.md)。

正式业务准入、工件验证、Generation 的不可变工作绑定、数据库发布和恢复仍属产品宿主的职责。
每个独立工程维护自己的依赖清单与锁文件。部署使用与发行元数据一致的工件，启动时不解析最新依赖，不从宿主机的虚拟环境或 `node_modules` 加载容器依赖。

不可变因子版本以声明式表达式加载，策略版本绑定 Python／Rust 回调的 WASM 工件或受信任 Rust 原生入口。正式运行通过工件、Catalog 和 Runtime Generation 契约绑定所用版本。使用已注册算子的表达式可以在同一进程加载。

随包插件或执行器发生变化时，由所属发行单元更新。算法子进程不得拥有产品存储、命令、交易状态或 Generation 选择权。

Rust 库和独立交付的插件按发行边界绑定精确源码、工件、锁文件、工具链和目标平台。未来声明客户端与产品宿主的兼容组合时，须提供正式 API 契约的验证证据。发行元数据、标签和拒绝条件见[发行规则](release-versioning.md)。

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

已注册算子的定义、实现清单与执行工件绑定见[计算库](../crates/calculation/README.md#原生计算适配器)。正式运行必须核实宿主提供的工件身份。构建与认证见[因子程序](factor-program.md)。

## Research／回测存储与信号边界演进

[ADR 0151](adr/0151-postgresql-business-publication-and-memory-work.md)及[有限作业契约](job-execution-contract.md)明确新框架：业务发布／控制／正式内容在PostgreSQL，K线实体在ClickHouse，有限作业未发布过程在内存；业务SQLite／文件Source退役。Runtime提供typed会话与纯持久化port，具体PostgreSQL接线属于Backend。原表中Runtime的store/replay职责不要求保留旧介质或逐Bar恢复。

Research 与交易共用同一套因子表达式定义与双内核算子语义：Research 以 `FactorExpr` 在冻结列式切片上向量化计算，Backtest／SIM／LIVE 以同一因子的 `EventKernel` 进入统一事件主循环，逐点结果一致。Research 不绑定策略修订或信号图；只读仓位、资金、风险和买卖意图属于后续交易环节。因子表达式解析、静态因果校验与数值执行均由 Rust 拥有，不再提供 Python 因子编写前端。开发阶段所有任务不提供历史代码、接口或开发数据兼容；不兼容开发状态直接成套删除并按当前契约初始化，不增加旧格式读取或迁移层。当前版本事实和恢复不变量仍须验证，不能用清空数据代替修复。实现与验证以当前源码和实际证据为准。
