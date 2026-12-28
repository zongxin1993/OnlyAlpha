# 仓位、策略归因与券商对账

[Position](../crates/position/README.md)负责账户仓位、策略分配、预留和对账。账户数量与成本分别等于各策略分配及未分配部分之和。策略只能使用归属于自己的已核实份额。账户级观察不能自动分配到策略簇。

## 平仓与可用量

1. 核对账户、标的、方向、仓位模式、订单、策略簇、预留和结算资格。账户和策略两层都必须有足够的已结算可用量，扣除仍有效的预留和限制。无法证明归属时拒绝平仓。
2. 按 [ADR 0053](adr/0053-complete-durable-long-close-lifecycle.md) 和[仓位管理器](../crates/position/src/manager.rs)，以订单所属 Allocation 的精确累计成本与数量计算释放成本，账户及策略同步扣减。最后一笔释放全部剩余成本。损益按方向和乘数计算，所有消费者共用同一入账增量。
3. 结算按来源与交易日处理。市场日历和结算制度来自[市场规则](market_profiles.md)。不能用本机日期或 UTC 零点推断解冻。
4. 券商快照按归属、时点、完整性与质量核对。过期、缺项或来源不明不能作为对账成功或可增加风险的证明。保留原预留、差异、观察和降险路径。

## Rust component ownership and recovery boundary

`crates/position/` is the Rust library for position, allocation, reservation, reconciliation and recovery. It depends on Domain and the shared JSON library. The [Execution library](../crates/execution/README.md) composes Position with the other economic owners.

Its closed schema1 commands bind exact engine/runtime/account/gateway/generation, command/cause, explicit time, instrument and Cluster/Order/source identities. The owner applies account Position and Allocation together from one candidate, enforcing quantity, settlement and exact cumulative-cost conservation. A Cluster Close releases its own Allocation cost exactly once and supplies the same realized PnL to account and attribution; finally rounded averages never reconstruct cost. Raw fee inputs are already determined fees, not a new fee calculator or Fee Authority. Orders remain the terminal-Fill authority; explicit `terminal_fill` governs retained versus released reservation remainder.

The TRADE payload has two explicit active versions. Schema1 keeps the original closed field set and validates its price against the configured instrument precision. Schema2 additionally requires `price_precision` and validates the exact actual Fill price with Domain `OnlyPrice`; it does not round or rewrite the instrument. Execution uses schema2 for MARKET Fill prices whose admitted precision is independent of the absent order limit. The outer command and checkpoint versions are unchanged. The complete versioned payload participates in command/fact identity and journal replay. Missing precision, an untagged schema1 extra field, unsupported schema or a value beyond its declared precision is rejected; no historical payload is translated or reinterpreted. Market-mark valuation and Broker reconciliation retain their existing instrument precision rules.

Input position direction, netting policy, quantity/price precisions and multiplier are explicit; market/provider-specific settlement and calendar policy stays external. SETTLE consumes a scoped immutable source/day/instrument fact once, with explicit per-allocation quantities. Restrictions are explicit quantities, source/reason and half-open effective intervals evaluated by recorded time. No UTC-midnight market inference is used. New reservations require both account and Cluster availability; acknowledged Broker holds do not double-deduct account availability. Actual reserved Fill observation can continue while reconciliation blocks new risk.

Broker snapshots are closed, verified, ordered observations. Missing/unavailable quality cannot clear a block, and an observation older than local economics cannot supply availability proof. Differences never replace local cost/history or silently distribute Unallocated. Unapplied stale trades remain distinguishable from economically applied fills and keep a sticky reconciliation block; resolving them requires a subsequently scoped recovery design, not a matching total snapshot. Query absence is only absence in this complete component state, not certified absence of venue effects.

Checkpoint restoration requires caller-trusted digest, exact context, canonical bytes, full journal replay into a fresh candidate and equality of all derived state/receipts/history. Invalid restore leaves the receiver unchanged. Capacity/arithmetic bounds fail before commit; the component design defines them. No business data migration, old-format fallback, Broker call, Account/Ledger mutation or LIVE activation is authorized by this library. Tests check exact Account and Allocation cost equality and fresh checkpoint restoration against independent values.

