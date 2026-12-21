# Settlement Model

`OnlySettlementModel` 分别配置 asset settlement、cash settlement、asset availability、cash availability。
Execution 生成不可变 instruction，生产调用方必须使用版本化 Trading Calendar 推进业务日。

- Generic T0：资产和现金成交后立即可交易并记账。
- A 股：买入资产 T+1 可卖；卖出所得现金当日可再次交易；法律清算按 T+1 表达。
- T+N：使用显式 lag，不能使用布尔 T+1。
- Futures daily mark-to-market 是独立扩展模式，不套用股票证券交收。

当前 Account 不模拟提现；withdrawable cash 是保留边界，不能与 trade-available cash 混同。


## Rust Settlement responsibility and admission boundary

[Settlement](../crates/settlement/README.md) 负责现金证券的结算指令和到期状态，依赖 Domain 与共享 JSON 库。Execution 协调跨组件事务。插件或适配器显式提供来源日历及编译政策。六个生效日期分别控制记账、可交易、可提取和法律交收，按有版本的交易日历逐个交易日推算，不能超出日历覆盖和搜索范围。指令身份绑定归属、经济输入、政策、日历和 Position／Allocation 生命周期。快照和摘要用于核对完整性，不授予生产或执行权限。

### 通用结算与整笔成交契约

通用 [`Authority::new(config, capacity)`](../crates/settlement/src/authority.rs) 接受 1 至 512 个指令位置。`admit_order` 按订单数量与标的最小数量单位，预留最坏情况下全部未来成交所需的位置。一次有效正数成交后，既有指令数与剩余需求之和不能增加。有限回测还可用 `admit_fill_quantum_order` 绑定明确的成交单位，订单总量和每笔成交量须为该单位的整数倍。通用路径中，已登记指令仍占用位置。拒绝新增风险不应丢弃已接纳范围内的事实或阻碍到期处理。

通用实例和下述专用实例均可在 `BACKTEST` 中调用 `admit_whole_fill_order`。完整模型声明固定 `GUARANTEED_WHOLE_FILL`、运行类型、最多一次成交、执行配置指纹和模型政策指纹。准入契约再绑定整份声明的指纹和该订单实际费用估计的假设指纹。Execution 核对配置、规范 `MARKET` 请求、政策和费用依据。复演须从原程序、检查点和 `ADMIT` 输入还原声明。单独提供摘要不足以证明模型成立，模型声明也不能代替 Runtime 或 Prepared 准入。

整笔模型在成交前预留一份未来需求。首笔成交须等于订单全量，部分成交或第二笔不同成交会使候选变更失败，完全相同的指令重复提交仍幂等。数量与价格精度约束保持不变。SIM、LIVE 继续保守预留，按原规则接收外部有效部分成交。

### 有限现金回测的未履约责任

Execution 配置 5 为单簇、单标的、下一开盘整笔成交模型选择 `Authority::new_finite_cash(config)`。该实例仅接受整笔成交契约。[512 个位置](../crates/settlement/src/finite.rs) 只计算尚未成交的未来需求与已成交但未全部生效的指令。准入时还为每份未履约责任预留最坏情况下的检查点字节和节点。立即生效的成交直接完成，延迟交割的指令在六项全部生效后释放位置。历史仍保留原序号及完整指令。技术预算不足时停止计算，禁止将其作为经济拒单继续计算收益。

`pending_whole_fill` 仅在仍有未来成交责任时返回原订单契约。`finite_trade` 按成交身份查回原结算输入。无成交订单只可凭同一候选中的 Order 原快照调用 `release_unfilled`。快照须与原准入一致，累计成交为零，状态为 `CANCELLED`、`REJECTED`、`EXPIRED` 或 `FAILED` 且具备对应终态时间。撤单请求或未找到成交都不能提前释放。重复提交同一终态幂等，冲突则报错。

### 检查点与到期处理

含 `fill_contract` 的检查点使用版本 2，保守准入的订单仍保留原六个字段。纯保守历史及空历史使用版本 1。通用实例的正文上限为 32 MiB、2,000,000 个节点，每个对象最多 4,096 项。整笔回测按实际原件计量订单和指令索引，累计字节、节点和历史总笔数不限制后续准入。仅这两个索引按历史增长，仍校验每条记录的大小、深度、成员数及累计计量溢出。按原准入序号恢复，每次后续准入前装入先前订单的原指令历史，复核模型、数量、成交次数、到期状态和容量。专用实例用 `restore_with_orders` 同时核对独立配置、预期摘要和全量原订单快照。单独 `restore` 无法证明无成交终态，仍为没有指令的订单保留位置。

Execution 元数据 schema 5 在原六组事务中冻结结算状态。`SETTLEMENT_MATURITY` 原子更新 Position／Allocation 的对应数量、Account 应收款与 Ledger 的 Allocation 版本及证据，核对原版本和变更前证明。Ledger 刷新不得改变数量、身份、周期、成本或盈亏。结算库可以表达延迟记账，现金执行要求即时记账和现金立即可交易，允许显式 T+N 的资产可用、现金提取和法律交收，其他形态明确拒绝。持久化、部署和正式发布由宿主负责。

## 线性永续的即时结算

Settlement 指令输入 schema 2 表达多空开仓，策略标识为 `IMMEDIATE_LINEAR_PERPETUAL`。schema 4 表达平仓，策略标识为 `IMMEDIATE_LINEAR_PERPETUAL_CLOSE`。两者绑定 BACKTEST 和原冻结策略版本，日历为 null，六个生效日期均取原交易日。原成交、数量、名义、Position 与 Allocation 生命周期、费用及来源证据随指令封存。开仓现金腿为返佣减收费，平仓再计入仓位成交所证实的已实现盈亏。注册与恢复使用同一编译入口，拒绝交易身份或来源复用、前置订单缺失和策略版本冲突。
