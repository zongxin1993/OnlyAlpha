# Order 订单组件

买单通过 Risk 并创建 Order/Position Reservation 后，在调用 Execution Port 前建立 Strategy Cash Reservation。成交消费实际
金额与费用，拒绝、失败、过期和取消释放；Reservation 不代替 Allocation 更新后的 Strategy Trade Accounting。
预占费用和成交费用必须来自同一个 Runtime `OnlyFeeResolver`；Order、Risk 和 Broker 均不得持有第二套佣金公式。

## 1. 边界与所有权

每个 Trading Runtime 独占一个 `OnlyOrderManager`，它是该 Runtime 订单状态、版本和索引的唯一可信来源；同一
Trading Runtime 的多个 Cluster 共享它，但 Cluster 只能使用自动绑定 Runtime/Cluster Scope 的 `ctx.orders`。
Order 组件不实现 Risk、Position、Account、Trade 管理、撮合或真实券商连接。

Research Runtime 不拥有 Order authority，也不为复用该接口而创建 OrderManager。

## 2. Request、Entity 与 Snapshot

`OnlyOrderRequest` 表达策略意图，只包含 request ID、Instrument、方向、类型、数量、TIF、可选账户、
价格、标签和元数据；它不包含 Runtime、Cluster、Order ID、Venue ID、状态或成交。第一阶段只接受
MARKET 和 LIMIT，并显式验证价格与 GTD expiry。`OnlyCancelOrderRequest` 是独立幂等命令。

`OnlyOrder` 是 Manager 私有的受控可变聚合，不能从 Context 或 Query 获得，也不能直接赋值状态。
所有外部读取均返回 frozen、可序列化的 `OnlyOrderSnapshot`，其中包含 Scope、身份、状态、数量、均价、
各生命周期时间、version、外部序列以及 rejection/failure。

订单标识使用 `OnlyOrderRequestId`、`OnlyOrderId`、`OnlyClientOrderId`、`OnlyVenueOrderId`；成交去重还使用
`OnlyTradeId` 与 `OnlyVenueTradeId`。Backtest 的 Order/Client ID 生成器按 Runtime 独立递增，固定输入可重放。

## 3. 状态机

```text
CREATED → SUBMITTED → ACCEPTED → PARTIALLY_FILLED → FILLED
                        └────────→ PENDING_CANCEL → CANCELLED
SUBMITTED → REJECTED | FAILED
ACCEPTED/PARTIALLY_FILLED → EXPIRED | FAILED
```

Fill 可先于 Accepted 到达；迟到 Accepted 只能补充 Venue ID，不能把 PARTIALLY_FILLED、FILLED 或 CANCELLED
回退到 ACCEPTED。取消后迟到 Fill 可记录为警告事实并累计成交，但状态保持 CANCELLED。取消订单的
可执行剩余量为零；Snapshot 的 `remaining_quantity` 保留未成交量以维持数量守恒，历史 `filled_quantity` 和均价仍保留。非法、重复、过期或冲突更新不改变 version，
不产生事件，分别返回 `INVALID/DUPLICATE/STALE/CONFLICT`。

部分成交按 Decimal 加权：`(旧均价×旧成交量 + 新价格×新成交量) / 新累计量`，使用价格精度和明确舍入；
Overfill 被拒绝。价格与数量使用 `OnlyPrice/OnlyQuantity`，不使用裸 float。

## 4. Manager、Query 与 Context API

Manager 维护 request/client/venue ID 唯一索引，以及 Cluster、Account、Instrument、open/recent 索引。
Rust Manager 的 `snapshots()` 借用完整当前 Order Snapshot 集合，包含终态订单，不过滤 cluster；仅供 owning Execution 在完成 source guard 后校验完整关系，不能作为策略跨 cluster 查询入口或授权。
`OnlyOrderQueryService` 只返回 Snapshot。所有 submit 在创建 Order 前同步经过 Runtime 的
`OnlyRiskService`，Risk REJECT/ERROR 返回结构化结果且没有 Order 或 Execution 副作用。策略 API 为：

```text
ctx.orders.submit(request)
ctx.orders.cancel(request_or_order_id)
ctx.orders.get(order_id)
ctx.orders.require(order_id)
ctx.orders.list_open()
ctx.orders.list_recent(limit)
```

一次 submit 是一个逻辑 Order planning cycle。启用 realtime execution reference 且请求增加风险时，Runtime 在 cycle 起点只 capture
一次 immutable realtime snapshot，并解析一个 explicit effective planning price：LIMIT 使用 request price，MARKET 使用已接受的 Trade
reference price。该 planning price 不改变 Order type，也不是 fill 预测；Risk、fee/funding、Risk reservation、Account/Strategy cash
reservation 与 margin reservation 必须复用它，不得在同一 cycle 重新读取 mutable latest Trade 或在 reference admission 成功后回退
到 Bar close。durable Order Intent 继续保存 exact snapshot/update/Trade/profile 与 resolved price 的 causal evidence。

