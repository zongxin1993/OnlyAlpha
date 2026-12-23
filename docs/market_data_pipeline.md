# 行情准备与交付

[行情流水线](../crates/market-data/README.md)接收规范化输入，按来源及顺序检查、[行情构造](../crates/market-data-construction/README.md)、闭合 Bar 状态更新、订阅交付规划、计算准备和消费回执的顺序处理。准备完成不授予交易权限。研究和交易可复用[因子定义](factor.md)，各自管理计算状态和执行资格。

## 输入与构造

已闭合的原生 Bar 和经注册构造器生成的闭合 Bar 进入同一状态边界。逐笔成交输入只按已声明的通道处理。事件时间、来源序号、逻辑初始化时间、交易日和时段都由输入及日历确定。不能跨休市区间拼接窗口，也不能用本机时间补齐缺口。

### Rust Construction library boundary

`crates/market-data-construction/` is package `onlyalpha-market-data-construction`. Its local dependencies are Domain and the shared JSON library. It owns typed recipe/requirement/capability/resolution/lineage values, stable construction graphs and compiled lane
identities, exact-version pure executor registration, session-aware TIME_BAR@1, shared registrations and component recovery.
Market-specific calendars arrive as immutable Domain inputs; provider discovery, Source continuity/grants, dispatch,
State/calculation updates, durable Dataset publication and Runtime admission remain outside this library.

Current value records retain recipe1, requirement1, graph1, resolution plan3, construction identity2 and lane1 meanings.
Map-like graph rows normalize order, duplicate identities reject and histories retain chronological order. Exact recipe
requests never substitute another recipe. Parsing lineage values does not prove referenced revisions/seals exist.
Only TIME_BAR@1 is built in; other graph algorithms require a factory registered under their exact ID/version. Factories
must create isolated, deterministic, side-effect-free executors. This in-process SPI is not a sandbox for untrusted code.

A non-Clone manager binds exact Engine/Runtime/source/calendar. Registration IDs own membership; provider/lane counts derive
from registrations. Configuration changes prepare a complete candidate before replacement and retain shared lane state.
Processing uses explicit logical init, validates closed unrevised provider Bars and all derived output contracts, propagates
in global `(topological level, lane ID)` order, and replaces executor state only after the complete trigger succeeds. Error
or unwind during execution marks recovery-required without publishing or committing a prefix. A failed owner cannot capture
or process; its coordinator must retain the last valid checkpoint and explicitly restore it. Wrong source does not rebind.
Unmatched input yields no output, never certified historical absence or readiness. Staging uses fresh executors and validated
checkpoint records per trigger; this favors bounded correctness and makes no production throughput claim.

TIME_BAR@1 consumes session-aligned, contiguous, closed revision0 source Bars. It uses Domain exact decimal arithmetic and
explicit calendar intervals, preserves the last accepted boundary after reset, rejects duplicates/late input, and enforces
source/target precision, trading-day/session and known optional currency/precision relations. Missing REJECT/SKIP_WINDOW and
tail DROP/REJECT are explicit; no synthetic Bars or silent corrections exist. Historical acquisition init does not replace
logical replay time. Output init must convert exactly to Domain datetime; sub-microsecond loss is rejected. Read-only preview
is nonclosed, cannot mutate formal state and never enters manager propagation.

Time executor component schema1 binds exact edge/calendar and EMPTY, PENDING or SETTLED state. Rust manager component schema4
binds exact owner/source/calendar, registrations/graph, complete lane/source-lane/recipe/level identities, derived reference
counts, executor states and arbitrary-precision lifetime creation count. Restore validates complete relations and all fresh
executors before a single replacement. It requires the receiver's expected typed registrations already configured; it does
not import another configuration. Duplicate rows, owner aliases, foreign contexts, malformed states and count mismatches
reject without changing the prior state or recovery-required flag. Row order may normalize; history order never does.

### Rust composed preparation boundary

