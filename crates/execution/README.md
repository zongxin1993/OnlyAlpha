# onlyalpha-execution：交易执行协调

## 目的与职责

组合各交易组件，生成确定性的执行计划，通过存储端口有序提交并从已提交记录恢复精确投影。

本库是 `crates/` 下的 Rust 库，供其他库、后端或插件通过 Rust 公开接口复用。
职责依据[仓库架构](../../docs/repository-product-architecture.md)和各语义所属契约；此说明不新增 Authority，也不替代正式契约。

## 边界与依赖

不实现具体存储驱动或券商规则，不授予正式 Runtime 激活；每类资金、仓位、风险等事实仍由其所属组件管理。

直接依赖的仓内库包括提供规范事实、原 Broker 观察及成交前缀证明的 [onlyalpha-broker](../broker/README.md)、[`onlyalpha-margin`](../margin/README.md)、[`onlyalpha-settlement`](../settlement/README.md)、[`onlyalpha-fee`](../fee/README.md)、[`onlyalpha-domain`](../domain/README.md)、[`onlyalpha-order`](../order/README.md)、[`onlyalpha-position`](../position/README.md)、[`onlyalpha-account`](../account/README.md)、[`onlyalpha-strategy-ledger`](../strategy-ledger/README.md)、[`onlyalpha-risk`](../risk/README.md)、[`onlyalpha-json`](../json/README.md)。
完整依赖、特性及编译配置见 [Cargo.toml](Cargo.toml)。调用方只能通过公开接口集成，不直接访问私有模块或修改所属状态。

## 公开接口

带 `minute_input_pin` 的冻结永续回测在配置的 `perpetual.source_rows` 中接收 [EconomicPages](../domain/src/execution_history/pages.rs) 原页。[来源校验](src/perpetual.rs)按报告窗口核对每分钟的普通 MARK 和 INDEX、原文摘要与显式资金费原对。`Components::configuration_fingerprint` 按展开的原始配置计算身份。[经济结果](src/backtest_result.rs)的 `scope.perpetual.source_rows` 仅留页目录。[有限结果复核](src/finite_result.rs)从调用方冻结配置重算目录，逐项核对普通事实的身份、原文、角色、可见时点和不同身份总数，按原资金费对复演账户和准入。目录和旧的展开数组均不能代替分钟配置原页。其他永续配置保留原有来源数组和修订链。

[分钟永续工作态](src/working.rs) 用位图记录已交付的 MARK，资金费和券商回报通过校验后才安装候选状态。`WorkingState::state` 从冻结原页按实际交付记录还原历史。`finish_with_input_pages` 接收完整有序的输入页并核对原交易身份，缺页、错序或绑定冲突均拒绝。`CompletedWorkingState::state` 首次查询时从完成事实页还原历史并缓存。`CompletedWorkingState::funding` 直接借用资金费明细，其他模型返回 null。冷读按账户命令关联的全局行号回查原页，独立复演核对全部估值和保证金义务。

[冻结现货分钟回测](src/working.rs) 的估值输入绑定原始行情的页号、全局行号和单行摘要。完成时用执行输入页核对每笔成交，用账户重放结果核对权益页与业绩引用。任一引用与原件不符即拒绝。其他现货会话继续核验原账户检查点。

[工作态](src/working.rs) 的 `WorkingStep::into_input` 消费已成功应用的步骤并取回原始输入。`CompletedWorkingState::into_result_parts` 仅消费已复核的完成态，依次交出完整经济结果、账户检查点和权益点。两者优先移交所有权，共享原件仍有人持有时才复制。它们不提供未发布候选的持久化或恢复入口。

[有限执行收尾](src/working.rs) 按组件原顺序核对六份证据。订单、策略账本和风险可借用完整日志计算检查点摘要，归因保留账本原件。比较独立复演结果时分别核对两处权益时间线，省去临时状态树和重复的时间线副本。

配置 schema 4 接收显式现金现货初始资产和标的基础币映射。准入冻结本金、费用及市场证据，订单经济输入通过 `WorkingState::check_spot_observation` 绑定原 Broker 观察。持仓、订单、风险、费用、结算和逐币账户变化经同一个候选前缀成功后才一起安装。未知费用、冲突或没有闭合成交前缀的终态进入对账，保留冻结及原观察。完成时对照逐币资金指令、余额和策略账本。