查询和撤单自动限制为当前 Cluster；View 不暴露 Manager、Gateway、`apply_fill`、`set_status` 或 Venue ID 修改。
Cluster 停止、失败或 Runtime 不可接单时拒绝命令。

## 5. Command、Update 与 Event

策略命令、查询和状态修改都是同步函数调用。调用链固定为：创建本地 Order → 发布 CREATED → 调用
ExecutionService → transport 收到后变为 SUBMITTED → 发布 SUBMITTED。Execution submit 收到不等于
Venue Accepted；cancel 收到只进入 PENDING_CANCEL，不等于 CANCELLED。

Broker 数据必须先标准化为 `OnlyBrokerInboundUpdate` 子类并进入 Runtime Inbound Queue，再由 Runtime 所属
`OnlyExecutionProcessor` 将其转换为内部 `OnlyGatewayOrderUpdate`，按固定跨组件顺序调用
`OnlyOrderUpdateProcessor.process()`。Manager 完成校验和状态变更后才构造过去式 Order Event，Publisher
再投递到 Runtime EventBus；Event handler 不驱动订单状态机。事件保留 Runtime/Cluster Scope、纳秒时间、
稳定序列和变更后的 Snapshot。

Generic T0 Cash 的 LIMIT BUY OPEN 与 LIMIT SELL CLOSE LONG NETTING 每个 Fill 均由统一 Planner 生成不可变 Prepared
Transaction。Close Order 在每次 Projection 中累计 filled quantity、remaining quantity、price quantity 与 fill count；中间
Fill 保持 `PARTIALLY_FILLED`（在撤单等待期间保持 `PENDING_CANCEL`），最终 Fill 才进入 `FILLED`。部分成交后的
Cancelled/Rejected/Expired 使用独立 `ORDER_TERMINAL` Projection，保留已有 Fill 并且不伪造 Trade ID。

## 6. Execution 与 Gateway Port

`OnlyExecutionService` 是 Order Service 的窄执行端口；`OnlyTradeGateway` 定义连接、提交、撤单和标准化查询
的抽象边界。`OnlyPlaceholderExecutionService` 与 `OnlyPlaceholderTradeGateway` 只记录调用并明确返回
“已收到”，不生成 Venue Order ID、Accepted、Cancelled、Fill 或 Trade，不连接任何 SDK。

## 7. 幂等、乱序、序列化与并发

创建按 request ID 去重，Fill 按 trade ID/venue trade ID 去重，外部更新按 event ID 和 sequence 判定重复、
过期或冲突；Venue Order ID 在 Runtime 内唯一。Snapshot、Fill、Update 和 MutationResult 使用版本化 DTO，
Decimal 与 Unix 纳秒无损往返。

首版 Backtest Manager 只允许 Runtime 所在线程同步调用，不在 Manager 内加锁。目标 Sim/Live 的异步 Adapter 回调必须
标准化后排入 Runtime 单写线程；尤其 Live 的 Broker SDK callback 不能直接修改聚合。

## 8. Demo 与已知限制

对应 tests 覆盖创建提交、显式 Accepted/部分成交、撤单、重复成交、乱序和 Context Scope。
当前已有 Pre-Trade Risk Pipeline、Risk Reservation、Position/Allocation、Account 与持久化 ExecutionProcessor；受支持
的 Generic T0 Cash BUY OPEN 和 multi-fill Long CLOSE 使用 durable commit、ordered Projection 与 Recovery。SIM 已完成
realtime Virtual Broker、gap/reconnect、checkpoint/restart 的 Gateway/Trading Kernel 装配；Real Broker、Short/Hedging 与
Futures/Margin 仍留待后续阶段。

## 9. Position 归属衔接

Order Snapshot 的 `cluster_id` 是后续 Position Allocation 的归属依据，必须从请求创建持续保留到 Fill/Trade。
OrderService 通过窄 Position Reservation Port 在卖单 Risk ACCEPT、Order 创建后立即建立预占，并在发送/券商确认时推进
阶段；标准化 Fill、拒单、撤单和过期回报消费或释放预占。OrderManager 本身不直接依赖或修改 Position；账户 Position、
Allocation、Account 与 Risk 的完整成交编排由当前 Runtime 单写入者完成；未来 ExecutionProcessor 只能抽取该顺序，不能改语义。

Backtest Runtime 通过 ExecutionProcessor 把标准化 Fill 编排到 Position、Allocation、Strategy Ledger 和 Account。
Virtual Broker Matching Engine 负责撮合；Placeholder 仍不生成成交。

