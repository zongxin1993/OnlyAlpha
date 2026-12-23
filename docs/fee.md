# Fee 组件

正式链路为 `Market Fee Pack + Account Broker Fee Contract → Applicability Resolution → Order Binding v2 → Policy Resolution Proof → Fee Assessment → Order Fee Accrual Authority → Fee Application Ledger`。
Resolver 只计算规则目标；独立的 Runtime-owned Order Fee Accrual Authority 把目标转换为当前 Fill 增量；下游只消费不可变
`OnlyFeeApplicationInstruction`，不查询 Schedule，也不重新计算最低佣金。

Market Pack 只能拥有 Market/Venue/Regulator/Clearing schedules；Broker Contract 只能拥有 Broker/Platform schedules，并以
显式 Account scope 与实际 Broker authority 校验。配置必须分别提供 `market.fee_pack` 与
`accounts[].broker_fee_contract`；缺失 Contract 不表示零费用。Simulation 也使用有 identity/version/fingerprint 的显式零费用
Contract。

Schedule identity 带 `MARKET`/`BROKER` namespace。Scope（market、venue、instrument class、broker、account、currency）是
resolution 条件，不是描述字段。ORDER_FIXED 在订单接受时冻结 exact version；FILL_EFFECTIVE 冻结 family/scope，成交时按
trading day 解析 exact version。`OnlyFeePolicyResolution` 证明 Binding、Pack、Contract、Scope、Schedule 和 Policy 的一致性，
Fee Engine 只消费这份 proof 与 Basis Provider 输出。

每条 `OnlyFeeRule` 通过显式 Formula、Basis、Direction、Resolution、Rounding 和 Pipeline 声明完整语义，并声明作用域：

- `FILL`：当前 Fill 的百分比、逐单位或固定最低费用就是本次增量；
- `ORDER_CUMULATIVE`：使用订单累计数量与名义金额计算 target，本次只收 target 减去此前累计已收费用。

`minimum`/`maximum` 不用于推断作用域。累计差额为负时 fail closed，不能借当前 Fill 静默冲销；未来由 Fee Adjustment
Transaction 表达 Supplemental Charge 或 Refund。Broker 返回的是独立 `OnlyExternalFeeEvidence`，不得进入本地 Fee Engine 或
覆盖历史 Application；累计订单报告只能经 `FEE_RECONCILIATION` 与当前有效累计费用比较。

`ORDER_FEE_ACCRUAL` 与单笔 `FEE` 是不同 Projection Component：前者 entity scope 是 Order，保存每个 component 的累计
raw/target/applied 以及 Fill count/version；后者 entity scope 是 Fee Application。两者都支持 codec、Projection replay 和
checkpoint。Authority 输入侧详细决策见 ADR 0060；durable accrual/application 决策见 ADR 0059。

[A 股费用插件](../plugs/onlyalpha-market-cn-ashare/README.md)的 `CN_A_SHARE_PRODUCTION_MARKET_FEES@2025.06.30` 覆盖沪深普通人民币现金股票，从 2025-06-30 起适用。市场费包包含卖方印花税与双边过户费。券商佣金及最低佣金取自冻结的账户合同，最低佣金按订单累计口径 `ORDER_CUMULATIVE` 计算。监管费和交易经手费已包含在客户佣金中，禁止再向账户单独扣收。测试费包不能用于正式装配。费包本身不授予交易执行资格。

Order 创建时的 fee estimate/funding plan 属于同一次 Order planning operation。LIMIT 以 Order price 计算；启用 realtime reference 的
risk-increasing MARKET 以该 operation 已解析的 explicit planning price 计算。Fee Resolver 不重新读取 mutable realtime state，生成的
`funding_plan.principal_reservation` 必须与随后 Account/Strategy cash reservation 使用的 principal 完全一致。成交费用仍以 venue Fill
事实和既有 Fee Authority 计算；planning price 不成为成交价 Authority。

## Rust Fee component boundary