Successful duplicate responses for new command IDs retain durable acknowledgement receipts without changing economic versions, business time or emitting a Position fact; such IDs cannot later bind another command. Replay admits these distinct acknowledgement occurrences and rejects a repeated journal command that adds no receipt. Account, Cluster and Unallocated Position identities use disjoint structured owner-family tags. Reservation acknowledgement is retained independently of release-pending stage; cancellation after send preserves uncertain holds, and a late ack does not cancel release-pending intent. Available quantity satisfies both local settled-minus-independent-restrictions-minus-all-holds and Broker available-minus-unacknowledged-local-holds constraints. Every accepted stale Broker observation also retains its immutable payload receipt.

The component has no business-time observation while its journal is empty (`now: null`). Its first accepted input explicitly initializes time, including signed pre-1970 nanoseconds; subsequent local commands cannot regress it. No wall clock or implicit Unix-epoch floor participates in the state transition.

Position writes and restores Rust checkpoint schema2. The reader requires all declared fields and rejects schema1. New-risk admission budgets are distinct from complete safety history; observed fills, releases and proved reduction retain complete replayable history beyond admission ceilings. See the [Execution boundary](execution.md#rust-component-execution-boundary) for cumulative Position PnL, explicit rounding residuals and exact Allocation cycle/identity inputs.

Source-derived mark valuation is a logical module of this Position owner. It uses exact owned cost and explicit configured multiplier, returns an opaque ValuationEffect, and supports full checkpoint replay; Account is its concrete consumer. See [Valuation](valuation.md). It creates no position/economic mutation or official Runtime writer.

The Rust `position` Manager implements `Clone` only as an independent in-memory data copy. It retains the exact configuration, complete canonical journal, state, receipts and indexes; later mutation of either copy does not mutate the other. Cloning performs no I/O, recovery, reconciliation or dispatch and grants no Runtime admission, source freshness or durable write authority. The owning Execution composition must prove its actual source independently; persisted bytes still require the existing complete checkpoint restore reader. Clone does not authenticate caller data or replace crash/restart recovery.

`Manager::current_exposure()` returns only the complete current `accounts` and `allocations` book projections. It uses the same private row builder as the corresponding fields of `state()`, including all Cluster and Unallocated books, original `Book::record`, reservation holds, restrictions, Broker caps and reconciliation blocks. It omits retained command, receipt and closed-cycle history from this query; no book, amount, cost or availability is reconstructed by another owner. The complete `state()` value, canonical checkpoint bytes/hash and original restore/admission paths are unchanged. The view is independent read-only data, never a Ready/source proof, new admission, valuation effect or durable write capability.

### 冻结分钟回测持仓

[分钟回放构造入口](../crates/position/src/manager.rs)只接受单标的单簇的现货与永续配置。完整命令在内存中分段保存。检查点按原顺序给出全部命令，恢复时用相同模式重演，核对持仓、预留、成交归属和对账状态。已结束的周期和历史命令数量不计入新增风险的活动容量。待履约预留和当前分配仍受原约束。

### 有限现金持仓及估值原件

[`Manager::new_finite_cash`](../crates/position/src/finite.rs) 仅由已核实的 Execution 配置 5 选择。持仓配置为 schema 1、单簇、单标的、单位乘数。成交须有簇归属且整笔终结，平仓成交量须等于该订单剩余预留。未释放责任、对账状态、可卖量、成本、盈亏和费用仍走原交易处理。已结束周期与已消费预留保留原身份及其全部事实，累计数量不再限制新增风险。普通构造继续执行原配置的限制。

Position 检查点 2 仍输出原有配置、完整有序 `journal` 和 `state`。分段只用于内存历史及 [Account checkpoint6 的估值证据](account.md#有限现金回测的-checkpoint6)。接收方根据自身构造重放，验证每个命令的归属、顺序、回执、状态及重建的下一个序号。技术预算超限、版本溢出或重放不一致时拒绝候选。组件检查点本身不提供切换容量策略的权限。

有限现金的 `ValuationEffect` 携带由 Position 原持有者产生的只读 `PositionPrefix`。每个前缀从含作用域的配置摘要开始，按顺序绑定每条原命令的输入摘要和版本。成交关系另按实际生效顺序绑定原成交身份、命令时间、原因、订单、执行、场所成交、序号和账户持仓快照摘要。空前缀的首尾均为零，其他前缀从一开始。完整原件随 Account 检查点提供，恢复时按本次引用重建，仍用原 Position 检查点 2 的规范摘要验证 `position_evidence`。不包含后续成交的估值不得读取未来持仓。