ExecutionProcessor 阶段替代上述 Runtime 直接编排：所有 Broker Update 必须经 Queue 调用 Processor。Processor 调用
`OnlyOrderUpdateProcessor` 时关闭其旧的 Event/Reservation side effects，先取得有效 Order Mutation，再在完整链成功后提交
Order facts，并在固定 Reservation 步骤统一消费/释放。独立 Order 组件测试仍保留默认旧参数以验证自身正式 API。
## Account 与 Broker 接入

OrderService 在 Risk ACCEPT 后协调独立的 Risk、Account Cash、Strategy Cash 和 Sell Position Reservation，再调用
ExecutionService。Execution 同步 `received` 只令本地 Order 进入 SUBMITTED；Accepted/Rejected/Fill/Cancelled 必须由
Broker Update 经 Runtime inbound queue 到达。重复 update ID 幂等，迟到回报不能令终态回退。


## Rust component: canonical lifecycle and recovery

`crates/order/` is the Rust Order component and depends on Domain and the shared JSON library. The Rust Execution library coordinates ordering and durable economic transactions. Order does not dispatch to Broker, approve risk, reserve cash or positions, publish economic facts, or grant activation. Public control belongs to the product host. The current restore entry accepts Rust Order checkpoints. Interpret historical Python checkpoints using the original release and its format.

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

Partial Fill retains PENDING_CANCEL, final Fill becomes FILLED. Terminal orders reject new Fills per ADR0049; the old direct-Python
cancelled-late-Fill behavior is not claimed equivalent. The canonical production durable transaction planner still owns venue-fact
handling and economic recovery. This component cannot discard/acknowledge an unhandled real venue fact on its behalf. Exact cumulative
price-times-quantity is retained; weighted average rounds the exact integer ratio once, half-even, at final price precision. Domain
Snapshot preserves requested = filled + unfilled quantity for terminal orders; `executable_remaining` separately returns zero there.
A new unretained cancel request while PENDING_CANCEL is INVALID; the retained original request still replays as DUPLICATE.
Nested fee Money amounts are bounded before arithmetic-bearing Domain decoding. Supplied fee binding/estimate/funding values install atomically and Domain validates their relations. Order implements no fee formula
and installs no implicit zero contract; corpus zero fees are explicit hermetic test fixtures.

Component command/checkpoint schema1 is closed and independent of Python persisted formats. Each applied transition returns a scoped
fact binding input hash, cause, outcome, sequence and resulting Snapshot. Checkpoint contains exact config, the complete applied-command
journal and reconstructed state/receipt/index commitments. Fresh restore verifies caller-retained SHA-256, canonical encoding and exact
config, replays all commands into a candidate, requires every one APPLIED, compares the complete state, and atomically installs it.
Bad recovery leaves receiver unchanged. A coherent alternate history plus attacker-chosen expected digest is not authenticated.
No business stores, projections, migration or real service upgrade are implied by this component checkpoint.

通用 `Manager::new` 保留 64 单、4096 条已应用命令、4 MiB 日志和 16 MiB 检查点限制。有限现金下一开盘路径由配置 5 选择 `new_finite_cash`，终态订单退出活动集合，累计订单、命令和日志不占用新交易名额。原命令、别名、回执和终态保留在完整历史，按外部预期配置重放，原检查点 1 按命令原顺序编码。两条路径均核对 32 KiB 单命令、64 KiB 单快照和十进制边界。分段中的计数溢出、字节或分配错误终止计算。
Decimal coefficients are bounded to1024 digits and scale -256..256 before arithmetic. Capacity failure precedes mutation; journal
compaction is a future owning recovery design, not an automatic reset. Existing formal execution may not use this component until
admission, durable transaction, retained-history and product gates are implemented.

Python reference audit found request-ID-only duplicate checks, direct entity pending-cancel behavior differing from the durable
reducer, identity sets without payload equality, and incremental restore into an existing receiver. Rust follows current canonical
requirements instead of copying those defects. Common valid financial/status trajectories and fresh restoration are checked against independently expected vectors by the native owner. The literal output checker no longer imports the Python Manager. The native Order fixture test independently derives the retained request and complete fee/funding records and checks their exact regeneration. Corrected/unsupported reference paths are tested separately; comparison
does not certify complete implementation or persisted identity equivalence.


The Rust `order` Manager implements `Clone` only as an independent in-memory data copy. It retains the exact configuration, complete canonical journal, state, receipts and indexes; later mutation of either copy does not mutate the other. Cloning performs no I/O, recovery, reconciliation or dispatch and grants no Runtime admission, source freshness or durable write authority. The owning Execution composition must prove its actual source independently; persisted bytes still require the existing complete checkpoint restore reader. Clone does not authenticate caller data or replace crash/restart recovery.
