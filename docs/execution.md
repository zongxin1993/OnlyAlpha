# Execution Authority

The durable Trade chain is `Broker Update → immutable Prepared Transaction → Runtime Persistence Store → ordered Projection →
Projection Ready → durable Outbox`. Each Fill is an independent transaction; the Order is the cumulative authority.

PR4.3.2 opens Generic T0 Cash LIMIT BUY OPEN partial-fill accounting. Order alone determines terminal Fill; Position/Allocation
retain exact cumulative cost; independent Order Fee Accrual converts cumulative fee targets into Fill deltas; cash and Risk
reservations consume incrementally; Account, Strategy Ledger and Risk receive explicit deltas. Each Fill remains one immutable,
Projection Ready transaction with a contiguous per-Order Fill index. Duplicate Fill identity is idempotent and conflicting payload
fails before authority mutation. See ADR 0049, ADR 0050 and `execution_trade_planning.md`.

PR4.3.3 adds the plugin-owned deterministic Virtual Broker Fill Plan and complete Generic T0 Cash LIMIT BUY OPEN Multi-Fill
Recovery. WHOLE, legacy MAX_PER_BAR and explicit SCHEDULE share one execution chain; ONE_PER_BAR and ALL_DUE produce one
independent immutable Runtime transaction per Step. Broker execute-before-publish, Commit, Projection, Outbox and partial-plan
checkpoint boundaries recover through the existing phases. The same Fill Plan is now also proven for Long Close.

PR4.4.2 completes the deliberately narrow Close slice in that same chain: `GENERIC_T0_CASH + LIMIT + SELL + CLOSE + LONG +
NETTING`, cash account, one currency and Margin disabled. Every partial or final Fill is an independent transaction. The Planner captures existing Position, Allocation,
Position Reservation, Risk Reservation, Account, Strategy Ledger, fee, settlement and valuation authority before producing one
immutable transaction. Its projection order is Order, Position, Allocation, Settlement, Order Fee Accrual, Fee, Account,
Strategy Ledger, Position Reservation, Risk Reservation, Risk and Valuation. Removed non-durable execution source is absent;
unsupported shapes fail closed.

Position is the single realized-PnL authority: `(fill price × fill quantity - exact released cost) × multiplier`. Position and
Allocation use one cumulative-cost reducer; partial fills release `cumulative cost × fill quantity / quantity before`, while the
final Fill releases every remaining cost unit and sets cumulative cost exactly to zero. Allocation, Account, Strategy Ledger and
committed fact consume that exact delta. Gross cash inflow is sale notional,
net cash inflow is notional less the authoritative Fee instruction. Close carries no cash Reservation; its Position Reservation
is consumed inside the same ordered projection batch. Existing Fill identity/index, Coordinator, recovery phases, Event Gate and
at-least-once Outbox semantics are unchanged. Partial Fill Cancel/Reject/Expire uses an `ORDER_TERMINAL` transaction with stable
`ETERM-...` identity, no Trade ID and four ordered projections. Same identity/same payload is idempotent; a conflicting payload
fails closed. Terminal Facts are excluded from Trade Results. Short, Hedging, CloseToday/CloseYesterday, Futures/Margin and
SIM/Live products remain outside this implemented Backtest scope. SIM 的相同经济 shape 由共享 Trading Kernel 和独立 streaming
product tests 证明；Live 仍是未来目标。See ADR 0053 and ADR 0068.
# Attributed Close Cost

`OnlyTradeExecutionTransactionPlanner` 在 reducer 前创建 `OnlyAttributedCloseCostAuthority`。只有 builder 调用平均成本归约函数；Position 和 Allocation reducer 安装 Authority 给出的 after state，不再独立计算 released cost 或 PnL。缺失 Allocation、scope 冲突、数量不足或 Position 成本无法由 Allocation 聚合解释时，在 commit 前 fail closed。

## Rust component execution boundary

`crates/execution/` composes the isolated Order, Position, Account, Strategy Ledger and Risk libraries through public immutable inputs and their canonical checkpoint/restore readers. Domain, Fee, Settlement, Margin and the canonical Broker fact vocabulary supply the associated contracts. This library is not an activated Runtime participant, second production persistence store or LIVE permission.

