# 风控与风险预留

[Risk](../crates/risk/README.md) 根据明确的规则、账户与仓位证据作出风险决策。[Execution](../crates/execution/README.md) 负责把准入、建单和预留纳入同一条执行链，提交成功后才能按权限发送。决策、订单、资金和外部成交分别由各自的事实所有者确认。

## 敞口如何变化

- **准入前**核对请求、市场规则和适用的风险限额。现金现货报价币市价买入以确定的报价币本金检查名义额，现金要求另计费用。基础币数量未知，存在无法证明满足的强制数量上限时拒绝准入。见[风险判断](../crates/risk/src/pipeline.rs)。
- **发送后**订单处于 `UNKNOWN` 或 `CANCEL_PENDING` 时保留剩余预留。停止策略、断网或重启均不能证明订单未发出。已发送的订单不能以 `NOT_SENT` 释放预留。
- **部分成交**按已核实的实际数量和名义额消耗预留，继续计算未结订单。数量、名义额与现金和费用的覆盖范围分别核对。报价币委托未用尽本金且已有成交时，须由执行方核实场所终态和成交应用进度。
- **收尾**只按有效成交、确认终态或严格证明未发出的事实结清对应敞口。重复事实不得重复释放。矛盾回报不得覆盖原事实，由执行方保留并对账。见[预留状态转换](../crates/risk/src/reservation.rs)。

## Rust component ownership and recovery boundary

`crates/risk/` owns immutable decision/audit records, explicit Cluster profiles, canonical comparison rules, exposure holds and Kill Switches. Its local dependencies are Domain and the shared JSON library. Rust Execution composes this library with the owning economic ports. Product deployment and LIVE authorization require separate evidence.

The component receives closed schema1 values binding engine/runtime/account/generation, Cluster/Strategy Revision, Instrument, explicit time/sequence, and immutable owning-family source/version/as-of/data evidence. Market verdicts bind the complete normalized Request digest. Missing/unavailable evidence produces ERROR; complete valid policy failure produces REJECT; no admission creates an Order or hold. Mandatory gates cannot be replaced or downgraded to observing. Profile comparisons order by SYSTEM/RUNTIME/ACCOUNT/INSTRUMENT/CLUSTER, explicit order and stable ID. Supported configurable comparisons are maximum active orders, single quantity, single notional and cumulative remaining notional; their scopes are explicit. Market sessions, tick/lot restrictions and fee formulas remain plugin inputs.

Cash requirement is an explicit externally resolved envelope, distinct from notional; Risk does not assume every market requires full notional cash or calculate margin. OPEN compares Account and Cluster cash capacity against the resolved requirement plus nonnegative fee estimate and all applicable pending Risk holds. Capacity envelopes explicitly represent available capacity before these same Risk holds; raw already-net owning snapshots are not interchangeable. The full cash/fee envelope is conservatively retained until terminal; quantity/notional risk exposure consumes incrementally. Post-economic views must cover the component economic Runtime-sequence watermark. CLOSE requires matching side/Position direction/mode and both Account Position and Cluster Allocation capacity, subtracting pending close holds; it remains possible under Kill Switch/unavailable cash-ledger views when required safety and market proofs are complete. Observation, Fill, cancel-pending and terminal handling remain available under a risk-increasing block.

ACCEPT records an admission epoch. RESERVE binds one exact Request to one Order and requires the unchanged epoch, except that identical already-applied reservation facts are idempotent. Execution integration must atomically capture admissible owning views, evaluate, create Order and reserve before publishing/sending. This component does not authenticate producers or prove cross-owner freshness simply by receiving hashes. The adapter/admission layer must construct these capacity envelopes from exact admitted owners and preserve source evidence; composing this with Account/Position/Ledger holds requires a separately designed owning transaction.

Reservations preserve original/consumed/released/remaining quantities and notional. UNKNOWN/cancel-pending keep holds; SENT cannot prove NOT_SENT. Exact partial fills retain active count; only a consistent Order final-fill fact consumes the final hold. Price-improvement notional remainder is released. Cancelled/rejected/failed/expired terminal facts release only remaining exposure, once. Oversized or contradictory fills return an atomic error instead of silently clipping: Execution must durably retain/reconcile venue facts, never discard them because a component refused an inconsistent projection.

The public `Manager` provides `new`, `apply`, immutable `state`/Cluster `snapshot`, `checkpoint` and `restore`. Complete normalized receipts, source aliases, Request-to-Order relations, controls, decisions and audit are replayed from canonical complete schema1 journal/config into a fresh candidate; external SHA256 and complete reconstructed-state equality precede one replacement. Service restart, source authentication and whole Runtime transaction recovery require separate proof.

`admission_limits` 是不可变配置。通用构造要求 `commands`、`journal_bytes`、`checkpoint_bytes`、`reservations` 四项均为正值，最大分别为 4096、8 MiB、32 MiB、1024。每次新 OPEN 决策和预留按完整候选检查，超额原子拒绝。已受理敞口、重复确认、控制、观察、成交、终态和有凭据的 CLOSE 保留全部历史，可越过上述准入阈值继续处理及恢复。持久化、轮转与资源压力管理仍归 Execution。

有限现金下一开盘配置 5 和已绑定冻结输入的单簇、单标的[分钟回测](execution.md#冻结分钟回测的账本选择)可经 `new_finite_cash` 选择 `{"schema_version":1,"kind":"NO_CUMULATIVE_LIMIT"}`。分段延续同一纪元、决定、回执和预留。活动委托按唯一未终结订单计数，继续执行显式风险限制和 Kill Switch。原配置与新配置不能互换重放。技术资源不足会使计算失败。

Financial admission bounds apply to the stored plain-normalized coefficient, including zeros expanded from scientific notation. Normalizing an admitted config/command must never make it unreadable by a fresh component reader.