`crates/fee/` depends on Domain and the shared JSON library. It owns exact scoped rule binding, assessment/estimation, per-component accrual/application, typed queries, external evidence lineage, forward adjustments and Fee risk blockers. Concrete schedules and basis translation remain plugin inputs. The schema1 component IR uses explicit day ordinals, UTC nanosecond instants, exact source snapshots and bounded Decimal inputs. Historical Python Fee records retain their original format. Fixed rules retain their exact binding when current schedules expire; effective families require one matching scoped version. Decimal spelling and registry order do not create new semantic identities.

Execution consumes Fee applications and freezes the Fee checkpoint in Execution metadata schema4 within the existing ordered commit. Its explicit admitted cumulative-target port remains subject to owning Runtime source authentication; an integrity digest does not prove producer authority. Aggregate targets do not manufacture detailed component evidence. Fee adjustment outputs are immutable instructions; they do not themselves write Account/Strategy Ledger state or authorize trading. Official full fee-reconciliation transaction admission remains an R3–R8 Runtime integration gate.

[费用库](../crates/fee/README.md)以独立的逐笔和累计预期值核对计费、舍入、累计与对账。

逐 Fill 的非零费用只在无 bounds、无 fixed term 且 FLOOR 舍入时可直接使用完整 Order basis 上界；其他逐 Fill 规则要求明确 maximum fill count。保守 maximum 使用完整 Order basis 的单 Fill target 乘该 count：每个非负 Fill basis 不超过完整 basis，公式、bounds 和 rounding 均单调，因此覆盖每个 Fill。该值是安全上界，并非最紧费用预测。缺失相关 liquidity 不构成 non-match。外部金额和 admitted target 必须精确符合货币精度。aggregate admission 缺失 broker/economic-time 查询证明时，typed query 明确 unavailable。

`Catalog::quote_one_fill` returns a private-field `FeeQuote` for one hypothetical whole-fill analysis. Its strict subject carries the existing scoped fields except `order`; execution identity fields such as `order` and `trade` are rejected. The schema1 `ANALYTICAL_ESTIMATE` record binds the exact Catalog, subject, day, time, whole basis, liquidity, selected component identities and charge/rebate targets. It shares the real assessment's basis validation, formula, bounds, rounding and schedule selection. It constructs no Order Binding, Trade, Assessment, accrual or Application, and grants no trading permission. The whole basis is used for both fill and order-cumulative rules; it is not a split-fill forecast or a fee application.

The experimental Binance next-open plugin's `analytical_entry_quote` uses its same immutable model policy, dated rules and Fee Catalog, preserving the independent modeled price precision and typed settlement currency. Its record additionally binds the exact context and explicitly retains `venue_acceptance_proven: false`. This supports a same-size/cost buy-and-hold analysis without manufacturing Strategy or venue Fill facts; the caller separately declares its mark-to-last-close and no-exit-fee convention.

## 有限现金回测的整笔成交

Execution 配置 5 在核对冻结的 `NEXT_OPEN` 整笔成交模型、规则、初始资金和单一现金标的后，显式选择 [`Manager::new_finite_cash`](../crates/fee/src/manager.rs)。工作状态、冷恢复和结果复核都须由同一配置选择费用路径。费用检查点本身不能授权切换构造方式。

调用方须核实原成交、订单、来源、策略簇、版本、币种与 Runtime 序号的关联。费用组件只接收 `ADMITTED_TARGET`，按货币精度核对收取和返还金额。一个整笔成交订单只能产生一次费用应用。相同成交和原件重投查回原回执，冲突的成交、指令和来源引用均拒绝。没有成交就没有本笔费用应用。该路径不增加明细对账能力，通用 `Manager::new` 的累计容量和增量计费规则保持原样。

费用原件和返回结果随有限回测保存在内存中。分段不重置来源索引、成交身份、累计计量或状态版本。检查点继续使用版本 1，按原序输出全部命令和完整状态摘要。配置 5 的 `history` 按实际命令数增长，逐条核对结构、来源、顺序和回执。单条命令内的数组仍限 4,096 项，通用构造仍按显式容量准入。已计费订单不占用在途名额。恢复时在新实例逐条重放，再与完整检查点核对。失败不能改写原持有者或生成经济拒单。