`WorkingState::check_spot_valuation` 对照 Runtime 已核验的原闭合行情和估值时点，把同标的基础币价格交给 Account。有限结果按资金指令和 Account 的正式估值点生成权益曲线，缺少必要价格时返回 `SPOT_PORTFOLIO_VALUATION_UNAVAILABLE`。 [执行会话与有限结果](src/working.rs)

schema 4 的恢复通过 [Runtime 有限 Session 原证重放](../runtime/src/trading/spot_replay.rs) 核对实际 Broker 前缀。`Components::checkpoint` 只提供本地快照供观察。该配置下，通用 Store、`Components::restore` 与仅凭检查点复算准入会返回 `EXECUTION_SPOT_ORIGINAL_REPLAY_REQUIRED`。

[`WorkingState::for_next_open`](src/working.rs) 为配置 5 打开下一开盘整笔成交的有限现金回测。它接收配置、原 Run 绑定、冻结执行记录、输入指纹和经济政策。[组件装配](src/components.rs) 核对 RunBinding 2、ExecutionBinding 1、策略设置 2、`NEXT_OPEN_LONG_ONLY_V1` 与撮合买卖乘数，再按同一模型构造 Order、Position、Account、Strategy Ledger、Risk、Fee 和 Settlement。仅限 `BACKTEST`、单簇、单现金标的、单位乘数，策略本金须等于账户初始现金。`Components::new`、`WorkingState::for_run` 和通用 Store 不能仅凭配置号或摘要进入此路径。

配置 5 固定 Account 检查点 6 和 `NO_CUMULATIVE_LIMIT`。累计订单、成交和已结束持仓周期不参与经济准入。现有资金、预留、可卖量、费用、市场政策和明确配置的风控限制仍逐笔生效。[准入处理](src/planning.rs) 仅在通用现金路径将 `ACCOUNT_JOURNAL_BOUND` 转为 `EXECUTION_ACCOUNT_CAPACITY_DENIED`。配置 5 的技术预算耗尽或原件核验失败会终止本次计算，不能作为普通拒单继续生成收益。

装配时逐项校验原始字段，包括面板指纹、预热行数、日历、回放时段、策略定义、数量与精度。场所和策略同时缺少一个乘数时仍拒绝，即使调用者已重算执行指纹。Runtime 还要核对实际面板、逐根输入和场所来源。配置 5 请求归因或仓位周期扩展时，收尾入口在调用基准报价前返回错误。

[`WorkingState::MAX_ORDER_COMMAND_BYTES`](src/working.rs) 取自 Order 的单条紧凑命令预算。`ORDER_COMMAND_BOUND` 表示该条命令超过预算，与活动委托数、累计历史和账户可用资金分别计量。

[`WorkingState::recorded_order_commands`](src/working.rs) 借用当前已提交前缀的 Order 命令，按日志原序迭代。未安装的候选不进入序列，工作状态失效后拒绝读取。

[`WorkingState`、`WorkingStep`、`CompletedWorkingState`](src/working.rs) 提供尚未发布的内存工作状态。准入风险拒绝和新开仓所需保证金数据缺证保留当前经济前缀。schema 3 的 MARK、INDEX、FUNDING、成交和终态使用原凭据。schema 4 的多币种事务在候选前缀成功后才安装。Prepared、Store Ready 和外部派发权限仍由对应宿主管理。

[`Components::new`](src/components.rs) 和 [`WorkingState::for_run`](src/working.rs) 接受配置正文 `Value` 或只读的 `Arc<Value>`。每次装配独立校验原件。`WorkingState::perpetual_source_cut` 返回当前工作态已核验的永续行情切片，非永续配置或失效工作态返回错误。共享切片不授予逐笔应用权限。

[`Error::is_admission_rejection`](src/model.rs) 识别准入写入前的拒单。超过冻结保证金档位或已有委托的预留无法覆盖最坏成交顺序时，保留原拒单原因和经济前缀，继续处理后续可证成交与撤单。

现金回测的 `WorkingState::check_cash_observation` 将 Broker 已观察的原回报及其派发命令与本次运行的准入请求、事务和正文摘要逐项核对。`apply_verified` 在同一经济前缀应用该回报，订单和有限结果重建使用场所原始成交编号、时间和参考价。