`crates/market-data/` composes the existing Construction, State, Delivery and Calculation owners. The program binds exact
Source/calendar/executor artifacts, Generation, scoped calculation bindings and a pure preparation consumer artifact. One BarType
has one Source owner; native and derived ownership cannot overlap. Inputs carry exact root/Source sequence and explicit logical time.
Closed Bar roots advance strictly; Trade roots can share event time under increasing sequence and can yield no closed Bar.
An ordered-prefix SHA-256 chain binds receipts to earlier admitted inputs without reserializing retained history for each Bar.

The [CalculationPort and PreparationConsumer interfaces](../crates/market-data/src/model.rs) bind calculation and delivery to the program. Readiness uses each scope's current intended input
position, including explicit unobserved optional inputs. A route plan alone never proves invocation: each result reports actual pure
consumer invocation/outcome. A failed or uncertain consumer quarantines only its Cluster; shared construction/state or unknown/malformed
calculation receipts fail-stop this component until explicit complete restore. There is no automatic retry or process recreation.

Component checkpoint schema3 captures all Source managers, State, planning watermarks, scoped calculation bundles, expected input
positions, last attempted Bars, ordered frontiers, latest actual preparation receipts and quarantines under caller-expected SHA-256.
The consumer is deterministic and non-effectful. Its receipt cannot prove Source admission, input continuity, Research qualification, a strategy callback or economic execution.

The composed checkpoint includes a derived composition manifest binding each manager checkpoint SHA-256 to its exact root-frontier
projection and the global ordered input prefix. Neither older manager bytes nor an older manager-plus-binding can be transplanted
into a newer cutoff. The same manifest binds State, Delivery, calculation bundles and all other component fields to the same cutoff.
Healthy active calculations must match State latest Bar and version exactly; only failed/quarantined slots
may legitimately lag. The externally retained expected checkpoint digest is the trust root: this is integrity/provenance checking,
not authentication of a fully rewritten checkpoint accompanied by an attacker-chosen expected digest. It does not interpret or
redefine a custom Construction executor's opaque state.

Prepared output schema2 exposes immutable scoped Delivery plans alongside actual preparation receipts. A downstream Strategy cut must match the Pipeline-owned acknowledgement. A plan alone cannot prove an invocation.

内部 v3 检查点上限为 64 MiB。恢复先核对原文字节摘要、紧凑编码、Program 指纹及各子记录的结构和归属，再调用构造工厂和计算端口创建候选。候选的恢复和校验全部成功后才替换现有状态。

### Rust Delivery planning boundary

State and Delivery are modules in `crates/market-data/`. Construction is a separate library at
`crates/market-data-construction/`. Delivery consumes Domain, State and Construction. Source guards check this direction,
and isolated builds verify that Construction remains usable without the pipeline.

The Delivery module owns explicit subscription values, active Cluster registrations, immutable scoped delivery
plans and one last-planned timestamp per active registration. It does not own Construction registration, State mutation,
calculation readiness, Source/Generation admission or actual Cluster/Strategy execution. Inputs are exact Engine/Runtime-
scoped immutable State snapshots. Only an updated primary triggers planning. Plans sort by Cluster ID, restrict views to
single-instrument subscriptions, and enforce LatestClosed or SameEventTime freshness. Default primary uses minimum fixed-
duration stride then canonical BarType order; non-time subscriptions require an explicit primary. Subscription IDs are
explicit canonical Domain identifiers, never implicitly random. Duplicate Cluster/subscription registrations reject.

A triggered primary must strictly advance its registration cursor. Different Clusters may advance at the same timestamp
in separate valid input snapshots; no global time cursor is used. The complete batch validates before any cursor changes.
Validation failures leave configuration/cursors unchanged. The returned plans are data, not executable readiness or proof
that callbacks occurred. Actual Cluster error isolation and all calculation barriers remain the coordinator's responsibility.
At-most-once planning applies within a continuously active registration; unregister retires that lifetime and its cursor.
This does not grant actual execution on re-registration, global historical ID uniqueness or durable exactly-once execution.

