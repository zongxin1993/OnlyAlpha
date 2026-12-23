# OnlyAlpha Architecture

本文说明依赖方向与事实归属。目录和工程职责见[仓库与产品架构](repository-product-architecture.md)，产品接口见[传输契约](architecture/product-transport-contracts.md)。历史模型中的类名、阶段号、路径和版本只说明决策背景，不是现行入口。

## Repository taxonomy and protocol boundary

```text
人 → Web 工作台 → 版本化 HTTP 命令与查询，按需订阅 WebSocket
研究 Agent → 正式 API 或获准的 MCP 工具
                         ↓
Rust Backend → 应用层准入、权限、持久化、任务及恢复
                         ↓
OnlyAlphaRuntime → 研究计算或统一交易执行
                         ↓
公开端口 ← 宿主装配的市场、券商与数据源插件
```

根 Cargo workspace 组织 Rust 组件。根 `src/` 中的 Backend 已提供 [CLI](cli.md)、存储接线和 Worker。上述产品服务与[Web 工作台](architecture/web-workbench.md)是目标边界。旧产品包、Python 宿主和 Gateway v1 已退役。Web 获准后在同一仓库的 `web/` 独立构建。交易内核不依赖产品宿主、前端或具体插件。

Runtime 产品分类与迁移方向由 [ADR 0068](adr/0068-runtime-product-taxonomy-and-trading-semantic-equivalence.md) 决定；多市场
拓扑与异构生命周期由 [ADR 0080](adr/0080-multi-market-platform-and-heterogeneous-runtime-lifecycle.md) 决定；目标 Live
导入、人工操作和清仓控制由 [ADR 0081](adr/0081-live-genesis-manual-workload-and-liquidation-control.md) 决定。任何“目标”
描述都不是实现完成声明。

## 1. Architecture Principles

OnlyAlpha 在同一仓库内维护 Rust 基础库、产品宿主与插件。以下 Engine 表示宿主对实例的装配职责，同一交易实例的可变经济状态归 Runtime。

核心不变量：

```text
One Engine → Multiple Runtime

One Engine → Concurrent Heterogeneous Runtime Sessions

One Trading Runtime → One Account + One Market Product + One Currency

Trading Runtime → Mutable Trading Authority Owner

One Domain → One Write Authority

Planner Calculates → Projection Installs

Commit Fact First → Project State Second

Historical Fact Immutable → Forward Recovery Only

Market Identity Is Evidence → Not Execution Permission

Runtime Type != Execution Permission

Unsupported or Ambiguous → Fail Closed
```

OnlyAlpha 是多市场平台：Domain 定义跨市场 canonical vocabulary，具体市场制度由 Market Product Plugin 拥有。Research 为研究
效率服务；Backtest、Sim、Live 为 Trading Semantic Equivalence 服务。架构复用不能产生第二套经济真值，也不能迫使 Research
经过 formal Trading Kernel。

## 2. Engine / Runtime Model

计算与交易执行统一经 [OnlyAlphaRuntime](../crates/runtime/README.md) 门面。Backend 固定执行输入和工件，管理准入、装配、生命周期与持久化。执行 Worker 在获准的任务和尝试下运行。正式结果由宿主按[发布契约](postgresql-job-publication.md)核验和提交，查询读取获准的事实。Worker 产出的内存候选不能充当正式发布。

研究执行纯因子向量计算。回测、模拟和实盘复用同一事件主循环与经济状态机，事件源和时钟、券商两类端口承载模式差异。产品宿主不复制主循环，不直接改写订单、账户或仓位。原 Python `OnlyEngine` 装配类不再提供产品入口。

独立启停仍是多实例产品宿主的设计目标。有限 Research 或 Backtest 完成后，其他 SIM 或 LIVE 实例继续按各自的授权和生命周期运行。跨实例结果和诊断仅提供只读汇总。

## 3. Runtime Product Taxonomy

唯一目标 Runtime vocabulary：

| Runtime | Data | Execution | Clock | Broker | Lifecycle |
|---|---|---|---|---|---|
| Research | Historical | Vectorized / Batch | Research Job range | None | Finite |
| Backtest | Historical | Event-driven | Backtest Clock | Virtual Broker | Finite |
| Sim | Realtime | Event-driven | Live Clock | Virtual Broker | Streaming |
| Live | Realtime | Event-driven | Live Clock | Real Broker | Streaming |

`PAPER/SHADOW` 不是正式 Runtime vocabulary，不得作为 alias 或 wrapper 返回。Streaming phase 由唯一 controller 拥有；diagnostic
projection 不得反向驱动控制流，Recovery timeout 只作为 stuck-operation watchdog。具体决定见
[ADR 0077](adr/0077-streaming-recovery-verification-and-diagnostics.md)。

## 4. Research Runtime

研究使用历史数据执行有限的向量计算。它不执行策略回调，不拥有交易账户、仓位、订单、券商、风险预占或持久交易事务。输入版本、报告和正式发布由各自的持久化边界管理。

```text
冻结数据、计算定义和统计计划
→ 声明式因子与独立评估标签
→ 向量计算与研究统计
→ 结果核验和正式发布
→ 获准的查询与展示
```