[`WorkingStep::input_fingerprint`](src/working.rs) 返回这次成功应用的不可变输入的规范摘要，供同一事件的事务标识和回报引用使用。收尾和独立复演仍按原始输入重新计算。普通内存回放在完成组件核验后释放不再需要的检查点和缓存，再独立重放账户并组装事实与成交明细。归因和仓位周期核对保留所需原件。

[`WorkingState::matches_replay`](src/working.rs) 消费独立复演的工作状态，执行相同的输入、费用、结算、组件和账户收尾检查。`ReplayCheck` 借用待核验的经济结果、权益序列和可选的账户检查点。存在原始券商来源时，调用方传入独立核验过的来源头，未绑定场所的复演传入 `None`。普通现金复演逐行核对事实和成交，并比对这些原件。结果不一致返回 `false`，复演失败返回原错误。此方法只供比较，不返回可发布的完成对象。Runtime 负责重建策略和模拟场所，跨进程核验必须传入原账户检查点。

`finish` 核对实际输入前缀、费用重放及 Account／Ledger 对账。[`finish_with_input_refs`](src/working.rs) 借用会话保留的原始输入，可同时提交券商来源末端摘要。它执行相同的顺序、事务、来源与经济核对，拒绝缺失、重排或替换的输入。配置 5 在收尾时汇集本会话的费用和结算记录，核对全量订单，用 [`Authority::restore_with_orders`](../settlement/src/authority.rs) 对照原订单重建待履约责任，并通过 [`Manager::checkpoint_fee_commands`](../account/README.md) 核对费用流水。完成对象不证明市场输入耗尽、子进程回收或正式结果已发布。

[`ProjectionData::evaluate_funding`](src/projection_data.rs) 按输入的市场切片、来源步和逐笔应用原文计算 FundingDraft，保留首次闭合的原步。草稿仅公开规范数据。通用 Store 的新提交、已有行恢复、投影安装和 Ready 查询在遇到该操作时要求原 Run 的具体写者。新 ADMIT 要晚于本 Run 已结算的经济边界。`FILL` 将完整 Broker 原文摘要、经济时间和金额决定字段交给 Position，两个经济投影核对同一笔已应用成交。

配置 3 还核对原编译正文的完整通用经济投影：产品/标的、LINEAR、账户模式、结算币、乘数、保证金曲线和完整 Funding schedule，不能保留原策略身份却替换经济参数。Funding 的当前成交 lineage 与经济边界数量分开证明；恢复在旧输入对应的真实连续交易前缀重新签发，不使用最终仓位替代旧前缀。

对受控毫秒绑定，Execution 按名义槽确认唯一入账，按原始纳秒观察时刻校验可见性，要求现结 MARK 与费率为同一原行，并按毫秒仓位截点核对经济前缀。[有限结果冷读](src/finite_result.rs)接收独立固定的原 Broker 轨迹摘要、轨迹字节和冻结 Bar，复核同毫秒全部成员、首次发布、截至入账时已应用的成交和原入账前缀。显式毫秒 Run 的结果还绑定由已完成场所提供的整段轨迹终点摘要。每条已应用的受理、成交和终态必须按身份和完整正文对应原 Broker 事实，首次应用必须在原发布时点或之后，且完成结果须覆盖所有原事实。随后由 Position 和 Account 复算资金费及权益。缺原件、轨迹错配或使用旧的纯结果读入口均拒绝显式毫秒结算。

显式毫秒 Run 从配置的 `funding_replay` 枚举样本应结算槽。样本起点必须是原 Broker 轨迹中的一根柱的开盘时点，终点必须等于轨迹中最后一根柱的闭合时点。允许轨迹在样本起点前包含预热柱。原 `DRAIN` 另与调用方冻结的 Run 终点核对。入账和恢复核对首个等价原对。整段冷读还拒绝后续观察到的经济冲突。原经济时钟须严格越过仓位截点，完整成交前缀仍单独验证。场所保留执行输入的原身份、正文摘要及当时的 Broker 步，冷读用这些原顺序锚验证同刻 MARK、FUNDING、委托及回报的实际应用关系。

资金费应用锚须到达原 Broker 首次跨过经济截点的步骤和所有该截点纳入成交的首次发布步骤。冷读同时校验各步骤的实际可见时点，并核对进入仓位计算的成交已在该笔资金费前应用。