Configuration schemas 1 and 2 provide single-currency Generic T0 Cash LIMIT or MARKET BUY OPEN / SELL CLOSE LONG NETTING, including admission, explicit submission outcome, external acceptance, pending cancellation, partial/full fills and terminal cancellation/rejection/expiry/failure. Explicit scoped plugin fee cumulative targets produce incremental cash charges/rebates; settlement requires a proved Generic T0 cash/settled-quantity instruction. No missing fee, market permission or settlement is interpreted as zero/available. Position remains the single attributed close-cost authority, including fractional proportional cost and the final all-remainder rule. Non-cash cost/PnL preserves exact admitted precision; currency settlement amounts retain their owning money precision.

MARKET requests retain `price: null`. Their admission `market` proof requires an explicit canonical `reference_price` (`schema_version`, `value`, `precision`) to bind notional and the funding envelope; the reference is not an Order limit. The existing scoped market evidence occurrence and committed input bind that value. A MARKET Fill requires its own explicit `price_precision`; the exact positive Fill price must fit that declared precision without rounding. Reference and Fill precision are independent of the instrument's venue order-price precision, which is not rewritten. LIMIT admission, limit checks and Fill wire fields retain their existing semantics. Both shapes continue through the same fee, cash/position reservation, Risk budget, commit and recovery authorities. Actual Fill notional must remain within the admitted reservation budget; missing reference, precision, funding or fee/settlement proof fails closed. This bounded native support does not re-authorize historical facts or extend the older capability-policy-v1 resolver.

The Execution envelope and retained ADMIT payload1 remain unchanged. Explicit ADMIT payload2 adds exactly `settlement_fill_contract` to the existing request, Fee contract/budget, market proof, Order identity and collateral fields. It is restricted to BACKTEST MARKET Orders and a one-Fill model. The contract fields are `schema_version: 1`, `kind: BACKTEST_WHOLE_FILL`, `maximum_fill_count: 1`, the complete `model`, `model_fingerprint`, and `fee_estimate_assumptions_fingerprint`. The model has schema1, `kind: GUARANTEED_WHOLE_FILL`, BACKTEST, a maximum of one Fill, `configuration_fingerprint` and `policy_fingerprint`. Configuration must match the actual canonical composition; policy must match the canonical request's retained `metadata.replay_policy`; Fee assumptions must match the actual Order Fee estimate. All shapes and fingerprints are exact. A caller-supplied SHA without that manifest cannot select this profile.

The canonical Settlement owner retains the admission contract and reserves one possible whole Fill instead of all quantity quanta. Execution retains the same binding with the Order relation and rechecks it before a Fill; both owners reject any partial or distinct second model Fill. An actual whole Fill still traverses the existing Risk, funding, Fee, Order, Position, Ledger and Account paths. SIM/LIVE reject payload2 and retain their existing resource semantics; there is no venue-specific Core rule or permission inferred from a model DTO. Settlement schema2 marks the new retained resource profile inside the existing atomic metadata projection, without rewriting old ADMIT or conservative Settlement records.

Prepared payloads lock complete before/result component identities and exact immutable result checkpoints, including receipts/indexes. Construction and transport decode perform complete canonical, identity, payload/projection hash and Event validation. The payload and planner-origin marker are private immutable fields; coordination and ordered projection installation consume that validated typed value rather than re-encoding the same value for pure integrity checks. Exact current Store records, predecessor Ready, configuration/sequence, before/result and owning component installation checks remain mandatory. An opaque planner-produced value is required for a new commit. Decoded transport values can only recover an already committed exact Store record; a digest is integrity proof, not producer authentication. Source admission/authentication remains the future official Runtime adapter's responsibility. For cash configurations, replayed frozen component commands validate component state without rerunning Execution Planner, fee schedules, market rules or mutable queries.

An original in-process plan may privately retain its actual post-plan typed owners as a rebuildable data optimization. This representation is absent from canonical bytes, hashes and equality; `Prepared::clone` drops it while preserving the original planner marker, and transport decoding never creates it. The coordinator may pass that original plan to its private continuation only after the actual committed record matches its complete canonical payload. Before even an idempotent projection return, the selected retained owner's actual complete checkpoint Value and digest must exactly match the original projection result; a present mismatch is an error, never a fallback. Only the selected Order/Position/Account/Ledger/Risk manager is independently copied, after the original before/result and projection-order gates. Sequence, pending progress and other owners are not copied. Execution metadata keeps the original schema/Fee/Settlement/Margin restore and valuation checks. A plan without this transient representation, including all decoded durable history, follows the original complete restore path; Ready marking, completion and restart recovery are unchanged. No typed copy supplies Store, dispatch or publication authority.