研究可以复用市场数据、标的、日历和因子定义。一个因子只输出一个标量。交易侧通过相同冻结定义的事件内核计算，逐点结果必须一致。

当前[研究统计库](../crates/research-statistics/README.md)根据输入和统计计划输出客观报告。参数搜索、调优和因子优选由外层负责。

### 历史 Research 产品实现（P7–P8）

原产品曾实现 immutable Dataset Snapshot、batch/vectorized Calculation、Calculation Result、Research Job、Factor/Feature/Score、Sweep，
以及 Research-only Target/Forward Return、exact alignment、IC/Rank IC 和 immutable Statistics Result。统一 Factor semantic 仍以
`TIME_SERIES/CROSS_SECTION` 表达数学 execution shape，以 `RESEARCH/TRADING` 表达物理 backend；Runtime type 不进入 Factor identity。
Evaluation 只允许消费 verified Feature/Target Result，Evaluation → Feature dependency 在 Calculation Graph construction 时 fail closed。
RESEARCH Calculation backend provider 可以在一个 Worker process 生命周期内复用；`execute(definition, inputs)` 必须只由声明的
semantic inputs 确定，不能读取前一次 execution 留下的 mutable state。每次 execution 的 mutable state 只能是 `execute()` local，
或属于该次调用独占创建的对象。该 lifecycle contract 不新增 provider factory/session/pool，也不进入任何 semantic identity。
P7.11 已激活 finite Research Factory：Runtime 从 exact verified Dataset Snapshot 开始，按 Direct Job、Sweep、Statistics、Result、
Artifact 与 final verified load 顺序编排既有 authority，并使用 verified immutable authority + deterministic re-entry 恢复；不创建
Runtime checkpoint 或 workload semantic fingerprint。P7.8 已实现 composition-only immutable Research Result，P7.9 已实现只复制该 Result
精确选择的 Statistics rows、可脱离全部上游 Store 自验证的 immutable Research Artifact。P7.10 已在 Artifact 之上实现无状态、
transport-neutral Query Model/Service，原产品协议提供按精确身份读取的 GET 接口。Artifact 不是新的
Statistics 或 Research authority，Query Result 只是 ephemeral projection。P7.12 将 HTTP transport 独立升级为 schema v2，以 canonical
decimal string 表达纳秒和 cursor，并在原浏览器客户端通过 OpenAPI 类型和 Zod 校验映射为
`bigint`/exact Decimal text，URL 拥有 selection，TanStack Query 只拥有 disposable cache，Lightweight Charts 只消费显式 lossy projection。
Web 仅调用 same-origin read-only API，不读取 Artifact path/Parquet/Store，不访问或控制 Research Runtime。P8.2 已在 Runtime 外建立
PostgreSQL operational Scheduler/Worker：Run 是总体 intent/outcome，Attempt 是 lease-governed execution ownership/history；claim、heartbeat、
expiry 与 finalization 均为短事务并使用 exact Attempt/Worker fencing。Worker 重新 verified-load Dataset、复核 admission evidence，随后只经
`OnlyEngine → OnlyResearchRuntime` 执行。恢复不保存 semantic progress，而由新 Attempt 对既有 immutable authorities deterministic re-entry
与 verified reuse。`CANCEL_REQUESTED` 的 expired/no-ACTIVE recovery 不创建新 Attempt：Application reconciliation 从 resolved exact
Result Plan 对 Result + Artifact 做 non-mutating verified inspection，complete/absent/corrupt 分别原子投影为
`COMPLETED/CANCELLED/FAILED`；Scheduler 与 PostgreSQL adapter 保持 semantics-blind。P8.3 已在独立 Command/Application boundary 上
增加 UUID4 submission retry identity、PostgreSQL Run+submission 原子提交、Run exact read/keyset projection 与 cancellation CAS，并由
full Research API 组合独立 Artifact/Run Router；当时的 portable Artifact API 独立于 PostgreSQL。这些路由与浏览器实现均属于已退役产品。

ADR 0136 定义 calculation-only publication：Result Plan/Result V3 在同一 RESEARCH Runtime 中复用 Dataset、Job、Calculation Result
及 Execution Evidence，仅发布 exact Calculation/Graph/node/output series，不创建 Statistics、Candidate 或 Signal。每个 Calculation
必须有 publication membership；V1/V2 的非空 Statistics 合同与 identity 不变。独立 `RESEARCH_CALCULATION_V1` Artifact profile
复用 Scientific 物化/验证与 Query 投影，公开写入口从 verified Result 推导，拒绝 caller-authored rows。COMPLETED 必须同时满足
Result 和 Artifact final verification；失败或取消留下的 upstream facts 不构成完成证明，重入只允许 verified immutable reuse。

## 5. Trading Runtime

[ADR 0139](adr/0139-linux-first-rust-trading-kernel-migration.md) 记录了早期在 Linux Compose 中分模块替换 Python 内核的决策。当前 Rust 开发和验证环境见[工程指南](../AGENTS.md)。[迁移计划](rust-kernel-migration-work-program.md)保留当时的建设顺序。

Rust 基础库位于 `crates/`。策略作者接口和冻结回调执行见[策略契约](strategy.md)，开发与验证入口见[工程指南](../AGENTS.md)。