[组件装配](src/components.rs)只在 BACKTEST 配置 4 的现货或配置 3 带资金费回放的永续模型中接受 `minute_input_pin`。该字段绑定冻结输入，选择 Account、Position、Order、Risk 和 Strategy Ledger 的分段历史。普通配置沿用原检查点和资源规则。

配置 3 的 BACKTEST 在冻结资金费回放时通过[来源切片读者](../domain/src/market_source.rs)逐页核验参考行情，复用原有全量摘要、资金费时序及同源配对校验。

配置 3 绑定 compiled_policy_json、原 policy_fingerprint、完整 limit_rules 及 limit_rules_fingerprint。构造和每次 ADMIT 从原编译正文重推规则，验证实际请求与经济时点。prepare_perpetual 对普通永续输入读取冻结 MarketSourceCut 与原 Journal 恢复的 Broker。Funding 草稿另需全局闭合与全部边界前原成交的应用证据。

[`OnlyMarketSourceCut::reference_observations`](../domain/src/market_source.rs) 校验普通 MARK 和 INDEX 的修订链，绑定标的、角色、来源、数据版本、原行摘要、经济槽和严格递增的可见时点。Execution 和 Runtime 读取同一已校验切片契约。INDEX 及其修订进入回放事实，账户估值和维持保证金使用 MARK。旧经济槽的 MARK 只保留观察。当前槽的 MARK 修订在可见时更新已观察价格，经济时点覆盖当前仓位更新时才形成新估值和保证金投影。[有限结果冷读](src/finite_result.rs)复核回放窗口内全部应交付的 INDEX 及 MARK 版本链，拒绝缺失或者可见时点错配的记录。

该配置只支持原编译正文声明的 UTC/24×7；compile.as_of 日期为 day_index=1，之后按 UTC 自然日递增。输入日期和序号须对应实际处理时刻，ADMIT 不早于编译时点，实际费用按原成交经济日选档。

入场保证金的累计名义读取 Position 的精确成本乘合约乘数，只有确切无仓位可取零，其他读取错误传播。冻结曲线首档在精确原点的初始及维护要求均须为零。配置 3 选择 Margin 的 `LINEAR_NETTING_CROSS` profile，用累计入场要求证明分笔履约，并按实际平仓成交释放原占用。