Within one immutably borrowed read operation, complete current-owner and configured-genesis checkpoint images are captured once and reused by the existing Ready, lineage, complete-source and reconciliation checks. Store observations and all transaction/scope/owner comparisons remain independent checks; no caller payload or retained image supplies a grant. The planner independently copies its already source-checked typed data before applying the explicit input and constructs the same complete canonical before/result payloads. Persisted checkpoint restoration still invokes the original complete reader. No image is cached as a source proof across calls or mutations, and checkpoint schemas, bytes and economic histories remain unchanged.

The Store port is the sole durable execution authority: atomically commit Prepared + pending Events, verify the immediate predecessor Ready, install ordered component results, durably mark Ready, then expose business/outbox results. Public technical projection installation requires the exact owning Store record; completion requires its observed Ready state. Events have stable identity and at-least-once delivery. Applied progress is a rebuildable index. Failure retains the installed prefix, blocks new plans and proceeds by forward recovery; no cross-component rollback, blind UNKNOWN retry or alternate order identity is introduced.

New-risk history budgets cannot block accepted observations, fills, cancellations, releases or proved close. Extended safety history remains complete and fresh-reader recoverable. These admission ceilings are not physical storage quotas; the official durable owner still needs storage pressure handling. Actual-file test adapter reopen evidence is technical library evidence, not official Runtime startup, Shipping UI or deployment-upgrade certification. See the [design](superpowers/specs/2026-10-19-rust-execution-design.md) and existing migration gates.

Rust Prepared schema1 is an isolated comparison representation with ordered atomic component groups: Order, Position+Allocation+sell hold, Account+cash holds, Strategy Ledger+cash holds, Risk, then Execution fee/settlement/identity metadata. The full committed payload binds every result before installation; all prefixes remain non-business-visible. It is not Python Prepared schema4, does not decode that wire format, and does not change the existing formal Runtime projection order. Official admission must resolve the owning integration/public-contract and history gates atomically; this library introduces no adapter or compatibility fallback.

Position alone maintains exact cumulative realized PnL per Allocation cycle and emits the difference between successive half-even currency targets. Consumers retain an explicit residual from exact cost, authoritative settlement and Money realized deltas; Ledger PnL equity includes that independently accumulated residual. This preserves each final currency remainder without recalculating Position cost in Account/Ledger. Allocation inputs carry exact identity, cycle, result version and exact/Money realized state; a new cycle cannot erase lifetime ledger PnL or reuse an old identity. The Python per-Fill rounding path is a classified reference deviation on fractional residual cases; correct common integral vectors remain comparable.

Rust Execution restores each owning component through its Rust reader. Position and Strategy Ledger validate checkpoint schema2 and reject schema1. Account recovery checks the checkpoint version and applicable funding and position context. The [component restore entry](../crates/execution/src/components.rs) coordinates these checks. Current product durability and its integration boundary are described in the [Runtime recovery contract](rust-runtime-persistence.md). Historical Python formats are interpreted from their original release and retained artifacts.

Generic T0 monetary inputs explicitly bind currency, resolved notional and HALF_EVEN settlement rounding. Position retains raw price-times-quantity cost. Ledger accumulates settlement-versus-cost/realized rounding residual from validated trade deltas; Account consumes the sum of those owning residuals. The residual is not inferred from the equity equation. Full Ready-prefix causal hashes must connect genesis to the current projection before query, admission or completed recovery.

Market and valuation source references identify immutable evidence occurrences within their respective family. Reuse for a new request, watermark or payload is rejected. Positive quantity/exact gross can resolve to zero currency settlement; this does not make the Fill absent or waive price/quantity/settlement proof.

