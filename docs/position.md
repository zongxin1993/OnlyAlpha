# Position、策略归因、T+1 与券商对账

## 1. 组件边界与双层模型

Position 是 Trading Runtime 所有的单写入者状态域，不连接真实券商 SDK，不承担现金账户、完整策略资金账、撮合或强平。策略资金、
费用、收益和净值由 Strategy Ledger 维护；它只消费 Allocation 更新结果，不回写 Position。

```text
Trading Runtime
├── OnlyPositionManager               账户真实仓位
├── OnlyPositionAllocationManager     Cluster 归因账 + Unallocated
├── OnlyPositionReservationManager    卖出仓位预占
└── OnlyPositionReconciliationService 券商快照对账
```

核心不变量是：`Account Position = sum(Cluster Allocation) + Unallocated`。普通 Cluster 不能读取可变实体、修改
Position、操作其他 Cluster 或 Unallocated。

Research Runtime 不拥有 Position、Allocation 或 Position Reservation authority；研究持仓序列只能是计算结果，不能冒充
正式交易状态。

## 2. Key、Mode、Side 与生命周期

NETTING 键是 Runtime/Account/Instrument；模型仍显式保存 PositionSide，给 HEDGING 的
Runtime/Account/Instrument/Side 键预留边界。第一版只执行 NETTING Long-only；HEDGING 类型存在但未伪装实现。

每次 FLAT→OPEN 以 Runtime、Account、Instrument、Side 和递增 cycle 生成确定性 PositionId；OPEN→FLAT 后快照进入
closed 历史，下一轮使用新 ID。状态为 OPEN、CLOSED、RECONCILING、ERROR。内部 `OnlyPosition` 受控可变，所有外部
查询只返回 frozen dataclass Snapshot。

## 3. Trade、成本与 PnL

`OnlyPositionTrade` 是标准化输入，显式包含 Runtime/Account/Cluster/Order/Trade/VenueTrade、Side、Direction、
Offset、PositionSide、Price、Quantity、Fee、UTC 纳秒时刻和 external sequence。Manager 拒绝其他 Runtime、裸 float、
不明确的方向和 Long-only 反手。

第一版 Average Cost：增仓按成交量加权，减仓不改变剩余均价。账户 Position 和每个 Cluster Allocation 使用同一个 Exact
Close Cost Reducer：中间 Fill 以 `cumulative cost × fill quantity / quantity before` 释放精确累计成本，最终 Fill 释放全部
余量并严格归零。Realized PnL 等价于 `(fill price × fill quantity - released cost) × multiplier`；费用单独累计，不进入成交均价。
市值和未实现 PnL 由 `OnlyPositionValuationService` 基于带时间和来源的 mark price 生成，不在每个 Tick 修改核心历史。

Trade 按 execution_id、venue_trade_id、trade_id 优先级去重；重复输入不改数量、PnL、版本或 Event。稳定顺序为
external_sequence→ts_event→trade_id；迟到输入返回 STALE 并进入 Reconciliation，不自动重算历史。

## 4. Allocation 与 Unallocated

Allocation 键包含 Runtime/Account/Cluster/Instrument/Side，独立保存数量、结算 Bucket、均价、已实现 PnL、费用、冻结和
Reservation。Cluster A 的卖出只能减少 A 的 Allocation；账户总量充足不能授权 A 使用 B 的归因仓位。

缺少 cluster_id 的成交、人工/外部交易、启动恢复缺失账本和对账差额进入 `OnlyUnallocatedPosition`。它不暴露给普通
策略，也不会被自动分配。对账可以用账户总量减去已知 Allocation 显式建立差额。

## 5. T+1、Bucket、Availability 与 Restriction

账户与 Allocation 同时保存 SETTLED/UNSETTLED Bucket。A 股买入默认进入 UNSETTLED；卖出只减少 SETTLED。
`OnlySettlementService` 必须由 Calendar 推导的 TradingDay 驱动，不能用 UTC 00:00 猜测新交易日。

```text
tradable = settled
available = max(tradable - order_frozen - risk_reserved - restricted, 0)
```