BACKTEST 配置 schema 3 支持单标的线性净仓限价多空开平。ADMIT 绑定原请求及策略，平仓通过可减数量预留。ACCEPT/FILL/TERMINAL 接收 Broker 原事实，取消或过期要求成交前缀闭合后才释放未用预留。MARK 和 FUNDING 接收 Domain 原始事实。执行、有限结果验证和恢复均核对该笔 FUNDING 的费率与结算 MARK 来自冻结切片中的同一原行。FUNDING 可引用已可见的迟到边界价，当前估值和维持保证金继续使用已应用的较新 MARK。 [执行契约](../../docs/execution.md#backtest-线性永续净仓)

有限永续会话通过 `WorkingState::check_original_input` 核对 Broker 原件。`apply_verified` 仅在各经济组件应用成功后安装候选状态。场所关联、成交量或经济证明冲突时返回 `EXECUTION_PERPETUAL_RECONCILING`，保留原观察、已有经济状态及预留，仍可提交撤单请求和处理后续已证实事实。

[`WorkingState::check_shared_original_input` 与 `apply_verified_shared`](src/working.rs) 接收 `&Arc<Value>`。凭据持有核验过的只读原件，应用时仍核对工作态和已提交序号。仅同一份原件复用输入摘要，其他实例重新核对摘要，不符则拒绝。成功步骤共享实际交付的原文。MARK 和 INDEX 的校验结论仅在本次应用有效。新会话和独立复演重新核验原件。

[`input_id`](src/model.rs) 从交易输入中读取规范身份字符串，缺失、类型错误、超长或非规范身份按内核标识规则返回错误。Components 接收配置和交易输入，Prepared 表示准备结果；Store、CommitIntent、Record 定义提交边界，coordinate / recover 协调提交与恢复，pending_events 提取待交付事件。LedgerReconciliation、RuntimePerformance、BacktestResult 提供所属组合查询结果。

[`Components::cash_flow_performance(store)`](src/performance.rs) 查询现货 CASH 账户的现金流调整收益。它核对同一完整 Ready 前缀，使用首条事务及其原始时间作为 Account genesis 观测，分别公开 Account 期末和 Ready 头。空前缀返回 `EmptyReadyPrefix`。缺少、中断、不可读或错归属的来源返回现有验证错误，永续账户和无正式入账链路的外部现金流返回错误。

在被动行上调用 `ProjectionData::transcript` 得到 [TranscriptDraft](src/backtest_result.rs)。它提供来源、统计、明细和诊断，可用 `record()` 取得副本或用 `into_record()` 取走数据。封存、结果指纹和最终身份由持有实际 Ready 来源的结果入口生成。

[`verify_finite_backtest_result`](src/finite_result.rs) 接收 `WorkingState::finish` 留存的经济正文与 Account checkpoint，以及受信的冻结配置、Kernel 工件指纹、输入指纹和起止纳秒。它校验有序执行输入和原事实关联，核对永续 Broker、MARK、FUNDING 正文与冻结来源绑定。永续订单核对准入时可见的 MARK 和 Margin 前缀，再用生产 Order 命令重建各输入前缀并比对完整终态快照。永续或配置风控规则的作业复用生产操作处理程序检查截至最后一次准入的执行前缀，核对当时的维护状态、资金与风控限制。实际原件凭据在 `WorkingState::check_original_input` 中校验。校验复用 Position、Margin、Settlement 和 StrategyLedger 的所属计算，核对 Account 命令、逐点权益、各 cluster 时间线和对账。`VerifiedFiniteBacktestResult` 通过 `equity_points()` 提供逐 Account 点的执行前缀、账户序号、NAV、高水位和回撤，通过 `closed_cycles()` 提供各 cluster 的平仓周期数。缺失字段、非规范金额或关联不符时返回 `Error`。调用方负责验证行情耗尽、Runtime 和 Strategy 的完成证据与正式发布。

[`VerifiedFiniteBacktestResult::into_equity_points`](src/finite_result.rs) 消费核验结果并移交完整权益序列。若还需要平仓周期数，须在移交前读取。

配置 5 通过 [`Components::verify_next_open_result`](src/finite_result.rs) 复核留存的经济正文和检查点。调用方须提供 Run、冻结执行绑定、经济政策、时间窗口和 Broker 已核对的协议日志。准入和应用回执必须与有序执行输入、原事务及 Run 下的载荷摘要相符。完整验证由 [Runtime 回调复演](../runtime/src/trading/backtest/completion.rs) 按冻结请求和原政策执行。配置 5 不支持下述归因和逐笔仓位周期扩展。

公开入口以 [`src/lib.rs`](src/lib.rs) 为准；以下为当前公开模块和重导出，详细签名、方法和前置条件以源码及 `cargo doc` 为准。Rust 库接口不等同于面向 Web / Agent 的版本化控制 API。

[`WorkingState::attribution_cut`](src/attribution.rs) 在单簇、单标的现金回测工作前缀读取 Position 标记市值、Account 账面现金与权益、Ledger 权益和各自检查点。有持仓时必须给出该前缀实际应用的完整估值。[`finish_with_attribution`](src/working.rs) 随同一工作回放完成校验，返回所选前缀区间的 owner 投影、已应用逐笔费用及两类无流证据。错误的工作状态、估值或日志关联拒绝读取。行情时钟、收盘相位、完整回测和发布均由相应所属流程核验。

[`WorkingState::cash_fill_before`、`cash_fill_after` 和 `cash_allocation_snapshot`](src/cash_position_fills.rs) 读取单簇、单标的、单位乘数、只做多现金回测的 Position 分配账本。首次开仓前没有 Book，归零后保留原 Book ID、精确毛已实现盈亏和零数量，之后重开由 Position 分配新 ID。成交前后的回执与同一个工作状态、原输入及连续应用前缀绑定。

[`finish_with_cash_position_fills`](src/working.rs) 在现有前缀、Fee Application、Account 和 Ledger 完成校验后返回逐笔投影。每笔保留执行前缀、成交时间、订单及成交关联、前后账本、费用指令和实际应用的收费与回扣。委托累计费目标保持其原义，同一目标下后续成交的增量可为零。遗漏、重复、来自另一工作状态或与冻结运行错配的回执会被拒绝。Runtime 负责核对原始回放、统一事件顺序和正式完成结果。受控单测覆盖同纳秒归零及重开、部分减仓的精确毛盈亏和显式零费项。

```rust
pub use components::Components;
pub use planning::AdmissionPreview;
pub use model::{Error, Prepared, digest};
pub use coordinator::{CommitIntent, Record, Store, coordinate, pending_events, recover};
pub use reconciliation::LedgerReconciliation;
pub use performance::{RuntimeCashFlowPerformance, RuntimeCashFlowWindow, RuntimePerformance};
pub use backtest_result::{BacktestResult, TranscriptDraft};
```

`AdmissionPreview::default()` 创建单次只读验证专用的空复算上下文；`check(configuration, checkpoint, input)`
对完整 checkpoint 冷恢复一次，内容完全相同时复用该组件数据。每个输入从独立候选重新检查 scope、
序号、别名、风险和账户容量，`Some(Error)` 仅表示重新推导的业务拒绝，`None` 不证明原始 ADMIT 事实存在。
完整 checkpoint 改变时先丢弃旧基线，恢复错误不回退。该上下文不提供可变组件、Store、Ready、派发或提交权限，
也不验证调用方的 Run/原始来源归属；调用方须逐次证明实际来源，并把上下文限制在同一次来源验证内。
原 `Components::admission_rejection` 每次仍新建上下文并完整冷恢复，任意 checkpoint 的恢复契约不变。

[Prepared 和 Record 读取](src/coordinator.rs) 绑定同一规范记录及摘要。嵌入记录直接检查字段类型，Prepared 的字节解码走公共严格读取。紧凑观察数据保留原字节和延迟展开能力。组件恢复由各自的 Manager 校验，记录读取不授予派发权限。

## 状态与生命周期

永续配置 3 在校验配置时核实完整行情切片，同一执行前缀的候选可以共享这份只读原件。逐次估值仅在保证金配置和检查点正文都完全相同时复用本工作态的保证金管理器。候选不继承可变实例，恢复及独立复演重新核实原件并建立状态。复用信息不写入检查点。

通用现金配置 2 在配置和结算检查点正文完全相同时复用本会话的结算状态。配置 5 在会话内保留 Fee 与 Settlement 实例，只有候选变更全部通过才与其余组件一起安装。独立复演和冷恢复各自建立状态。[`WorkingState::position_order_book`](src/working.rs) 借用当前已核验的持仓和订单视图，`position_order_view` 返回独立副本。经济状态推进后重新构建视图，普通拒单保留原视图，会话失效后拒绝读取。

准备与提交按显式顺序处理；恢复以已提交记录为依据，不能猜测未知操作。Store 由外部实现，数据库事务和真实外部副作用不隐藏在纯计划内。

## 使用与验证

在调用方 `Cargo.toml` 声明本库路径依赖，从上述入口选择类型或端口；配置、输入记录与身份必须按对应正式契约构建。

当前没有独立 Cargo 示例目标；可从公开入口和所属测试查看调用方式。

在仓库根目录执行：

```sh
python3 scripts/unit_tests.py --package onlyalpha-execution
python3 scripts/func_tests.py --package onlyalpha-execution
python3 scripts/unit_tests.py --trading-golden execution
cargo doc -p onlyalpha-execution --no-deps
```

集成测试位于 [`tests/`](tests/)，独立单元测试统一集中在 `src/tests/`，仍由原业务模块挂载并保留私有访问；内联测试可保留。 无外部服务依赖的库验证可在宿主机运行并记录平台；数据库或运行中应用验证使用固定 `onlyalpha-dev` 环境。

一级目录仅允许 `src/`、`tests/`、`examples/`、`benches/`，按需创建。编译资源归入 `src/`，专用测试数据随测试组织，共享参考数据使用根目录 `test-data/`。

BACKTEST 配置 3 的 `margin_observation_capacity` 可显式冻结为 1 至 512 的总额度，普通配置缺省 512。仅[未指定总额度的冻结分钟永续回测](../../docs/execution.md#backtest-线性永续净仓)按页延续维护记录，每页最多 512 条。工作态保留可独立复核的原件，读取和完成时还原完整保证金检查点，仍受 32 MiB 总上限约束。

使用总额度时，达到上界后拒绝新风险；已接纳委托的成交、终态及随后仍发生的标记价、资金费继续由各自所有者记账。账户维护额缺证可从 maintenance_status 以及 last_confirmed_maintenance 查询。

性能基准入口与口径见 [BENCHMARK.md](BENCHMARK.md)。