Subscription component records use schema1.
Delivery checkpoint schema1 binds exact Engine/Runtime and all registrations (Cluster ID, subscription record, nullable
last-planned event nanoseconds). Receiver configuration must already match exactly; restore never adopts another configuration.
Strict fields/types, duplicate rejection, nested graph equality and exactly representable Domain timestamp checks precede
one replacement. Parsed state grants neither execution authority nor proof of durable history or Generation.

## 行情状态与查询
只有 Pipeline 可更新。Cluster 不获得 Cache 引用，只读取 Snapshot 中复制为 tuple/MappingProxy 的数据。

### Rust State library boundary

`crates/market-data/src/state/` owns bounded closed-Bar state and immutable scoped queries within the Market Data library. A non-Clone Runtime owner accepts explicit Engine/Runtime IDs, positive per-type history_limit
(default 1024), closed unrevised end-time Bars, primary type, logical initialization time and quality flags. A complete batch
and its snapshot validate before one replacement; failures never commit a prefix. Versions are lifetime arbitrary-precision
integers, independent of retention. Historical acquisition init may follow the logical Backtest snapshot init.

Runtime snapshots may contain multiple instruments; Cluster restriction selects one instrument and may include an
unmaterialized secondary type. A selected local miss returns empty/zero, while an out-of-view query fails with Scope.
Views only narrow within the same Cluster. Latest, primary/instrument/day/session derive from retained immutable Bars;
there is no Indicator state or readiness/Source/Generation certification in this library.

Current Rust component records use schema 2. Checkpoints contain exactly `schema_version`, `engine_id`, `runtime_id`,
`history_limit`, `series`; each series contains `bar_type`, `version`, `history`. Snapshot records contain exactly
`schema_version`, `engine_id`, `runtime_id`, `cluster_id`, `ts_event_ns`, `ts_init_ns`, `primary_bar_type`,
`visible_bar_types`, `updated_bar_types`, `series`, `quality_flags`. IDs are strong Domain identifier strings, cluster_id
is nullable, and times/versions are exact JSON integers. Domain records supply BarTypes and Bars. Map-like arrays use
canonical Domain-record order, reject duplicates and preserve chronological history/quality-flag order. Every materialized
series has positive version >= retained length; checkpoint history cannot exceed its declared limit. Restore validates
all rows plus exact receiver owner/config before replacing state. It never unions, coerces, trims malformed imports or
silently converts old records.

## 因子就绪与重放

按[因子执行与可见性](factor_pipeline.md)检查各自依赖、可见时点、质量与预热状态。就绪依据来自计算方。行情视图不创建指标实例，策略不从注册表取未绑定的值，缺失或未知状态不能由界面推断为就绪。

[不可变快照](../crates/market-data/src/state/record.rs)校验作用域、主 Bar、已更新序列、历史与质量信息。查询只能收窄可见范围。最新闭合值与同一事件时间的值分别检查，不能把其他周期的旧值当成本周期新值。

有限输入用 [Axis](../crates/market-data/src/finite_input.rs) 检查半开区间、行数及连续性。[FrozenMarketObservations](../crates/market-data/src/observations.rs) 按冻结摘要读取闭合 Bar 和连续修订，分别提供指定截点可知的最新版本和最初闭合的可见前缀。修订不得静默覆盖已参与决策的输入。

[统一 Runtime](../crates/runtime/README.md) 负责事件推进和策略执行。库内交付回执不能证明产品已接入实时行情、模拟交易或实盘交易。

## 标准数据入口

连接、文件读取、时钟推进和来源核验各归对应组件。上游核对来源、序列、数据版本与质量后，才可把规范化输入交给行情处理流程。去重不得丢失真实修订，快照保留质量信息。现行数据源入口见[插件能力](plugin-capabilities.md)。