实盘再与 broker available 做保守组合；RECONCILING 时对 Cluster 暴露零可用。Restriction 显式保存 ID、数量、类型、
来源、生效区间和原因。第一版支持未结算、停牌、券商冻结和对账限制；其他枚举仅为扩展边界。

## 6. Position Reservation

OrderService 通过窄 Port 在卖单通过 Risk 后建立 LOCAL_ONLY Reservation，同时预占账户和本 Cluster Allocation。状态可推进到 SENT_TO_BROKER、
BROKER_ACKNOWLEDGED、RELEASE_PENDING、RELEASED；成交可部分或全部 CONSUME。

券商确认冻结后，账户本地预占释放，避免与 broker available/frozen 重复扣减；Cluster Allocation 仍保持预占，防止同一
Cluster 再次卖出。撤单已确认但券商尚未恢复可用量时保持 RELEASE_PENDING，不乐观释放归因预占。创建、推进、消费和
释放均幂等。

Generic T0 Cash multi-fill Long Close 中，Position 与 Allocation 的 before/after、精确累计开仓价数量和 Position
Reservation consumed/released/remaining 都进入同一 Prepared Transaction。每个 Fill 分段消费 Reservation；Final Fill 进入
`CONSUMED`。部分成交后 Cancel/Reject/Expire 通过 durable Terminal Transaction 释放剩余量并进入 `RELEASED`，不会覆盖已
消费数量。Realized PnL 只由 Position reducer 计算一次，Allocation 使用同一 delta，禁止重复推导。

## 7. Broker Snapshot、Authority 与 Reconciliation

`OnlyBrokerPositionSnapshot` 是强类型、不可变、可序列化的 Gateway 标准 DTO。它保存总量、可用、冻结、结算/未结算、
今/昨仓、券商均价、市值、快照时间、来源序列和质量标记，但从不充当内部 Position。

目标 Live 字段权威：账户总量和 Side 以 Broker 为外部权威；账户可用/冻结/结算量以 RECONCILED 为权威；Cluster Allocation、
策略 PnL 和本地成交成本永远 LOCAL；券商成本与本地成本同时保留。

Reconciliation 比较 total、available、frozen、settled、unsettled、side 和 average price，输出 Difference、Conflict、
Severity 与 Action。均价差通常为 INFO，可用/冻结延迟为 WARNING，总量、Side 或结算 Bucket 冲突为 BLOCK_INSTRUMENT。
阻断时本地历史不被覆盖，Position 进入 RECONCILING，查询订单/成交并重放缺失事实；无法归因部分进入 Unallocated。

## 8. Context、Risk、Event 与并发

策略接口明确分为 `ctx.positions.account.get(instrument_id)` 与
`ctx.positions.cluster.get(instrument_id)`。两个 View 都只返回不可变 Snapshot，不暴露 Manager、Settlement、对账或
Unallocated 操作。

Risk 使用账户 Position View 与 Cluster Allocation View，卖出量必须同时不超过两者有效可用量；底层 Manager 仍执行
超卖保护。Position 成功修改并更新索引/版本后才发布过去式事实，重复 Trade 不发布。第一版每 Runtime 单写入者串行
修改；目标 Live 的 SDK callback 必须先标准化并进入 Runtime inbound queue，不能直接写 Manager。

## 9. Repository、序列化与 Demo

第一版 InMemory Repository 只保存 Snapshot，不暴露实体。Position/Allocation/Trade/Mutation/Reservation/
Restriction/Broker/Difference/Reconciliation/Unallocated 均以 Decimal 字符串、强 ID、Enum、UTC 纳秒和 version 无损
序列化。

对应 tests 覆盖账户合并仓位、多 Cluster 独立成本、T+1、Reservation、Broker conflict、Unallocated 和
确定性重放。

## 10. 已知限制

- 业务执行仅实现 NETTING Long-only、Average Cost、Linear PnL 和 T+1。
- HEDGING、Short、FIFO/LIFO、Inverse/Quanto、公司行动和今昨仓平仓尚未实现。
- 尚无真实 Gateway 或数据库 Position Repository；Backtest Runtime 对受支持的 Generic T0 Cash BUY OPEN 与 multi-fill
  Long CLOSE 已使用 Runtime Persistence Store、ordered Projection 和 Recovery。