ADR 0139 section 1.2 defines module-oriented migration: audit Python first, then implement complete corresponding Rust functional
modules with independent library build/test and mechanically enforced dependency direction. The canonical Domain library belongs
under `crates/domain/`; Kernel consumers may depend on Domain, while Domain cannot depend on orchestration, Runtime,
Infrastructure adapters or concrete plugins. Internal primitive steps are not whole-module completion or Runtime admission.


早期迁移以 `src/onlyalpha/` 为评估范围。ADR 0141、0142 分别记录了后端语言和组件组织的决策。原 Backend 已退役；现行算子、指标和因子表达式的实现归属见 [ADR 0152](adr/0152-unified-runtime-dual-kernel-operators-qlib-dag-and-wasm-plugins.md)。


Backtest、Sim、Live 是 Trading Runtime。每个实例独占其 mutable trading authorities，并通过同一语义核心处理 Strategy、Market Rule、Risk、Reservation、Order、Broker facts、Transaction、Projection、Position、Allocation、Account、Ledger、Fee、Settlement、Result 和 Recovery。

现行 Rust 实现通过 [`TradingTask::run`](../crates/runtime/src/trading/task.rs) 调用同一 `TradingEngine::drive` 事件循环。有限回测使用冻结历史行情与虚拟券商，[回测入口](../crates/runtime/src/trading/backtest/playback.rs)完成输入消费后核验经济事实和场所原件。SIM 使用实时行情与虚拟券商，LIVE 通过真实券商端口装配。

### 历史 Python Runtime 结构（P6）

P6.0 曾将共享语义封装为 Runtime-neutral `OnlyTradingKernel`。Kernel 持有 Position、Allocation、Reservation、Account、Strategy Ledger、Settlement、Margin 与 Fee。`OnlyRuntime` 负责当时的身份、生命周期、插件资源和运行状态。旧实现的组合关系如下。

```text
OnlyBacktestRuntime ──→ OnlyTradingRuntimeFacade ──→ OnlyTradingKernel
        │
        └── OnlyBacktestDriver (historical plan / finite termination)

OnlyStreamingRuntime ─→ OnlyTradingRuntimeFacade ──→ OnlyTradingKernel
        │
        └── OnlyStreamingMarketDataDriver
            (subscription / worker / stop coordination)
```

`runtime/streaming` 不再导入或继承 concrete Backtest Runtime；`runtime/trading` 也不依赖 Backtest、Paper、Streaming、Live/Sim 或 `OnlyRuntimeMode`。Historical replay/checkpoint policy 仍由 Backtest facade/driver 组合，subscribe-first bootstrap、warmup/handoff、watermark/catch-up、live finalization 与 worker shutdown 仍在 Streaming facade/driver，均未进入 Kernel。

三者追求 Trading Semantic Equivalence，不追求 Driver Implementation Equivalence：

| Driver boundary | Backtest | Sim | Live |
|---|---|---|---|
| MarketData | Historical Replay | Realtime | Realtime |
| Clock | Backtest Clock | Live Clock | Live Clock |
| Broker | Virtual Broker | Virtual Broker | Real Broker |
| Lifecycle | Finite | Streaming | Streaming |

Runtime type 可以参与 Driver 选择、Runtime identity、planning/grouping 和 lifecycle composition，但不能决定经济能力、市场合法性或 Execution permission。Trading Kernel 只消费 normalized domain input、normalized broker facts、market instructions 与 economic context。Strategy 和交易经济逻辑不得按 Runtime type 分支。

P6.1 将 Runtime Control Plane 与 Trading Semantic Plane 固化为正式边界：

```text
Runtime Control Plane
Runtime type / Factory / Driver / Clock / Lifecycle / Operational status / Persistence identity
        │
        └── normalized Market Facts / Broker Facts
                         │
                         ▼
Trading Semantic Plane
Strategy / Market Policy / Risk / Reservation / Order / Execution / Transaction /
Position / Allocation / Fee / Settlement / Account / Strategy Ledger
```

