# 订单状态与恢复

[Order](../crates/order/README.md) 管理订单身份、生命周期、回执和恢复。提交尝试只能证明本地已进入发送流程。结果未知时，保留原身份并通过场所事实对账，恢复后不得自动重发。撤单请求与撤单终态分别记录。

数量委托按委托量、累计成交量与未成交量核对。报价币市价买入按本金预算和实际成交累计量价核对。尚有预算时不能推算可执行的基础币剩余量。已有成交且预算尚未用尽时，提交 `FILLED` 终态前须核实场所终态和已完成经济应用的成交前缀。参见[状态管理器](../crates/order/src/manager.rs)和[风险预留](risk.md)。

## Rust component: canonical lifecycle and recovery

`crates/order/` is the Rust Order component and depends on Domain and the shared JSON library. The Rust Execution library coordinates ordering and durable economic transactions. Order does not dispatch to Broker, approve risk, reserve cash or positions, publish economic facts, or grant activation. Public control belongs to the product host. The current restore entry accepts Rust Order checkpoints.

A Manager binds exact engine/runtime/gateway/generation. CREATE binds cluster/account, complete canonical Request and a caller-owned
causal fingerprint; duplicate request IDs require the same entire identity. Deterministic Order/Client IDs derive only from Runtime
and creation sequence, independent of transport sessions. Queries return immutable Domain Snapshots. External observations must
carry matching runtime/gateway/generation/account/order, explicit event identity, optional provider sequence and event/init times.
Fill envelope and nested Domain Fill must agree. Scoped event, Trade and Venue Trade IDs retain complete payload fingerprints:
event spelling must already match its canonical identifier. Matching payload is DUPLICATE; identity reuse with changed payload/owner is CONFLICT. Venue IDs are unique per gateway/account.
Explicit null sequence means provider sequence unavailable; it does not certify stale/duplicate/absence.

`BEGIN_SUBMIT` records the local attempt as SUBMITTED + DISPATCHING before any transport handoff; it proves neither delivery nor
Venue Accepted. Transport observation may record KNOWN_RESULT or UNKNOWN. UNKNOWN can enter RECONCILING; only exact venue facts
resolve an actually dispatched attempt. Restoring DISPATCHING/UNKNOWN/RECONCILING never makes the order dispatchable again. Local
failure/suppression cannot reinterpret an uncertain dispatched order as proven not sent. Cancellation and venue observation remain
available. A new event reporting the same terminal result is a no-op only when its reason is consistent; a changed terminal reason
is a conflict. All no-op, stale, conflict, invalid and rejected inputs leave state, receipts and global fact sequence unchanged.

Partial Fill retains PENDING_CANCEL, final Fill becomes FILLED. Terminal orders reject new Fills per ADR 0049. Execution retains unresolved venue facts for reconciliation and coordinates economic recovery. Exact cumulative
price-times-quantity is retained; weighted average rounds the exact integer ratio once, half-even, at final price precision. Domain
For quantity orders the Snapshot preserves requested = filled + unfilled quantity for terminal orders; `executable_remaining` separately returns zero there.
A new unretained cancel request while PENDING_CANCEL is INVALID; the retained original request still replays as DUPLICATE.
Nested fee Money amounts are bounded before arithmetic-bearing Domain decoding. Supplied fee binding/estimate/funding values install atomically and Domain validates their relations. Order implements no fee formula
and installs no implicit zero contract; corpus zero fees are explicit hermetic test fixtures.

Component command/checkpoint schema1 is closed. Each applied transition returns a scoped
fact binding input hash, cause, outcome, sequence and resulting Snapshot. Checkpoint contains exact config, the complete applied-command
journal and reconstructed state/receipt/index commitments. Fresh restore verifies caller-retained SHA-256, canonical encoding and exact
config, replays all commands into a candidate, requires every one APPLIED, compares the complete state, and atomically installs it.
Bad recovery leaves receiver unchanged. A coherent alternate history plus attacker-chosen expected digest is not authenticated.
No business stores, projections, migration or real service upgrade are implied by this component checkpoint.

通用 `Manager::new` 保留 64 单、4096 条已应用命令、4 MiB 日志和 16 MiB 检查点限制。有限现金下一开盘配置 5 和已绑定冻结输入的[分钟回测](execution.md#冻结分钟回测的账本选择)选择 `new_finite_cash`，终态订单退出活动集合，累计订单、命令和日志不占用新交易名额。原命令、别名、回执和终态保留在完整历史，按外部预期配置重放，原检查点 1 按命令原顺序编码。两条路径均核对 32 KiB 单命令、64 KiB 单快照和十进制边界。分段中的计数溢出、字节或分配错误终止计算。
Decimal coefficients are bounded to 1024 digits and scale -256..256 before arithmetic. Capacity failure precedes mutation. A checkpoint alone cannot grant product admission.

The Rust `order` Manager implements `Clone` only as an independent in-memory data copy. It retains the exact configuration, complete canonical journal, state, receipts and indexes; later mutation of either copy does not mutate the other. Cloning performs no I/O, recovery, reconciliation or dispatch and grants no Runtime admission, source freshness or durable write authority. The owning Execution composition must prove its actual source independently; persisted bytes still require the existing complete checkpoint restore reader. Clone does not authenticate caller data or replace crash/restart recovery.