Rust cash Settlement now consumes explicit Calendar/policy input and owns registration plus `SETTLEMENT_MATURITY` through the existing coordinator; metadata schema5 replaces the former settlement alias-only map. See [Settlement](settlement_model.md#rust-settlement-responsibility-and-admission-boundary) for supported economic shapes, preserved resource bounds and deferred activation/history gates.


Native metadata schema5 includes the Margin owner. Explicit collateral declarations join ADMIT/FILL/TERMINAL atomically; UNKNOWN/cancel request do not release, actual closing Trade relations determine lifecycle-bound release. The existing six projection groups and Store authority remain. See [Margin](margin_model.md#rust-margin-responsibility-and-consumer-boundary) for capability and source-admission boundaries.

`VALUATION` freezes a complete current Position source and explicit mark facts in one no-Fill transaction, updates Account via opaque source-derived effects, and revalues all Cluster Ledgers against their own complete Allocation relation. Account checkpoint schema4 and Execution metadata schema5 reject raw/old shapes without fallback. See [Valuation](valuation.md). No Runtime activation or business-history migration is implied.

## Rust Runtime Ledger Reconciliation

The source-bound read-only query `Components::reconcile` consumes the exact current complete Ready prefix and all configured Account/Cluster owners. It replays the canonical Fee producer from committed Fill inputs, checks aggregate economics plus complete Trade attribution, and returns immutable diagnostics without writing any owner. See [the owning Contract](runtime_ledger_reconciliation.md). A matching diagnostic does not grant Runtime/LIVE admission or silently absorb per-owner rounding differences.

Account-authoritative [Runtime Portfolio Performance](runtime_portfolio_performance.md) uses the same complete Ready source guard and reconstructs its immutable timeline through the Account owner, without a new writer or Runtime/Backtest activation.

[Backtest Result / Final Seal](backtest_result.md) is the source-bound read-only result adapter over this composition. Its explicit completion scope is Execution transcript closure, not official Runtime activation or market-driver exhaustion.

The Infrastructure [native Runtime persistence adapter](rust-runtime-persistence.md) supplies the PostgreSQL formal-fact port
(`DurableFactPort`) and the in-memory session. It preserves this library's opaque commit capability and six-owner projection
order; it does not activate a formal Runtime.


Complete six-owner payload Values may be shared as a private immutable codec image while the component data is unchanged. This memo stores only the checkpoint data produced by the original owner readers, never Ready, Store, lineage, reconciliation or admission proof. Every outward source observation still reads its actual current Store and checks the complete owning lineage independently. Detached checkpoints are owned copies and cannot mutate the memo.

The candidate invalidates its own image before any planning mutation, including the checkpoint-based Risk-denial preview. Every projection-install attempt clears the image before calling an owner restore reader, including failed attempts. Component restore constructs and validates a fresh instance before replacing the old one. Sequence and pending-projection control are serialized from their current fields and are never part of this memo. Public checkpoint/Prepared schemas, canonical bytes and identity formulas are unchanged.

`Components::fork_ready` copies an independent typed in-memory head only after requiring no pending projection, the exact current Store head, and the original full reconciliation. The Runtime adapter reads the actual complete record source and reconciles the copy again. Planning may copy its already source-checked component data before applying its explicit input, without replaying its own checkpoint journals. These copies grant no commit, admission, external dispatch, source freshness or crash-recovery authority; persisted checkpoint readers and original recovery remain unchanged.


The private payload codec image stores the six complete Values and their canonical SHA-256 values together in one `OnceLock` initialization. The hashes are derived from those exact immutable Values and are invalidated with them before every owning mutation. Ready and reconciliation readers take their current-owner hash expectations only from that same private image; no caller can pair supplied hashes with unrelated Values. Actual Store/head, every retained row, scope, predecessor and Ready checks are still performed independently for every query. Configuration hashing may be reused within one immutably borrowed row scan without removing any per-row configuration comparison. This caches deterministic encoding data, never a successful source comparison or authorization.


Execution configuration schema1 retains its exact original fields, Account checkpoint4 constructor and genesis identities. Configuration schema2 adds only the mandatory fixed `account_checkpoint_version: 5` field and is restricted to BACKTEST. It selects Account's explicit `new_checkpoint5` constructor; there is no first-row inference, latest selection, retry of another codec or implicit conversion. The complete configuration participates in its original fingerprint, so the new variant has a distinct execution identity while the Strategy Revision remains unchanged.

Every Account projection must use the version selected by its Execution configuration. Cold restore, cached payload images, projection installation and original typed-after copies enforce this binding, including idempotent projection returns. Persisted checkpoint restore remains the owning reader's responsibility. Account checkpoint5 enforces its explicit 16 MiB bound on the equivalent complete expanded checkpoint; this BACKTEST resource profile does not impose a new bound on checkpoint4 or alter LIVE safety paths. Existing single-Step/Record decoder and transport limits remain unchanged.


The private immutable Prepared canonical body and its validated derived fields are shared by native `Arc`. Construction and cold transport decode each validate their complete body before deriving data. Cloning preserves the original planner-origin flag, shares an existing immutable expansion when present and drops the optional linear typed after-state. Compact copies retain exact canonical data while releasing optional expanded and typed state; passive observations also remove planner origin. Sharing data never creates that state or upgrades decoded data into a new-commit grant. Equality retains complete Value semantics, and `record()` returns an owned detached complete Value. Canonical encoding, identities, Debug and every Store/projection/source check remain unchanged; no Serde `rc` feature is introduced.


`Record::with_observed_flags` creates an independent data snapshot from an existing immutable Prepared and newly supplied flags; it rejects delivery before Ready. It shares only the immutable Prepared allocation and never changes earlier snapshots, the Prepared planner-origin marker or canonical body. Supplied flags do not prove Store readiness and grant no commit, completion, dispatch or recovery authority. Every caller must retain its original owning Store and source checks.

During a partial projection installation, a cold selected-owner digest reads only that actual owner's complete canonical checkpoint bytes and its owning SHA-256 result; Account still checks its explicitly selected checkpoint format. A warm complete codec image can serve the same selected digest without recapturing history. A cold selected read does not install a partial six-owner image. The final completion, public checkpoint and full-source readers retain their original complete six-owner captures and checks. No Store observation or readiness proof is retained by this optimization.


`Prepared::input_fingerprint` returns the unchanged SHA-256 of its complete canonical input. Original transaction-identity validation computes it from that actual immutable input. A private `OnceLock` shares only this derived encoding data together with the same immutable body across Clone; cold decoding creates and validates its own new body and memo. Neither the memo nor its initialization enters equality, serialized bytes, identity formulas or planner-origin authority. It does not certify a Store, source cut, Ready state or permission to commit.


`Record::observation_snapshot` explicitly removes planner origin and any transient typed after-state while sharing only the existing immutable canonical body and its pure input-fingerprint memo. It validates observed Ready/delivery flags with the original delivery-before-Ready rule, leaves the source and earlier snapshots unchanged, and grants no new commit, dispatch or Ready proof. The private Backtest Memory Store uses this passive snapshot when marking an already committed record Ready, preserving the original transport-roundtrip authority drop without copying or decoding its validated body again. Ordinary cloning and `with_observed_flags` retain their original origin semantics; external and legacy transport decoding still performs the full original canonical verifier. Full canonical bytes, equality, identity formulas, source checks and recovery readers are unchanged.


`Components::position_order_view` is a fixed current-use canonical read query, guarded by the same complete `ready_source` checks as `state`. Its current schema2 data fields are `schema_version: 2`, `orders`, `active_order_ids`, `position_accounts`, `position_allocations`, `economic_version` and `position_checkpoint_fingerprint`. Position, Account and metadata fields retain their original sources; the last field is the SHA-256 of the complete current canonical Position checkpoint. Under the same immutable owning query, each metadata Order reference passes the actual Order owner's scoped `get`, then its complete borrowed snapshot inventory is checked in reverse for exact identity, cluster, Runtime and Account and equal cardinality. Omitted, orphan, duplicate or foreign ownership cannot yield an empty activity list. The active IDs are sorted and use the original five terminal states; CREATED, SUBMITTED, ACCEPTED, PARTIALLY_FILLED and PENDING_CANCEL remain active, including a nonterminal Order with UNKNOWN submission. The pure typed status helper provides no Source, Ready or dispatch authority. Native consumers require schema2 and reject missing, duplicate or unowned activity IDs rather than falling back to per-Order source queries.

The query does not reconstruct Ledger timelines or Account receipt histories, calculate another economic result, change any checkpoint/identity bytes, or cache a successful source proof. Missing, foreign, unready and pending source remains unavailable. The complete state/checkpoint readers remain in use for callers that need them. Schema2 is an explicit current query contract; it does not convert retained facts or authorize another artifact to read historical work. The Order owner's borrowed `snapshots()` iterator includes its complete immutable current inventory, including terminal entities, without filtering or dropping missing metadata relationships.


Prepared carries a private, nonserialized pure-transition data slot alongside its exact immutable body. Canonical transport decoding and initial planning leave it absent. Only a successful private coordination continuation may establish it: the continuation must enter with no pending index, the exact predecessor sequence and all six actual current-owner hashes equal to the original six before-hashes, then perform the original ordered installation, Ready observation and complete validation. Partial/lost-index recovery, reused result owners and the full-Ready shortcut cannot establish a new slot. Clone may share this data with the same body without changing planner origin; passive observations still remove planner origin and typed after-state. The slot does not mean aggregate reconciliation matched, current source exists or any action is authorized.

A cold body must still pass the original independent genesis/ordered-owner replay to establish its data. A caller JSON field, fingerprint, successful child process, stored checkpoint or supplied target state cannot establish it. Source readers may reuse the validated immutable transition data only after freshly matching the complete actual record bytes, indexes, digests, scope, flags, sequence and six-owner lineage. No serialized bytes, identities, source/Ready proof or new commit capability are added.

Valuation metadata validation scans Account’s borrowed original valuation intents in their complete journal order. It retains every existing mark-shape, watermark, source-alias and exact final metadata comparison, while avoiding an unrelated complete Account checkpoint encoding and parse. This data access does not change the source/Ready, projection, recovery, configuration, time or economic checks.


The technical `Store` Port has an additive optional `read_prefix(sequence) -> Result<Option<Vec<Record>>, Error>` data query. Its default returns `None` without a head query or any `get` callback. Core then retains its original per-record `get` immediately followed by Account-format, Ready, exact sequence/configuration and complete six-owner lineage validation; it does not collect a generic Store before validating earlier records. `Some` must contain exactly the requested ordered prefix, which passes that same private row validator. Any query error, malformed prefix or failed row is terminal for this call and never falls back to point reads. These are observations of the same Store, not an alternative authority or successful-proof cache. Each preflight, ordered projection, mutation and completion retains its original independent source boundary.


Prepared retains one immutable complete canonical byte body with headers derived only after its original full verifier succeeds. Ordinary source checks read the original input, event, identity, configuration, six before/result hashes and explicit Account format from those same body-bound headers; they still check the complete actual Store prefix, current flags, scope, lineage, current owners and Fee history. Headers and fixed position/order data are rebuildable pure data, never Store freshness, Ready, planner or execution grants. New planned values must round-trip through the original bounded JSON reader without changing their meaning before compact observations can release their expanded form. Cold transport keeps its original canonical and full-body validation before deriving headers.

`value()`, detached `record()` and `encode()` preserve the original complete content and exact bytes. An explicitly expanded immutable Clone retains its sharing behavior; compact copies release optional expanded/typed state while inheriting the original planner marker, and passive observations always remove that marker. Record flags remain independent observations. No JSON decoder can create planner origin. Equality retains complete Value semantics, using exact-byte equality only as a data fast path. Encoded data, headers and expansion memos are private immutable derivatives of one body; no schema, hash formula or identity changes.

`Prepared::order_snapshot_data` retains only the exact Order rows derived from the same fully canonical Prepared body. It is data, not a Domain/source validator or activity proof. The original-journal reader still checks complete `OnlyOrderSnapshot::from_record` and exact roundtrip, unique Order ID/cluster, Runtime/Account scope, and the full bidirectional metadata relation before producing its schema2 query. Point lookups no longer expand unrelated Account, Position, Ledger or Risk history. The complete body, canonical bytes, hashes, coordinator, readiness and historical artifact obligations remain unchanged.

## BACKTEST 线性永续净仓

配置 schema 3 使用 Account checkpoint 5、Execution metadata 6。调用方显式绑定一个账户、策略分配、标的、结算币种、乘数、市场资源、策略指纹、来源、保证金分段、资金费时刻与 Fee Catalog。线性 NETTING/CROSS 有限回测接收限价多空开平。平仓只消耗原订单减仓预留。还可能成交的相反方向开仓会阻止新开仓。配置与输入走同一经济事务。

ADMIT payload 3 保存订单、规范请求和策略指纹。限价乘数量乘合约乘数确定名义敞口。交易现金本金为零，Fee 的现金预算和 Margin 的保证金预留分别由对应所有者消费。SUBMISSION 的 UNKNOWN 继续观察原操作。ACCEPT、FILL、TERMINAL payload 2 保留 Broker 原始记录、语义身份与内容指纹。Execution 调用 Broker 的 Fact 解码，并核对实际 scope、Order 和场所单。真实 MAKER 或 TAKER 选择费用分项，Fee 根据原绑定、成交与累计计费基础计算实际增量。Terminal 事实释放原订单剩余预留。

普通 MARK、INDEX 以 `ts_event` 归属经济槽，以 `ts_init` 按冻结来源交付。每个修订保留来源正文、原槽和独立事实身份，按连续修订号推进。当前槽的 MARK 修订从首次可见起更新观察值，价格的经济时点须覆盖最近一次仓位更新才可用于估值。旧槽修订只进入观察轨迹。INDEX 进入回放事实并供复核，估值和维护保证金继续使用 MARK。冷读从冻结来源核对回放区间内应交付的修订和 INDEX，缺失或时点不符时拒绝完成结果。

MARK 保留完整 Domain 标记价。Position 依据仓位方向和原价成本计算未实现盈亏。Account 与 Ledger 将该盈亏计入权益，Margin 以 Mark 更新维护要求。FUNDING 按 `mark_fact_id` 引用已应用的同边界 MARK。若该边界价晚到，且更新的 MARK 已用于估值，FUNDING 可以附上完整的 `mark_fact`。两条事实都必须已可见，且必须与同一冻结源切片的同一原行中派生的事实完全一致。迟到价格用于计算该笔资金费，当前估值和维持保证金仍取较新 MARK。两种事实必须匹配标的、数据版本、原始来源、提供方证据、来源序列和经济时刻。资金费按截点的负净张数乘合约乘数、Mark 与费率，并以结算币 HALF_EVEN 舍入。Account 记录 ECONOMIC/FUNDING，Ledger 记录内部 FUNDING，同一原资金费事实及边界只能结算一次。

配置 3 顶层可指定整数 margin_observation_capacity（1 至 512，缺省 512）。原配置内容进入 Runtime 绑定，解析后的额度写入 Margin schema 2 checkpoint。维护观测额度用完后拒绝新风险；第一次需要新维护额但无法取得证明时，Account 保存此前完整事务的最后确认金额、时间和来源，当前维护额和比率返回空值。原始 Mark 可携带独立于委托 tick 的 Domain 价格精度，继续估值并与 Funding 配对。已准入委托的成交、终态和抵押释放继续进入同一持久事务。

线性永续新单分别核对入场名义和全部在途委托完全成交后的当前 Mark 敞口，覆盖剩余数量及本单，核对冻结档位。在途订单的初始保证金若无法覆盖新单先成交后的最坏增量，拒绝新单。现有费用预留仍从账户及策略可用额中扣除，提交结果未知或仅请求撤单不会释放原额度。真实标记价越过有限模型末档时仍处理估值与 Funding；可由新事实重新证明维护额。

配置 3 的市场准入绑定生产者的 v2 编译正文及其实际 UTF-8 字节的 SHA-256。Domain 校验正文格式，重推公共与账户覆盖交集、编译时点、binding、tick/step、上下界及乘数。Execution 同时复核完整 limit_rules_fingerprint 和规则内容。ADMIT 使用实际请求、经济时点与原冻结策略绑定进行验证。

配置 3 仅支持原编译正文明确声明的 timezone=UTC、continuous_24x7=true。原 compile.as_of 所在 UTC 日期是 day_index=1，之后每个 UTC 自然日加一。每条输入的 trading_day 必须等于处理时间的 UTC 日期，day_index 必须符合该锚点；新 ADMIT 不得早于 compile.as_of。成交费用仍以原 Broker ts_event 的经济日选择费档，使用原委托绑定日和 UTC 日期差换算；处理时间晚到不会改变原费日。其他时区或交易日约定拒绝构造，不扩展到现金配置 1/2。

入场初始与维护要求从 Position 精确剩余成本乘合约乘数推导，只有 POSITION_NOT_FOUND 可作零。首档精确原点必须为零。配置 3 选择 Margin 的 `LINEAR_NETTING_CROSS` profile，由同池 OCCUPY 历史证明累计入场要求。平仓按 reservation ID 升序归还同侧原占用，随后按最新可证 MARK 的剩余敞口重新计量维护额。

配置 3 使用的通用经济投影必须与实际原市场编译正文一致：instrument、market_product、contract_type、position_mode、margin_mode、settlement_currency、multiplier、完整 margin_segments 及 funding_schedule。数值按领域十进制规范化后比较；原 binding、策略 SHA、静态规则 SHA、覆盖区间和 Funding 语义版本仍完整绑定。缺字段、模式重标或替换曲线拒绝构造，合成生产者必须表达同一组必需字段。

Funding 的经济边界筛选与签发时的完整成交 lineage 是两条关系。Position 从真实当前 Journal 重推 Account 和 Ledger 各自可核对的紧凑 lineage，再按 economic_time≤boundary 计算金额；两个消费者独立从自身已记账交易核对 lineage，不能把同配置的空或过期 Position 当作当前持仓。恢复旧 Funding 时，接收方在原历史重放到该处，使用当时已有成交 ID 请求 Position 的真实连续前缀重签；后续成交不追溯改写旧流水。已保留的同一规范 Funding 命令保持幂等，不追加第二笔资金。

经济输入从原 Run 绑定 source cut 和 Broker Journal 取得。晚到 Funding 保留原边界、可见时刻和原成交经济时间；Position 从完整边界交易史签发 FundingEffect。无论有无活动单，原来源须有首个满足 B < clock <= input.time 的 CLOCK 或 BAR，该步及此前 BAR 的实际 ts_init 已可见，并且所有已出生、经济时间不晚于 B 的成交原文及原 Ready 应用均已可见。缺少这些条件时拒绝处理，继续原观察和投影后可以接续。Account/Ledger 拒绝 raw Funding，恢复从真实 Position 与冻结来源重推相同 effect。精确成本与 Mark 先求差再投影货币精度；保证金冻结曲线须证明逐笔增量可由 Margin 消费，GTC 预算覆盖可达未来费档。

显式永续的 Position TRADE 以完整规范输入（配置、上游 cause、处理时刻及含经济时刻、价格、数量和关联的原交易投影）计算成交证据。Account、Ledger 只从真实 Position 已应用的该笔交易取得这份证据，并在各自 TRADE 中持久化；恢复按原 TRADE 的身份与关联重新取证。三个 owner 独立核对原输入证据。不同经济时刻的两条真实交易历史即使最终分配相同，也不能互用 FundingEffect。

资金费事务保留原来源绑定、首个闭合步序号、原步摘要和可见经济时钟。结算后新的 ADMIT 必须晚于该经济边界。已准入订单在场所时钟追平成交准入时刻后可正常派发，未知结果继续按原命令观察。

线性永续受控回放可在原市场切片中冻结资金费的名义槽、精确结算毫秒、仓位截点、纳秒观察时刻与规则版本。名义槽决定应结算区间和唯一性，Broker 用原成交顺序证明包含整个截点毫秒的闭合前缀。Runtime 在原始观察时刻或之后处理，微秒表示向未来取整。该结算 MARK 只用于资金费。入账和检查点恢复按同一冻结切片、截点及原成交计算。适用历史日程、账户资格截点和同毫秒顺序仍需从历史证据取得。

配置 3 的 FundingDraft 只表达经济计算值和来源候选。被动行的 ProjectionData::transcript 返回 TranscriptDraft，提供可比较的来源、统计和明细。原 Run 在持久 Ready 前缀上确认封存与结果身份。通用 coordinate、recover、投影安装与 Ready 查询遇到 Funding 或已含 Funding 的前缀时要求原持久化 owner。Runtime 从实际 Run、冻结市场来源和原场所/协议两条历史准备，按同一目的前驱提交，且在自己的持锁介质上确认六组投影和 Ready。

### 单次来源验证中的准入复算基线

`AdmissionPreview` 只复用同一完整 checkpoint 冷恢复得到的组件数据。每个输入仍在独立候选上执行
原 scope、序号、别名、风控和账户容量校验；不得将前一个输入的拒绝结果用于新输入。
调用方持有实际原始来源并逐次证明 checkpoint 的配置和精确前缀。完整内容变化时丢弃旧基线，
恢复失败不使用旧来源继续判断。上下文不得跨 Run、来源验证调用、进程或历史工件使用。
它不替代 Store/Ready/当前来源证明，也不生成提交资格。任意字节的 `Components::restore` 和
`Components::admission_rejection` 继续执行完整冷恢复，不以序号、摘要或之前的成功替代恢复校验。