`Runtime Type != Execution Permission`，`Lifecycle Command != Domain Fact`。`OnlyRuntime` 与 concrete Runtime
保留 product compatibility guard；`OnlyTradingRuntimeFacade`、Trading Kernel、Strategy-facing `OnlyRuntimeContext`
及交易经济包不读取 `OnlyRuntimeMode`。Position authority、Fee finality、compiled Market Rule identity 与 Durable
Execution Capability 均由显式经济 authority 决定。现行 Rust 交易主循环按 [ADR 0152](adr/0152-unified-runtime-dual-kernel-operators-qlib-dag-and-wasm-plugins.md#22-research-纯因子向量化--backtest--sim--live-统一事件主循环) 使用统一语义，实际覆盖以 [Runtime 公开接口](../crates/runtime/README.md)为准。

Streaming `STOP` 表示撤销未来处理权限，不是推进 market event time 或 flush pending market state。进入
`STOPPING` 后 Worker 不 drain inbound queue、不 close pending Live Bar，也不开始新的 MarketData processing/result
callback；未处理输入的 checkpoint/restart/gap recovery 仍属于后续阶段。

原产品曾接通 Backtest 持久化，以及 SIM 的实时虚拟券商、断线续接、检查点和跨进程重启。以上能力属于该阶段的产品实现记录。现行有限回测在 Rust 库内完成执行与核验，数据库发布、SIM／LIVE 跨进程恢复仍需宿主接入并验证。

## 6. Cluster / Strategy / Factor / Indicator

按 [ADR 0152](adr/0152-unified-runtime-dual-kernel-operators-qlib-dag-and-wasm-plugins.md) 和 [ADR 0154](adr/0154-declarative-indicator-factors.md)，指标以声明式因子表达，使用同一套类型化算子图。研究和交易复用因子定义。策略读取已绑定的因子及只读交易上下文。研究候选和[手工策略准备](manual-backtest-strategy-validation.md)均可按各自证据进入回测，手工验证不得冒充研究结论。

下文 Cluster 表示交易工作负载的隔离范围。

Cluster 是 Trading Runtime workload：

```text
One Strategy
+ Zero or more Factors
+ Indicator Scope
+ Subscription Scope
+ Strategy Ledger Scope
```

Cluster 是隔离容器，不是 Strategy，也不是 Research Job。它不拥有 Account/Position Manager、Broker 或 Clock，不访问其他 Cluster 私有 Order/Allocation/Ledger，不直接修改 Runtime state。

同一规范行情时间片先校验输入并推进冻结因子，再调用策略、换算订单意图并经市场规则和风控处理。研究标签不得进入策略可见上下文。

Indicator 和 Factor 提供计算值。Python／Rust 策略回调读取冻结因子和只读交易上下文，返回维持或目标决策。Runtime 将目标换算为 `OrderIntent`，Portfolio、Risk、Order 和经济状态继续由各自模块负责。正式策略身份由不可变修订绑定。[现行策略契约](strategy.md)

交易执行核对冻结版本所绑定的实现。研究来源的冻结须使用原运行关联的执行和等价证据，禁止用当前注册表重解释历史。手工来源须核对原验证、冻结关系与资格。只有已核验的不可变版本可进入对应执行流程，目录名、可变草稿或命令回执均不能证明资格。

### 6.1 Target LIVE Manual Workload

目标 `MANUAL` workload 只存在于 LIVE，与 Strategy Cluster 并列但不伪装成 Strategy。它拥有独立 workload identity、Allocation、
Ledger、operator provenance、permission 与 audit，mutable authority 仍由 Live Runtime 独占。人工订单从 authenticated
Application/API 经 Backend 进入同一 Market Rule、Risk、Reservation、Order、Broker、Durable Transaction 与 Ordered Projection
链。Backtest、Sim、Research 不接受产品级交互式人工交易。

## 7. Runtime Environment Composition

宿主按冻结配置核对时钟、事件源、券商、账户、市场规则、费用、标的资料及持久化绑定，向 Runtime 注入公开端口。仅允许复用语义相同且可共享的资源，保持实例身份稳定、生命周期独立。相同逻辑资源的绑定或指纹冲突时拒绝装配，不能创建第二个同名可变事实源。资源归属依据见 [ADR 0064](adr/0064-runtime-environment-composition-authority.md)。

## 8. Market Product Composition

市场相关制度由 `plugs/onlyalpha-market-*` 拥有，通用金融值和交易状态由 Rust 库负责。
当前源码职责与集成方向以[仓库与产品架构](repository-product-architecture.md)、[ADR 0150](adr/0150-product-layout-and-programmable-quant-assets.md) 及 [ADR 0152](adr/0152-unified-runtime-dual-kernel-operators-qlib-dag-and-wasm-plugins.md) 为准。
`onlyalpha-market-cn-ashare` 提供 Reference、PolicyCompiler 和 FeePack；`onlyalpha-market-crypto` 提供版本化现货规则输入。
插件提供规则不等于获准运行，正式权限、准入、风控和恢复仍由 OnlyAlpha 的所属组件负责。

市场规则表达标的、交易时段、价格和数量限制、仓位制度、卖空、结算与保证金等经济约束。
撮合、滑点、模拟流动性、延迟、成交计划与调度属于 Broker / Execution Simulation，不能混入市场规则。
市场规则、券商和数据源分别遵守插件边界，Core 不依赖具体服务商，也不在缺少规则时使用 Generic 回退。

旧 Python `onlyalpha-plugin-generic-t0-cash`（`GENERIC_T0_CASH@1`）已退役，当前不再通过
`onlyalpha.market_products` 自动发现或发行该插件。[ADR 0069](adr/0069-market-product-contract-and-composition-authority.md)
和 [ADR 0070](adr/0070-generic-t0-cash-market-product-and-canonical-market-ir.md) 保留原决策及历史身份。
`test-data/` 中已有场景、结果、恢复基线及其插件引用保持原字节；它们不代表当前可执行入口。
历史运行按原 Generation、manifest、SHA 和归档工件读取与校验，不通过当前源码重建旧实现。
原工件缺失、不可读或校验失败时保留明确失败，不使用现役插件或当前源码替代。

市场合法性与执行实现能力仍是两个 Authority：

Plugin-owned Reference 提供证券事实，Plugin-owned Compiler 提供版本化制度并在 evaluate 前解析最终 Session/Price/Quantity/Settlement policy。Execution Support 根据规范化 economic shape 判断 Kernel 是否支持，不根据市场名、Product ID 或 Runtime type 决定权限。

Market Fee Pack 与 Broker Fee Contract 是独立 authority；Order binding、fee resolution proof、order cumulative accrual 和 Fee Application Ledger 保持可审计。Market Rule Authority、Execution Support Authority、Fee Authority 与 Settlement Authority 不互相替代。

Market Product plugin 的存在不升级产品范围。`CN_A_SHARE_DURABLE_BACKTEST_V1` 只认证有限 Backtest surface，不代表完整 A 股市场、Sim 或 Live 稳定。

当前 Trading Runtime 产品拓扑只允许一个 Account、一个 resolved Market Product 和一个 Account currency。市场或币种不兼容的
Cluster 由 Planner 拆分到不同 Runtime；多市场通过同一 Engine 下多个隔离 Runtime 实现。跨市场 Result/Analytics/Artifact/Web
汇总不拥有交易写权限。单 Runtime 多市场、多币种、FX valuation、跨市场资金共享和组合保证金是未来新合同，不是当前隐含能力。

只有某市场的 Research、Backtest、Sim、Live 四种产品纵切面均由正式入口和认证证据闭环后，平台才能声明“正式支持该市场”。
有限、版本化的 Runtime 产品可以独立认证，但必须使用精确产品合同名称，不能扩大为整个市场支持声明。

## 9. MarketData Boundary

正式行情路径：

```text
DataSource
→ MarketData Inbound Queue
→ Sequence / Dedup / Gap / Quality
→ Audit
→ Pipeline
→ Cache / Aggregation
→ Runtime consumers
```

Historical 与 Realtime 复用 Domain Bar/Tick。历史数据由 Replay Service 推进 Backtest Clock；DataSource 不直接推进 Runtime 时间。只有成功进入正式 Pipeline 的数据可以推进 processed watermark。

SIM 的 product-neutral Streaming control plane 具备 subscribe-first bootstrap、isolated historical worker、Historical replay、
warmup、Historical-to-Live handoff、realtime queue、aggregation、continuity 和 ordered shutdown。Provider raw、worker
accepted、replay attempted/processed/rejected、pipeline last successful bar 与 historical watermark 是不同事实，不能互相替代。

## 10. Broker Boundary

Broker Gateway 是外部适配器和事实入口，不是本地账务权威：

```text
Order Service
→ Broker Execution Service
→ Broker Gateway
→ External System
→ Normalized Broker Update
→ Broker Inbound Queue
→ ExecutionProcessor
```

Gateway 和 SDK callback 不持有或修改 Runtime Manager。重复、乱序和迟到 update 通过正式 identity、sequence、dedup 与 reconciliation 处理。

Virtual Broker 是 BACKTEST 和 SIM 显式装配的 Rust 基础库，负责 deterministic matching、Accepted/Trade/Terminal、whole/partial/multi-fill、slippage、fill plan 和 checkpointable external execution state；它不修改 Account、Position、Risk 或正式 Fee authority。Backtest 与目标 Sim 使用 Virtual Broker。Sim 永远不能解析或提交到 Real Broker。

目标 Live 使用 Real Broker，并在启用真实资金前补齐 durable outbound command、idempotency、ACK/Reject/Unknown、Broker query/synchronization、reconciliation、reconnect 和 long-running recovery。

### 10.1 Target LIVE Genesis and Liquidation

Live 首次 Open 不假设空账户。目标组合从 exact Broker evidence 以 immutable/versioned/idempotent genesis transactions 导入
Cash、Position/cost basis、Open Order、Pending Settlement 和 Broker/Account identity，并在 Open 前验证 schema、fingerprint、
aggregate 与 reconciliation。历史成交和资金流水只保存为 evidence attachments；Broker Snapshot 不覆盖本地 committed history。

Live 清仓支持单 Runtime 和 Engine 下全部 Live Runtime 两个 scope。全量请求由 Engine parent request 冻结 target set，每个 Runtime
持有独立 durable child request；父级只编排和聚合，不构成跨 Runtime transaction。清仓立即禁止新开仓，但 Runtime 继续处理行情、
撤单、平仓、Broker facts 与恢复；未经授权人工复位不恢复开仓。close intent 仍经过完整交易链并保持原 Allocation/Ledger 归属。

默认执行层级为对手一价、显式支持的市价执行、显式斩仓价。等待、重报、滑点和斩仓算法尚未冻结，必须在实现时由 versioned
policy、Market Product instruction 和 Broker capability 明确。结果允许 partial/block，不允许用 submitted order 冒充 flat position。

## 11. Order / Risk / Reservation

正式下单顺序：

```text
Strategy Intent
→ Market Rule Validation
→ Risk Evaluation
→ Reservation
→ Order Creation
→ Broker Submission
```

所有订单在创建前经过 Market Rule 和 Risk。Cash、Position 与 Risk Reservation 是正式交易权威；partial/multi-fill 按 Fill 增量消费，未完成部分继续保留，最终 Fill 或 Cancel/Reject/Expire 只释放 remaining authority。

Gateway、Strategy、Manager 间 cleanup 或 Event handler 均不能旁路正式 Reservation/Terminal transaction。重复 update 不得重复消费；Recovery 必须与连续运行等价。

## 12. Durable Execution Kernel

当前正式交易主链：

```text
Normalized Broker Fact
→ Immutable Planning Context
→ Pure Planner
→ Prepared Runtime Transaction
→ Transaction Store Commit
→ Runtime Sequence Gate
→ Ordered Projection Targets
→ Projection Ready
→ Durable Outbox
```

核心合同：

```text
One Fill
= One Immutable Prepared Transaction
= One Committed Transaction
```

Accepted、每个 Trade Fill、Terminal 和 Settlement Maturity 在其受支持 economic shape 内形成独立 immutable durable operation。Terminal 不伪造 Trade，不产生 Trade PnL/Settlement，并只释放剩余 authority。Commit 后不得修改事实，也不得 fallback 到 legacy multi-manager mutation。

当前完整产品范围仍受正式 Capability 与产品合同限制；Domain enum、Profile 或 Planner 类型存在不等于 durable product 已支持。

## 13. Transaction / Projection

Planner 在 commit 前冻结 before/after state、economic fact、cost、fee、settlement、reservation/risk delta、ordered projections、payload hash 与 authority proof。Projection 只验证 expected version/hash 并安装 Planner 已决定的 after-state；不得重新计算 PnL、released cost、Fee、Settlement 或 attribution。

Transaction Store 是 Runtime transaction history 的 durable authority。Applied Projection Ledger 只是可重建的 projection progress/idempotency index，不是交易事实来源。固定原则：

```text
One Projection Component
→ One Mutable Authority
```

Outbox intent 与 transaction 一起持久化，只有 Projection Ready 且 Runtime event gate 允许时才发布。Event 通知已经发生的事实，不负责核心状态迁移。

## 14. Authority Ownership

OnlyAlpha 遵守 `One Domain → One Write Authority`：

| Domain / fact | Write authority |
|---|---|
| Runtime Transaction History | Transaction Store |
| Projection Progress | Applied Projection Ledger |
| Order | Order Authority |
| Position | Position Authority |
| Cluster Position/Cost Attribution | Allocation Authority |
| Account | Account Authority |
| Strategy Capital/PnL | Strategy Ledger Authority |
| Risk | Risk Authority |
| Risk Reservation | Risk Reservation Authority |
| Cash Reservation | Cash Reservation Authority |
| Position Reservation | Position Reservation Authority |
| Settlement | Settlement Authority |
| Market Fee / Broker Fee Application | Fee Authorities / Ledgers |

Trading Runtime 拥有这些 mutable authority；Cluster、Strategy、Factor、DataSource 和 Broker Gateway 只能通过受限 Port/Query 访问各自允许的边界。Account 是 Runtime 账户级聚合真值，Allocation/Strategy Ledger 是 Cluster scope 的归因权威，但 Manager 仍由 Runtime 独占。

Position 与 Allocation 的数量、精确累计成本、released cost 和 realized PnL 必须由同一 prepared economic decision 驱动。Account、Ledger 与 committed fact 消费同一结果，不能分别重算。

## 15. Persistence / Checkpoint / Recovery

业务状态只有两类归属。Research / Backtest 有限作业在内存中执行，权威输入是冻结的 Run、精确程序与参数、Kernel 工件和
Market Data 切片；内存工作可丢失，恢复等于在同一 Run 下按同一冻结输入确定性重算。SIM / LIVE 的正式成交事实、事实索引和
Projection Ready 进度由 PostgreSQL 保存，进程丢失后恢复 typed owner 并对未知外部结果继续观察对账。业务 SQLite、文件 journal
和逐 Bar Runtime checkpoint 已按 [ADR 0151](adr/0151-postgresql-business-publication-and-memory-work.md) 退役。

恢复按 runtime 类型区分：

```text
有限作业：观察原发布与未知提交 → 同一 Run 新 Attempt 重算 → 原子发布
连续交易：校验绑定／水位／记录 → 继续原 Projection → 外部对账 → 恢复派单
```

Forward recovery 的约束不变：committed fact 不删除、不回滚、不按当前规则重算；失败 projection 不跳过；schema、identity 或
fingerprint 不兼容时 fail closed。

这些规则定义恢复目标。现有 [Worker](../src/worker/) 按原任务和新尝试处理有限作业接管。完整发布、持续交易进程恢复和实盘对账仍需按各自入口接入并验证。有限作业重算不能证明 SIM 或 LIVE 已具备恢复能力。

## 16. Result / Analytics / Artifact

Trading Result 的逐笔事实只来自 Projection Ready committed query：

```text
Projection Ready Committed Fact
→ Canonical Result
→ Analytics
→ Artifact / Report
```

Collector 只读已提交的正式事实，不从券商、事件通知或最终状态快照反推交易历史。正式结果按[原子发布契约](postgresql-job-publication.md)核对原 Run、获胜 Attempt、冻结绑定、完整成员及正文摘要。保持工作负载和运行范围、精确数值、枚举及时间语义。导出文件可用清单和相对路径组织，路径不能证明发布或结果身份。

运行观察只提供诊断，不阻塞执行，停止后不得继续增长。研究结果与交易结果各有独立语义。Web 通过正式查询按发布身份读取图表、统计和明细。精确十进制值、大整数时间和序号以字符串传输，图表使用的秒数和浮点坐标只用于显示，不能反向构造查询或业务事实。

按 [ADR 0138](adr/0138-chart-study-transient-evaluation-and-formal-research-separation.md)，临时图表指标由后端在获准的数据窗口和资源范围内计算，明确标为仅供展示。它不创建研究任务或证据，不触发数据采集。正式研究图层须核对原研究发布与查询权限。回测复盘读取该次回测的正式发布和冻结因子证据，手工路径不要求补建研究报告。浏览器不得将临时值升级为研究或交易依据。

Web 采集用户意图，命令经正式 API 核验授权、原操作身份、幂等与审计。未来人工交易、实盘变更与清仓受独立权限约束。Web 不访问内部 Manager、券商 SDK 或存储，不向 Worker 发送控制命令。

## 17. Plugin Boundaries

长期维护的 canonical Kernel 按职责放在 `crates/` 的一级库目录中，只依赖声明的下层公共 Contract，不导入具体插件。
根目录的原 Python 源码树已清退。组件归属见[仓库架构](repository-product-architecture.md#root-python-source-retirement)。现行插件依赖方向为：

```text
WASM market / data-source / broker component
→ versioned WIT / WASM host
→ public Domain / Runtime ports
```

[原生 Virtual Broker](../crates/broker-virtual/README.md) 随 Rust 库统一发行。Tushare 作为数据源插件独立发行。原 MiniQMT adapter 按 ADR 0139 下线，历史来源和通用交易语义保留。组件声明、会话、显式 I/O 授权和错误处理规定见[插件 WIT 与宿主核验契约](plugin-wit-host-contract.md)。

缺失或不兼容插件必须明确失败，Core 不提供隐藏 Synthetic/Virtual/Placeholder fallback。

内置算子由 Rust 实现。指标与其他因子通过类型化表达式组合已认证算子，策略声明并读取冻结因子绑定。交易内核只依赖所属基础库的公开接口。见 [ADR 0152](adr/0152-unified-runtime-dual-kernel-operators-qlib-dag-and-wasm-plugins.md) 和 [ADR 0154](adr/0154-declarative-indicator-factors.md)。

ADR 0129 freezes Private Factor/Strategy production authoring as PostgreSQL-backed Asset/Draft/Revision content. Git repositories, source
checkouts, wheels and package distributions remain optional import/export/interoperability and provenance mechanisms; they are not
private production authoring Authority. Examples under `examples/private-assets/` are portable import inputs, never package or Runtime
Authority. When a private Revision is materialized for executable work, the existing exact
Calculation/Provider/Catalog/Runtime contracts still apply, and no database/path/package location participates in StrategyRevision or
Runtime identity.

原 PA-1 实现了 Private Factor/Strategy Asset、Draft、Revision 及其 PostgreSQL 存储与核验。
Research Authoring Provenance binds an exact database Revision and content fingerprint; Git repository, commit, tree and checkout fields
are no longer part of that canonical contract. This authority stores and verifies source/definition content only: Private Factor execution,
validation, native Provider materialization and Runtime Generation integration use the exact Revision-derived source artifact.

原前端通过 Backend 的 Private Asset Application 和 PostgreSQL adapter 操作 Private Factor。两端的产品入口现已退役。
[Private Factor authoring](private-factor-authoring.md) defines Draft concurrency, immutable Revision history and exact Command
recovery. The global Command Admission/Receipt remains the sole acceptance Authority; authoring does not confer execution admission.
[ADR 0144](adr/0144-private-factor-forms-and-lossless-contract-editing.md) specifies independent ordinary/advanced contract
editing over those same objects; [the authoring architecture](private-factor-authoring.md#structured-contract-editing-target)
owns its fields and lossless round-trip rules. This target UI change does not change contract or fingerprint semantics.

[ADR 0143](adr/0143-product-names-display-versions-and-historical-labels.md) and
[Product display identity](product-display-identity.md) separate mutable names/usage summaries from immutable content and exact
identity. Backend derives private publication ordinals from verified history. Research/Backtest input labels are captured at
submission; later current names are auxiliary and task titles remain editable. This is target design, with no legacy-data
compatibility/backfill requirement and no change to current `description` fingerprint semantics.

### 原生工件与运行绑定

因子与策略修订确定语义，构建认证证明特定实现和参数，Catalog 确定可用内容，Runtime Generation 绑定实际执行环境。运行结果由对应研究或交易执行产生。版本、证据、资格、激活与实盘授权不能互相替代。

新工作按 [ADR 0117 的原生 Rust 准入](adr/0117-immutable-distribution-runtime-generation-and-new-work-activation.md#native-rust-research-input-admission)核对冻结源码、工具链、目标平台、构建原件、实际加载的执行映像和验证证据。当前平台与交接要求见 [ADR 0159](adr/0159-linux-container-deployment-and-verification.md)。受理固定工作与 Generation 的关联。Worker 认领与执行时再次核对原绑定、实际安装和执行权，缺证或错配即拒绝。原 Python 包发现、wheel 安装与未绑定任务的认领方式已退役。

同一 Artifact Store 可以保留 [Rust 开发](rust-kernel-development.md#retained-native-diagnostic-artifacts) 定义的 SUPPORT 专用 Linux Kernel 诊断 ELF。其 target 和确切字节属于保留输入。正式准入仍要求相应执行工件及验证证据。

旧 Python Generation manager 的比较服务和 Rust `predicate-diagnostic` 均已退役。[历史比较契约](predicate-comparison.md) 用于解释原诊断工件和记录。Runtime 准入和原生执行覆盖仍须独立验证。

运行环境的激活和回退只影响新工作，须核对预期的当前状态。既有任务保留原绑定，重启和接管按已提交记录恢复，不能按最新安装、进程顺序或文件位置推定版本。历史策略修订须能核实原实现及适用证据。

### DB-native Example / Private Asset Contract Parity

下文示例范围记录原产品的资产验证背景。现行作者接口和示例见[策略契约](strategy.md)及[工作区结构](workspace_structure.md)。

开源因子示例按来源及因子集放在[因子示例目录](../examples/factor/)。原产品曾从 `examples/private-assets/factor` 和 `examples/private-assets/strategy` 导入私有资产示例。产品契约要求公开示例与私有资产使用相同的导入、不可变版本、校验与执行边界；缺少公开示例覆盖时以 `EXAMPLE_CONTRACT_COVERAGE_REQUIRED` 拒绝。

Private Factor/Strategy authoring does not require Git hooks, a PR, a wheel or a package release. Optional Git/package import-export pipelines
may still run their own validation and provenance checks. If a Revision is admitted as executable Provider content, the existing
distribution/runtime gates validate the exact materialized artifact and Catalog/implementation closure; none of those gates transfers
authoring Authority to Git, a package index, a branch or a release tag.

ADR 0113 freezes the common Operator algebra policy: Decimal precision/quantization, inclusive complete windows, null propagation,
deterministic invalid-domain nulls, population statistics, average-tie normalized ranks, and exact RESEARCH/TRADING/checkpoint
equivalence. Cross-section Operator remains RESEARCH-only until a separate trading-plane contract exists. Public Indicator WMA, ROC, windowed VWAP,
OBV and Stochastic retain explicit financial inputs and do not create a second Feature or calculation authority.

## 18. Public vs Internal API

人通过 Web 与正式 API 操作。Agent 经版本化 API 或获准的 MCP 工具执行研究任务。面向 Web 的命令和查询采用 HTTP，连续推送使用 WebSocket。两者复用同一应用层授权和事实来源。传输层不拥有研究准入、命令身份、生命周期或重试权限，失败后不得改调 Runtime。

当前 Rust [CLI](cli.md) 已有参数入口。正式 HTTP、OpenAPI 导出、WebSocket、MCP 及新 Web 客户端仍待接入。命令可解析不代表已有服务。职责与生成方式见[产品传输契约](architecture/product-transport-contracts.md)。

Runtime Planner、Environment Builder、Assembly Plan、Assembler、Session、Manager、Registry 内部容器、ExecutionProcessor 内部步骤、Projection applier、Recovery orchestration state 和 persistence schema 属于内部实现。

Rust Runtime 和领域接口供宿主装配及工程验证，内部类型与示例不能作为产品控制入口。历史 Paper/Shadow Runtime 不提供兼容别名。

## 19. Dependency Direction

逻辑依赖方向：

```text
Domain / canonical value objects
        ↑
Ports / public contracts
        ↑
MarketData, Market Rule, Risk, Order, Execution authorities
        ↑
Trading Runtime orchestration      Research Runtime orchestration
        ↑                                  ↑
OnlyAlphaRuntime
        ↑
Rust Backend 应用层、装配与持久化
        ↑
正式 HTTP / WebSocket / MCP 适配层
        ↑
Web、获准的 Agent 与 API 客户端

Concrete plugins → public Plugin API / Ports
```

Domain 不依赖 Core 外层。Core 不依赖具体 Provider/Broker SDK。Strategy/Factor 不依赖 Engine、Gateway 或 mutable Manager。Research 与 Trading Runtime 可以复用纯 Domain/definition，但不通过互相实例化对方的 mutable authority 复用。

## 20. Product Admission Boundary

正式 Product commands/queries 只能经版本化 API。Runtime specification 是 immutable、canonical semantic input；Runtime instance
拥有不同的 run/runtime identity、lifecycle、worker、checkpoint/recovery state 和 result references。Specification fingerprint 不得
替代 instance identity，文件路径、ENV、HTTP metadata 和 idempotency key 不得污染 trading semantic identity。

Backtest Product 的 operator deployment 输入只保留 Market Product 配置与 instrument/reference resources。Portfolio、Risk、Execution、
initial Account、Strategy、Dataset 与 Kernel identities 分别来自已 admission 的唯一 authority；Worker 从这些 authority 从零构造内部
`OnlyClusterRunConfig`，不得复制完整 operator deployment document。`OnlyBacktestExecutionSemanticBinding` 是 durable Specification 与
Admission Resolution 的 canonical immutable projection，不是第二 Authority，并明确排除 Run/Attempt/Worker/path/poll interval 等 operational
identity。Worker 每次 Attempt 都重新解析 authority 并在 Engine 启动前 fail closed 于 `EXECUTION_SEMANTIC_DRIFT`。

当前支持到何种 Runtime/product depth 必须由源码与测试判断；本架构文档不维护阶段完成状态。未来建设顺序见
[Roadmap](roadmap.md)。