- SIM 已使用共享 Trading Kernel 与 durable streaming recovery；future Live 仍需 Real Broker synchronization。Research 不拥有
  Position/Allocation 状态域。
## Virtual Broker Position Snapshot

Virtual Broker Position Update 经 Runtime inbound queue 转换为 Position 标准 Broker Snapshot，再进入现有字段级 Authority 与
Reconciliation。Broker settled/available/frozen 只限制有效可卖数量，不覆盖本地 Trade 历史；T+1 日切由本地 Settlement 与
Broker 独立 Settlement 各自推进并对账。

卖出 Trade 由 Processor 明确携带本 Order 的 Allocation Reservation 授权量。Allocation 在核心 Mutation 中解除对应 hold，
随后 Reservation Manager 只推进生命周期，避免把自己的冻结误判为超卖或重复释放。
# Multi-Cluster 成本归因

Allocation 的 `cumulative_open_price_quantity` 决定所属 Cluster Close 的 released cost。Position 用同一 released cost 减少聚合精确成本，并从剩余成本/数量重派生 `average_open_price`。当前正式范围要求 Position 数量与成本严格等于活跃 Allocation 汇总，不支持主动卖出 Unallocated Position。

## Rust component ownership and recovery boundary

`crates/position/` is the Rust library for position, allocation, reservation, reconciliation and recovery. It depends on Domain and the shared JSON library. The [Execution library](../crates/execution/README.md) composes Position with the other economic owners. Interpret historical Python records under their original release and artifact bindings.

Its closed schema1 commands bind exact engine/runtime/account/gateway/generation, command/cause, explicit time, instrument and Cluster/Order/source identities. The owner applies account Position and Allocation together from one candidate, enforcing quantity, settlement and exact cumulative-cost conservation. A Cluster Close releases its own Allocation cost exactly once and supplies the same realized PnL to account and attribution; finally rounded averages never reconstruct cost. Raw fee inputs are already determined fees, not a new fee calculator or Fee Authority. Orders remain the terminal-Fill authority; explicit `terminal_fill` governs retained versus released reservation remainder.

The TRADE payload has two explicit active versions. Schema1 keeps the original closed field set and validates its price against the configured instrument precision. Schema2 additionally requires `price_precision` and validates the exact actual Fill price with Domain `OnlyPrice`; it does not round or rewrite the instrument. Execution uses schema2 for MARKET Fill prices whose admitted precision is independent of the absent order limit. The outer command and checkpoint versions are unchanged. The complete versioned payload participates in command/fact identity and journal replay. Missing precision, an untagged schema1 extra field, unsupported schema or a value beyond its declared precision is rejected; no historical payload is translated or reinterpreted. Market-mark valuation and Broker reconciliation retain their existing instrument precision rules.

Input Long-only NETTING, quantity/price precisions and multiplier are explicit; market/provider-specific settlement and calendar policy stays external. SETTLE consumes a scoped immutable source/day/instrument fact once, with explicit per-allocation quantities. Restrictions are explicit quantities, source/reason and half-open effective intervals evaluated by recorded time. No UTC-midnight market inference is used. New reservations require both account and Cluster availability; acknowledged Broker holds do not double-deduct account availability. Actual reserved Fill observation can continue while reconciliation blocks new risk.

Broker snapshots are closed, verified, ordered observations. Missing/unavailable quality cannot clear a block, and an observation older than local economics cannot supply availability proof. Differences never replace local cost/history or silently distribute Unallocated. Unapplied stale trades remain distinguishable from economically applied fills and keep a sticky reconciliation block; resolving them requires a subsequently scoped recovery design, not a matching total snapshot. Query absence is only absence in this complete component state, not certified absence of venue effects.

Checkpoint restoration requires caller-trusted digest, exact context, canonical bytes, full journal replay into a fresh candidate and equality of all derived state/receipts/history. Invalid restore leaves the receiver unchanged. Capacity/arithmetic bounds fail before commit; the component design defines them. No business data migration, old-format fallback, Broker call, Account/Ledger mutation or LIVE activation is authorized by this library. The native lifecycle tests and literal output checker retain independently specified Open and Close values without importing the legacy Python Managers or cost reducer. Account/Allocation cost equality and exact fresh checkpoint restoration remain explicit native assertions; classified reference defects are not copied.

Successful duplicate responses for new command IDs retain durable acknowledgement receipts without changing economic versions, business time or emitting a Position fact; such IDs cannot later bind another command. Replay admits these distinct acknowledgement occurrences and rejects a repeated journal command that adds no receipt. Account, Cluster and Unallocated Position identities use disjoint structured owner-family tags. Reservation acknowledgement is retained independently of release-pending stage; cancellation after send preserves uncertain holds, and a late ack does not cancel release-pending intent. Available quantity satisfies both local settled-minus-independent-restrictions-minus-all-holds and Broker available-minus-unacknowledged-local-holds constraints. Every accepted stale Broker observation also retains its immutable payload receipt.

The component has no business-time observation while its journal is empty (`now: null`). Its first accepted input explicitly initializes time, including signed pre-1970 nanoseconds; subsequent local commands cannot regress it. No wall clock or implicit Unix-epoch floor participates in the state transition.

Position writes and restores Rust checkpoint schema2. The reader requires all declared fields and rejects schema1. New-risk admission budgets are distinct from complete safety history; observed fills, releases and proved reduction retain complete replayable history beyond admission ceilings. See the [Execution boundary](execution.md#rust-component-execution-boundary) for cumulative Position PnL, explicit rounding residuals and exact Allocation cycle/identity inputs.

Source-derived mark valuation is a logical module of this Position owner. It uses exact owned cost and explicit configured multiplier, returns an opaque ValuationEffect, and supports full checkpoint replay; Account is its concrete consumer. See [Valuation](valuation.md). It creates no position/economic mutation or official Runtime writer.


The Rust `position` Manager implements `Clone` only as an independent in-memory data copy. It retains the exact configuration, complete canonical journal, state, receipts and indexes; later mutation of either copy does not mutate the other. Cloning performs no I/O, recovery, reconciliation or dispatch and grants no Runtime admission, source freshness or durable write authority. The owning Execution composition must prove its actual source independently; persisted bytes still require the existing complete checkpoint restore reader. Clone does not authenticate caller data or replace crash/restart recovery.


`Manager::current_exposure()` returns only the complete current `accounts` and `allocations` book projections. It uses the same private row builder as the corresponding fields of `state()`, including all Cluster and Unallocated books, original `Book::record`, reservation holds, restrictions, Broker caps and reconciliation blocks. It omits retained command, receipt and closed-cycle history from this query; no book, amount, cost or availability is reconstructed by another owner. The complete `state()` value, canonical checkpoint bytes/hash and original restore/admission paths are unchanged. The view is independent read-only data, never a Ready/source proof, new admission, valuation effect or durable write capability.

### 有限现金持仓及估值原件

[`Manager::new_finite_cash`](../crates/position/src/finite.rs) 仅由已核实的 Execution 配置 5 选择。持仓配置为 schema 1、单簇、单标的、单位乘数。成交须有簇归属且整笔终结，平仓成交量须等于该订单剩余预留。未释放责任、对账状态、可卖量、成本、盈亏和费用仍走原交易处理。已结束周期与已消费预留保留原身份及其全部事实，累计数量不再限制新增风险。普通构造继续执行原配置的限制。

Position 检查点 2 仍输出原有配置、完整有序 `journal` 和 `state`。分段只用于内存历史及 [Account checkpoint6 的估值证据](account.md#有限现金回测的-checkpoint6)。接收方根据自身构造重放，验证每个命令的归属、顺序、回执、状态及重建的下一个序号。技术预算超限、版本溢出或重放不一致时拒绝候选。组件检查点本身不提供切换容量策略的权限。

有限现金的 `ValuationEffect` 携带由 Position 原持有者产生的只读 `PositionPrefix`。每个前缀从含作用域的配置摘要开始，按顺序绑定每条原命令的输入摘要和版本。成交关系另按实际生效顺序绑定原成交身份、命令时间、原因、订单、执行、场所成交、序号和账户持仓快照摘要。空前缀的首尾均为零，其他前缀从一开始。完整原件随 Account 检查点提供，恢复时按本次引用重建，仍用原 Position 检查点 2 的规范摘要验证 `position_evidence`。不包含后续成交的估值不得读取未来持仓。
