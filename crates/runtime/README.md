# onlyalpha-runtime：统一量化 Runtime、纯因子研究与共享事件主循环

## 目的与职责

[`OnlyAlphaRuntime`](src/lib.rs) 是 [ADR 0152](../../docs/adr/0152-unified-runtime-dual-kernel-operators-qlib-dag-and-wasm-plugins.md) §2.1 定义的量化计算与交易语义唯一门面。它从同一份已编译的因子表达式、同一数值政策（`DECIMAL28_HALF_EVEN_Q12_V1`）出发，提供两条共用底座的能力：

- **Research（`research`）**：在冻结对齐面板上批量求值因子与标签 DAG，将同轴矩阵交给研究统计库，返回预测效果、观测覆盖、分期稳定性和指定因子对的内存报告。只读，不产出任何可发布事实。
- **Trading（`trading`）**：Backtest／SIM／LIVE 共用的统一事件主循环。逐事件求值因子、读取只读账户、调用策略、提交规范化 `OrderIntent`。引擎不含模式字段，模式差异全部落在调用方注入的端口实现上。
- **调池（[universe](src/universe.rs)）**：使用冻结调池计划和有序市场收盘事件装配规则评估，返回待发布批次。调用方提供符合可知截止的指标事实并负责发布。

同一因子经向量内核与事件内核求值时逐点一致，不靠容差掩盖差异；这是 ADR 0152 双内核要求在本库的直接体现。

本库同时保留两个既有职责：

- 有限作业的内存 Execution 会话（`Session`）。业务不使用 SQLite 或文件型 Source；有限作业过程状态常驻内存、终态由后端 PostgreSQL 原子发布。
- 持续交易持久事实／恢复端口（`durability`）。由后端 PostgreSQL 适配 `DurableFactPort`。

本库是 `crates/` 下的 Rust 库，供其他库、后端或插件通过 Rust 公开接口复用。职责依据[仓库架构](../../docs/repository-product-architecture.md)和各语义所属契约；此说明不新增 Authority，也不替代正式契约。

## 边界与依赖

不拥有行情采集与使用授权、券商协议与外部派单、风控与准入的具体实现、持久化驱动、任务准入、Runtime Generation 选择或 LIVE 权限；不是独立产品运行入口，也不提供 Web／Agent 控制 API。

**派单权限属于执行端口。** 主循环只产出规范化意图并交给调用方注入的 `ExecutionPort`；本库不产出任何外部发单能力，也不绕过风控、准入与持久化。

直接依赖的仓内库：[`onlyalpha-domain`](../domain/README.md)（标的、时间、数值与 `OrderIntent`／只读账户等交易值对象）、[`onlyalpha-operators`](../operators/README.md)（已认证算子与精确十进制）、[`onlyalpha-calculation`](../calculation/README.md)（声明式因子表达式编译、向量与事件内核、快照）、[`onlyalpha-research-statistics`](../research-statistics/README.md)（已求值矩阵的截面统计与报告）、[`onlyalpha-market-data`](../market-data/README.md)（冻结闭合行情与可见前缀）、[`onlyalpha-execution`](../execution/README.md)、[`onlyalpha-broker`](../broker/README.md)、[`onlyalpha-broker-virtual`](../broker-virtual/README.md)（有限回测虚拟场所与原始回报）、[`onlyalpha-clock`](../clock/README.md)（冻结事件时间）、[`onlyalpha-strategy`](../strategy/README.md)（冻结策略执行与回执核验）、[`onlyalpha-observability`](../observability/README.md)、[`onlyalpha-json`](../json/README.md)、[`onlyalpha-universe`](../universe/README.md)（标的池历史和规则评估）。

观测仅接入内存会话及诊断边界（`memory.admission`、`memory.apply`），记录原操作耗时与已有输入计数；不改变事实、恢复结果或状态摘要。公开调用方自行管理诊断 Session，库不读取环境或安装全局订阅器。

完整依赖、特性及编译配置见 [Cargo.toml](Cargo.toml)。调用方只能通过公开接口集成，不直接访问私有模块或修改所属状态。

## 公开接口

[`Session::portfolio_book`](src/session.rs) 从已核验订单快照的规范执行意图取得在途单的 `reduces_exposure`。原生策略的开仓限制据此保留减仓委托，缺失意图时返回错误。

[单标的策略端口](src/trading.rs)可提出 `InstrumentProposal::Cancel`。主循环核对唯一已确认挂单后，从 `ExecutionPort::cancel_open` 交给经济状态持有方生成原撤单命令。[有限执行端口](src/trading/execution.rs)核验作用域并派发，等待规范回报。未提供撤销能力的端口明确拒绝。

[单标的回调](src/trading/callback.rs)为分钟条件策略保留上一根成功处理的已闭合因子。仅当标的相同且时间恰好相隔一分钟时提供 `previous_factors`。宿主以独立的条件时钟推进连续确认、变化触发和归零状态，向原生分钟策略提供判定及冻结的数量规则。冷却与移动止损在同一回调的订单管理阶段按实际仓位推进。

`StrategyPort::instrument_callback` 可返回受托管的单标的回调。两种整单分钟模型逐笔记录减仓原因和委托数量，执行端成功入账后按受理订单号关联成交。回调首次观察到空仓时，使用当轮最后一笔减仓成交的价格和原因推进[再入场规则](../strategy/src/reentry.rs)。缺少配对的清仓成交、数量不符或观察不连续导致无法核实归零时停止执行。策略作者不取得原始券商报文。

单标的回调的 `on_bar_with_limits` 可将已闭合成交柱的收盘价和价格步长交给原生合约策略。现货由[限价政策](src/trading/backtest/spot.rs)在目标转委托时按相同基点规则定价。相对限价缺少当前收盘数据或违反价格规则时不能发单。

[`Session::restore_minute_spot_prefix`](src/trading/spot_replay.rs) 通过 `SpotRecovery` 接收原券商绑定及其摘要、容量、V2 现货检查点及其摘要，另接收已冻结的分钟行情、终点和执行输入页。连续估值只在券商日志位置不变时共用步骤描述，恢复时按全局行号逐条消费，核对原始行情、执行顺序和最终状态。丢行、换序或摘要不符时拒绝恢复。

[`SingleInstrumentReplay::try_for_window`](src/trading/backtest/inputs.rs) 接受按原顺序逐根解码的冻结柱。读取错误、缺口、数量不符、时序或窗口不符都会拒绝整个输入。回放保留一份类型化行情和因子面板，来源与版本在同一窗口内共享。

[`MinuteReplay`](src/trading/backtest/minute_replay.rs) 统一提供单标的回放的行数、标的、可见时间定位、策略绑定及独立游标。现有 `SingleInstrumentReplay` 可用 `flat` 读取整窗面板。永续可用 `PagedMinuteReplay::try_for_window` 传入冻结来源、按零基页号重开的原柱读取器及样本起止时间。首轮逐页核对每分钟一根、无预热、按时可见的原始闭合柱及全局序号。每页 1,440 根，末页按剩余行数读取。小窗沿用平面输入和面板摘要，超过 65,536 根沿用原页序摘要。分页输入不提供整窗面板。

分页读取器可在回放存续期间借用不可变的压缩原件。小窗按原紧凑字段顺序逐页计算输入摘要。`MinuteReplay::panel_content_digest` 返回首轮核验的面板摘要，`verification_replay` 为因子和回调核验提供独立的只读行情流。该入口不提供永续交易所需的策略装配证明。

`MinuteReplay::matches_minute_grid` 核对标的、起止纳秒和逐分钟可见时钟。分页输入在冻结时已逐根核对时间、标的和顺序，装配时可复用该校验结果。平面输入可能包含延迟行情，仍逐根检查。

`MinuteReplayCursor::get` 按零基全局行号读取原件，切页先释放旧页。`get_with_identity` 同时返回该行的 `MarketInput` 摘要。每次重开都要复核整页原件，读取失败、页长变化或内容不一致立即返回错误。交易事件、内存模拟券商与回调观察者共享当前页，策略只看到已交付的截面。独立复核另开游标，重新核对原件并计算摘要。页界不触发收盘、资金费结算或任务结束。

分钟回测可在每次 `run_segment` 成功后调用 [`SpotLimitBacktestTask::take_decisions`](src/trading/backtest/spot.rs)，按序取走尚未提取的实际回调。它只清空观察记录，继续沿用原有事件游标、因子、策略、资金和持仓。`finish` 成功后，[`CompletedSession::into_result_parts`](src/session.rs) 消费完成会话，依次移交经济结果、账户检查点、权益序列和全部原始执行输入。提取不会跳过完成复核，也不会创建新的可恢复会话。

带 `minute_input_pin` 的配置 3 永续会话按实际应用顺序把执行输入写入领域 `EconomicPages`。已封存的 MARK 和 INDEX 可通过 [`AppliedEvent::input`](src/session.rs) 按需读取原件。调用方保留的事件引用继续有效，全部展开会增加内存占用。[`CompletedSession::funding`](src/session.rs) 直接读取已结算资金费，`into_minute_parts` 依次移交经济结果、账户检查点和权益序列，完整事件位于结果的事实页中。需要完整输入向量时，`into_result_parts` 仍按全局顺序逐页展开。

[`Session::verify_spot_replay`](src/trading/spot_replay.rs) 消费从原检查点恢复的会话及券商，以原场所轨迹、可信摘要、经济结果、权益点和账户检查点逐项比对。沿用 `finish_spot_replay` 的场所顺序与排空检查，任一缺失或不一致都会返回错误。成功仅证明本次复核通过，不生成另一份经济明细。

公开入口以 [`src/lib.rs`](src/lib.rs) 为准；详细签名、方法和前置条件以源码及 `cargo doc` 为准。Rust 库接口不等同于面向 Web / Agent 的版本化控制 API。

```rust
pub mod durability;
pub mod research;
mod session;
pub mod trading;

pub use research::{
    Cohort, ComparisonRef, FactorReport, ResearchComparison, ResearchEngine, ResearchPanel, ResearchPlan,
    ResearchReport, ResearchSeries, SeriesStatistics, StatisticRow, StatisticStatus, StatisticsPlan,
    TimeSlice,
};
pub use session::{
    AppliedEvent, CompletedSession, RunBinding, RunConfiguration, Session, TradingInput,
};
pub use trading::{
    BarOutcome, EventOutcome, ExecutionPort, MarketBar, NamedFactorExpr, StrategyDecision,
    StrategyPort, TradingCheckpointPosition, TradingEngine, TradingEvent, TradingEventPort,
    TradingRunError, TradingTask,
};

pub struct OnlyAlphaRuntime;
impl OnlyAlphaRuntime {
    pub fn new() -> Result<Self, Error>;
    pub fn run_research(&self, panel: &ResearchPanel, plan: &ResearchPlan)
        -> Result<ResearchReport, Error>;
    pub fn trading_engine(&self, instruments: Vec<OnlyInstrumentId>, factors: Vec<NamedFactorExpr>)
        -> Result<TradingEngine, Error>;
}
```

[因子组](../calculation/src/factor_expr/group.rs)绑定完成后，使用 [`ResearchPlan::from_factor_group`](src/research.rs) 建立研究计划。交易任务使用 [`NamedFactorExpr::from_group`](src/trading.rs) 生成保留组绑定的成员列表，交给 `backtest_with_ports`、`sim`、`live`，或用于构造回调的 `FrozenFactor`。`OnlyAlphaRuntime::trading_engine_for_group` 也可直接装配同一事件主循环。引擎校验组成员完整且绑定一致，按组声明顺序推进，随后按调用方给出的顺序推进附加因子。

**纯因子研究**

单标的 `Study` 的观察窗最多 32,768 根（`time_series::MAX_STUDY_ROWS`）。开发段和样本外段各最多 16,384 根，奇数观察时样本外段多一根。较长段的行数与重采样次数之积上限为 8,388,608。预热由整个输入面板统一提供，宿主还需核对含预热的 Dataset 行数和字节预算。研究标签在连续时间轴计算，每段统计分别排除需要段外数据的配对。

单标的研究由 [`Study::new` 和 `OnlyAlphaRuntime::run_time_series`](src/time_series.rs) 绑定观测窗、预测跨度、抽样参数和固定种子。受理方保存 `Study::to_record()` 中的完整四项比较族。Runtime 先核对预热行、时间轴和因子输入，再对开发段及样本外段分别排除跨界标签。返回的 `Completion` 包含计算序列、两条统计记录、报告与因果证据。宿主按原冻结输入独立重算后使用 `verify_members` 比对全部内容。超预算、错轴和正文不一致均返回错误。此接口不授予认领、发布或进程回收证明。

[`Study::describe`](src/time_series.rs) 面向已核实来源的单标的研究发布。输入原因果证据正文、计算序列和两段统计，复用 `verify_statistics` 的轴、预热、数值与统计核对，正文错配即拒绝。返回[统计库](../research-statistics/README.md)的 `Descriptive`，可读取开发段定档的分层收益、相邻信号稳定性，或与同源同窗的另一份研究做分段信号相关。宿主负责核验每个发布的权限并比较行情来源。该视图不改变原抽样计划和推断。

读回时，`Study::verify_statistics` 接收因果证据、计算序列和两条统计记录，按原计划核对预热、时间轴、规范数值和样本边界，再逐段调用统计库复核记录。缺项、错序、计划或统计记录不一致均返回错误。该接口不执行因子或自助抽样，调用方仍须核对来源授权和计算结果引用。

参数化独立因子在 Calculation 绑定后，把同一份 `BoundFactorAsset::expr()` 交给 `ResearchPlan::new`，交易用 `NamedFactorExpr::from_bound_asset` 保留来源和参数身份。策略将同一资产按不同参数绑定到多个输入时，使用 `NamedFactorExpr::from_bound_asset_as` 指定别名。别名仅标识策略输入，每份资产仍按各自的参数核对指纹。运行、报告和恢复均使用绑定后的表达式指纹。冻结策略回调摘要同时绑定该独立因子的精确身份。认证方用 [`FrozenFactor::bound_expression_sha256`](src/trading/callback.rs) 从已绑定的独立因子表达式计算同一摘要。布林带三轨通过既有的组入口和检查点装配。[Rust 交易装配](src/trading.rs)

1. `ResearchPanel::new(snapshot, instruments, warmup)` 接受读取方提供的冻结快照引用，以及逐标的的 `(OnlyInstrumentId, Vec<OnlyTimestamp>, Cohort)`。`Cohort` 按字段存放 `Option<Decimal>` 列。构造器排序标的，拒绝重复标的，核对各标的严格递增的 i64 纳秒时间轴、字段集合和列长，并在计算摘要前限制输入总格数和字段名字节长度。字段名上限沿用表达式解析器的 `MAX_IDENT_LEN`。预热行参与因子求值；从 `warmup` 下标开始计入统计。需要历史成员时调用 `with_universe`，传入冻结池及逐时点的可见截止、日历与可见性规则摘要。缺证或成员不在标的轴内时拒绝；成员绑定参与面板摘要，报告可读取 `membership_digest()`。重放时，用 `verify_content` 将实际面板摘要与原先留存的预期值核对。快照授权与原始行情封印由读取方负责。[面板实现](src/research_panel.rs)
2. `ResearchPlan::new(factors, targets, minimum_observations)` 按声明顺序接收 `(String, FactorExpr)` 因子和 `(String, TargetExpr)` 标签；同一角色内名字唯一。最小有效配对数至少为 2。窗口等精确参数在编译表达式时固定，报告沿用包含实参、算子语义版本与数值政策的 DAG 指纹。因子执行器拒绝前视。研究计划只接受逐标的时间序列标签，横截面标签返回 `RESEARCH_TARGET_SHAPE`。标签可以向前读取同一标的在冻结切片内的值，尾部不足保留 NULL。[表达式接口](../calculation/src/factor_expr/mod.rs)
3. `run_research` 对每个声明分别求值一次。`ResearchReport` 保留快照引用、面板摘要、排序后的标的、完整事件时间、预热行数和最小配对数。报告通过只读访问器提供轴和结果。`factors()` 和 `targets()` 分别返回名字、指纹和 `[标的][事件]` 值矩阵。`comparisons()` 按因子优先、标签其次的声明顺序返回统计，每组保存两侧在报告内的固定索引。结果矩阵和统计行在分配前按算子库的 `MAX_CELLS` 核对。全部表达式的累计向量求值开销、横截面配对槽位分别按 `MAX_WINDOW_WORK` 核对，超限返回 `RESEARCH_RESOURCE_BUDGET`。统计行 `rows[i]` 对应 `timestamps[warmup + i]`。[研究门面](src/lib.rs) · [研究结果](src/research.rs)
4. 每行对同一时点的完整配对计算等权 Pearson IC 和精确平均秩的 RankIC，保留配对数和状态。配对不足、因子或标签零方差时返回有明确原因的空值。样本摘要只消费已输出的有效 Q12 值，样本标准差分母为 `n−1`，IR 为均值除以样本标准差，不年化。因子 DAG 使用注册表的 28 位政策；研究统计使用 38 位 Decimal 上下文，输出按 half-even 舍入到 Q12。[统计实现](../research-statistics/src/math.rs) · [统计定义](../../docs/adr/0082-research-target-statistics-evaluation-authority.md) · [摘要定义](../../docs/adr/0119-rich-research-statistics-authority-and-factor-quality-evidence-contract.md)
5. `ResearchPlan::with_statistics` 附加按事件时间排列且互不重叠的半开分期，以及按因子名指定的比较对。`run_research` 在表达式求值前核算报告中比较与分期摘要的分配预算。`factor_report()` 提供只读类型化数据和 JSON 视图。`comparisons()` 与其中的因子对标签结果共用同一份数据。正式结果发布和 Qualification 准入各由所属模块负责。[统计计划](../research-statistics/src/plan.rs) · [报告视图](../research-statistics/src/view.rs)

6. 在 `runtime::research` 导入 `ResearchOptions`、`DiagnosticsPlan`、`ExpectedGrid` 和 `ForwardReturnDefinition`，用 `StatisticsPlan::with_research` 声明扩展诊断。收益标签用 `ForwardReturnDefinition::expression()` 生成，再以同一标签名放进 `ResearchPlan`。Runtime 在挂载计划时核对标签名和表达式指纹，在同一冻结面板上生成收益矩阵及其证据，并把这份矩阵同时交给普通 IC 和收益诊断。从 `factor_report().research()` 读取扩展结果。期滞后诊断使用绑定到面板的预期观测时点，按这条网格识别缺失期；缺少网格时仍可读取收益诊断。
7. 启用 `WalkForwardPlan` 后，Runtime 从实际编译的目标表达式取得标签依赖证明，供统计库检查标签是否越过折边界。样本保护方和试验登记方提供的折证据、家族摘要与本次评估标识通过 `ResearchPlan::with_research_evidence(ResearchRunEvidence)` 传入。证据缺失时报告保留适用的描述统计，并标记确认性评估缺证。[统计计划](../research-statistics/src/plan.rs) · [样本外证据](../research-statistics/src/folds.rs)

只比较因子时，调用 `ResearchPlan::for_factor_pairs(factors, pairs, minimum_observations)`，传入至少一对指定因子，再从 `factor_report().pairs()` 读取结果。分期适用于因子与标签的比较。各分期按因子观测时间归组，标签先在完整冻结面板上求值，因此期末观测可使用下一期行情。`ResearchReport::target_lookahead_steps()` 按标签声明顺序返回最大前视步数。`ResearchSeries::target_lookahead_steps(&TargetExpr)` 以指纹核对标签表达式，错配返回 `RESEARCH_STATISTICS_BINDING`。`ResearchReport` 的 `summary_view()`、`comparison_view()`、`slice_view()`、`detail_view()` 在各自的标签定位信息中输出对应步数。例如 `Lead($close, 1)` 使用同一标的的下一条观测，`$close` 的前视步数为 0。`factor_report()` 提供只基于矩阵的原始统计，其视图中该字段为 `null`。

因子与标签的每行 `sample_count` 记录双方有值的标的数，`missing_counts` 分开记录仅因子缺值、仅标签缺值和双侧缺值。绑定标的池时，四项合计为当期进入研究样本的成员数。其余面板按整条标的轴计数。覆盖摘要按样本期累计。

`ResearchReport::membership_row_digests()` 按完整报告时间轴返回逐行的成员身份摘要，包含预热行。每行摘要绑定有效时点、可见截止、当时的成员与覆盖证据，以及日历和可见性规则。截止后才可见的历史更正和未来行情不参与旧行的摘要。面板摘要继续绑定整个冻结输入，标签按各自的前视窗口求值。[研究结果](src/research.rs)

例如，在已有 `snapshot` 和同轴行情 `instruments` 上，用五期均价检验下一期简单收益，同时比较均价因子与成交量因子。面板每个标的均提供 `close`、`volume` 两列，至少包含 5 个时点。`start_ns` 和 `end_ns` 是调用方选定的样本区间，每行至少需要 3 个完整配对。

```rust
use onlyalpha_calculation::factor_expr::{FactorExpr, TargetExpr};
use onlyalpha_runtime::{
    ComparisonRef, OnlyAlphaRuntime, ResearchPanel, ResearchPlan, StatisticsPlan, TimeSlice,
};

let panel = ResearchPanel::new(snapshot, instruments, 4)?;
let statistics = StatisticsPlan::new(
    vec![TimeSlice { start_ns, end_ns }],
    vec![("mean5".into(), "quantity".into())],
)?;
let plan = ResearchPlan::new(
    vec![
        ("mean5".into(), FactorExpr::compile("Mean($close, 5)")?),
        ("quantity".into(), FactorExpr::compile("$volume")?),
    ],
    vec![("next_return".into(), TargetExpr::compile("Lead($close, 1) / $close - 1")?)],
    3,
)?.with_statistics(statistics)?;
let report = OnlyAlphaRuntime::new()?.run_research(&panel, &plan)?;
let observations = &report.comparisons()[0].coverage;
let factor_pair = report.comparison_view(ComparisonRef::FactorPair(0))?;
let slice = report.slice_view(0, 0)?;
```

**主循环（[src/trading.rs](src/trading.rs)）**：

- `MarketBar` 承载一个事件时间的完整横截面：构造时按标的身份排序并拒绝重复（`TRADING_DUPLICATE_INSTRUMENT`），缺失字段保持 `None` 而不当作零。
- `NamedFactorExpr` 把一个名字与一份已编译表达式绑定。名字是策略绑定身份，1..128 字符，重名以 `TRADING_FACTOR_NAME` 拒绝。`compile_with_allowed_fields` 声明扩展算子的派生字段集合，只有列在其中的 `$<field>` 才能进入表达式。
- `TradingEngine::handle_event` 按调用顺序处理一个 `TradingEvent`。`Market` 核对截面形状和行情时间严格递增，推进因子，并用同一份账户快照逐标的调用策略。整根行情的意图都通过标的检查后，才按标的顺序及策略返回顺序调用 `ExecutionPort::submit`。全部处理成功后返回 `EventOutcome::Market`。
- `Venue` 携带券商库已经解码的 `Fact`，调用 `ExecutionPort::observe_venue`。端口负责关联原命令、校验范围与重复、处理冲突，并通过所属经济模块应用成交。`VenueObserved` 只表示端口完成了本次观察。回报可在两根 bar 之间或与行情同一时刻到达，保持交付顺序，无需等下一根 bar，也不推进因子。
- `TradingEventPort::next_event` 逐条交付输入，`Ok(None)` 表示来源结束。`TradingEngine::run` 在 `handle_event` 成功后将原输入和结果交给 `consume(&TradingEvent, EventOutcome) -> Result<()>`。回调返回 `Ok(())` 后才读取下一条事件。读取来源失败时返回 `TradingRunError::Source`。`Processing` 和 `Consumption` 都保留底层错误并归还已取出的原事件，后续事件仍留在来源中。`Processing` 表示处理报错，执行方可能已产生事实，调用方须按原身份查询并对账。`Consumption` 表示当前事件已处理，消费方因预算不足等原因拒绝了结果；因子状态和已提交命令不会回滚。两类错误都不授权重发命令。

**按模式创建交易任务**

`OnlyAlphaRuntime` 的三个构造器各自返回一个独占引擎、输入源、策略和执行端口的 `TradingTask`。调用 `task.run(consume)` 逐事件消费结果，`task.engine()` 可读取本任务的因子检查点。任务装配时核对引擎、运行实例、网关、账户、代次和模式。回测再核对经济端的完整 `RunConfiguration` 指纹，持续交易则核对含内核工件的 `TradingBinding` 指纹。[任务对象](src/trading/task.rs)

| 构造器 | 行情、时钟与执行 |
| --- | --- |
| [`backtest_callback`](src/trading/backtest/callback.rs) | 构造绑定冻结行情、策略回调、经济政策与内存虚拟券商的有限回测任务。需要自行装配策略与场所端口时，使用 [`backtest_with_ports`](src/trading/backtest.rs)。 |
| [`sim`](src/trading/sim.rs) | 宿主逐条交付带事件时间的实时输入。虚拟场所按该截面推进，先前订单在该时点产生的回报先于本次策略决策应用。最后一根行情后的待处理回报也会交付。持续交易的经济端持有持久绑定。 |
| [`live`](src/trading/live.rs) | 宿主交付有序行情和券商回报。经济端完成风控与准入，`LiveExecution` 核对原命令的 Ready 记录，宿主网关按当前权限持久派发。支持挂起状态并从原网关重读结果。 |

异步 LIVE 通过 `TradingTask::run` 核对来源位置后开启行情。开始、准入与封存的执行端口接收 Runtime 私有构造的证明。`TradingRunState::DispatchPending` 返回原派发，等待期间停止读取后续有序输入。宿主通过 `verified_gateway_parts` 取得 Runtime 读取端，从原拥有者的已确认事实核对准入归属，再在最终交付前比较当前事实头和输入标记。完整消费原行情后持久封存。恢复时同时核对 Broker 前缀、冻结输入定位及因子检查点。存在未封存行情或缺少定位证据时，`run` 返回 `RecoveryRequired`，允许同一任务按原 Broker 顺序接收安全回报。[执行端口](src/trading/execution.rs) · [统一事件循环](src/trading.rs)

`MemoryBacktestVenue::new` 接收 `VenueFingerprints` 中的模拟券商来源指纹和冻结行情输入指纹，分别核对场所配置和原始 `Inputs`、冻结面板及终止时点。场所在同一内存虚拟券商实例上推进时钟、模拟撮合并发布原始回报。普通回放在冻结结束时点释放到期回报，`finish()` 核对行情耗尽和场所排空。[冻结输入](src/trading/backtest/inputs.rs) · [内存虚拟场所](src/trading/backtest/memory_venue.rs)

[`backtest_callback`](src/trading/backtest/callback.rs) 接收 `BacktestRequest` 和下一开盘经济政策。请求包含冻结回放面板、原始 `Inputs`、运行及场所绑定、已核验的 `CallbackStrategy` 和一组 `FrozenFactor`。调用方须按原归属核对正式策略修订与定义、实际工件和执行绑定的关联。`RunBinding::for_callback` 将这些核验后提供的身份与输入、内核工件和配置固定到回放。每个因子按别名核对提供的不可变修订和 `FrozenFactor::expression_sha256()`。独立因子以编译后的规范表达式 UTF-8 文本重算 SHA-256，组成员的摘要同时绑定组和表达式 DAG 的指纹。

[`RunConfiguration::cash_backtest`](src/session.rs) 创建通用现金配置 2。[`RunConfiguration::next_open_cash_backtest`](src/session.rs) 创建专用配置 5。两者都要求单现金标的、单位乘数、单个策略资金簇、分配本金等于账户初始现金，并以冻结定义的内容指纹作为本地策略修订。逐币现金现货另用配置 4。

配置 5 限于 `BACKTEST` 下的 `NEXT_OPEN_LONG_ONLY_V1` 整笔成交模型。Runtime 用原 Run、冻结执行记录、输入指纹和政策调用 [`WorkingState::for_next_open`](../execution/src/working.rs)。普通 `Session::new`、`FillQuantum` 和部分成交路径不能使用这份配置。Account 检查点 6 和 `NO_CUMULATIVE_LIMIT` 固定在配置中。历史订单、成交、闭合周期的数量不触发拒单。每笔交易仍需核对资金、预留、可卖量、费用、市场规则和风控。若历史原件无法完整记录或复核，计算失败，不返回可发布收益。

[下一开盘执行](src/trading/backtest/next_open.rs)在预留资金和派单前核对市场结论。政策绑定规则快照时，准入和拒单都必须附上同一快照、证据版本、参考价、事件时间、起因、拒因字段和未舍入的价量乘积。未绑定快照的政策也须保证所附证据与本次开盘一致。合法拒单保留原因并继续回放。矛盾或缺少必需证据时停止计算。成交入账前另按币种精度核对金额，并检查证据版本、费用、返佣与结算政策。核验失败保留已受理的订单及原有事实，不能将该笔记为成交或输出成功结果。

[普通回调复演](src/trading/backtest/finite.rs) 从冻结输入重新执行策略与模拟场所，核对两份执行记录并逐步应用到新会话。收尾由 [Execution](../execution/src/working.rs) 对照重算的事务和成交归属逐行比较原件，避免再复制整组输入。接收外部正文时还须比较原账户检查点。任何差异均拒绝该结果。

[`SingleInstrumentReplay`](src/trading/backtest/inputs.rs) 接收可信来源、原始闭合 Bar 和样本首根开盘时间，从同一批 Bar 构建行情输入与 OHLCV 面板。[`BoundCallbackBacktest`](src/trading/backtest/callback.rs) 要求原始 Bar 按时到达，核对券商作用域、本金、回调定义与本地修订的关联以及策略输入，绑定市场政策与场所来源。调用 `request(&factors)` 得到 `backtest_callback` 所需的请求。

`SingleInstrumentReplay::from_frozen_bars` 从已核验行情切片选择截至指定时点可见的原柱，要求原柱恰好覆盖所声明的报告窗口，并将切片摘要与原数据集绑定共同纳入回放来源。后续版本留在行情切片供查询。`inputs` 返回与因子面板同一份冻结行情，用于装配模拟场所和恢复校验。

现金现货逐币结算可用 [`RunConfiguration::spot_cash_backtest`](src/session.rs) 绑定单标的、基础币和初始逐币余额。`Session::apply_spot_venue` 从原 Broker 日志复核成交、费用和终态，同一观察重复提交保持幂等；证据齐备后重提交待对账观察，读取已应用事件及逐币余额。线性永续通过 `Session::apply_original` 绑定冻结市场截点和 Broker 来源，经济会话处理净仓多空开平、只减仓、资金费与保证金释放。

逐币现货限价回测用 [`SpotLimitPolicy`](src/trading/backtest/spot.rs) 固定买价、卖价和市场插件提供的静态规则。[`RunBinding::for_spot_limits`](src/session.rs) 绑定原生策略、输入、限价政策和场所。`OnlyAlphaRuntime::backtest_spot_limits` 接收 `SpotLimitBacktestRequest` 及市场准入回调，先核对策略执行摘要、日历、因子和实际场所，再装配统一事件循环。准入回调须原样保留规范委托。现场和检查点复演都按原估值时点核对方向、限价和规则。`SpotLimitBacktestTask` 负责推进、导出前缀和交付完成的会话与场所原件。

现货限价与永续合约入口分别给订单时钟绑定现货持仓目标和合约意图，原生策略无需声明特定数量参数来标识市场。采用动态仓位、ATR 初始止损或分批止盈的现货策略均须核对冻结限价与执行政策。固定价和相对偏移分别逐项匹配，避免策略用不同的价格校验初始止损距离或各档卖量与余仓的名义额。按 R 倍数退出时，两个入口都把实际持仓和开仓信号的 ATR 交给同一订单时钟，止盈档位按成交成本到初始止损的距离确定。

策略读取同一估值时点的账户、持仓、在途委托与因子，返回维持或目标总数量。维持不发单。目标只扣除持仓及已接受或部分成交的同向剩余量，按差额方向发出 GTC 限价单。未知、待撤或剩余量缺失时阻断本拍，反向或超量也不补单。因子集为空、尚在预热或任一因子缺值时，`CALLBACK_FACTOR_UNAVAILABLE` 阻断增仓，减仓仍须通过正常准入。[`StrategyPort::propose`](src/trading.rs) 通过 `InstrumentProposal::Blocked` 将原因留在 `BarOutcome::decision_block`，继续处理后续回报，待下一次目标重新核量。原市价与永续端口沿用既有回调。

在有效的静态规则下，差额的数量、步长或名义金额不合规时按 `SPOT_LIMIT_RULES` 阻断本拍。规则过期、绑定冲突或原件异常仍返回错误。[`SpotLimitBacktestTask::decisions`](src/trading/backtest/spot.rs) 在任务完成交接前按序提供 `SpotLimitDecision` 切片。每条记录保留实际回调的可见时间、输入身份、因子、账户、在途委托、原决定与理由、阻断原因和可选意图。已有持仓或在途量覆盖目标时仍保留目标。产生意图时可按 `decision_identity` 核对意图理由码。准入、成交与入账仍须核对会话及原场所。

[`backtest_perpetual`](src/trading/backtest/perpetual.rs) 接受单标的、单资金簇、单结算币的有限线性净仓配置。调用方先从 Strategy 的可信原生注册表加载入口，用 `SingleInstrumentReplay` 或 `PagedMinuteReplay` 冻结闭合 BAR，并用 `PerpetualBacktestRequest::input_fingerprint` 把 BAR 和纯时钟绑定到 Run。该入口在首个回调前核对策略修订、入口执行摘要、日历及因子，再调用 `backtest_with_ports` 装配统一交易循环和 [永续经济端口](src/trading/perpetual_owner.rs)。永续配置只经该核验入口装配。策略读取真实多空仓位和在途单，返回显式限价合约意图。只有闭合 BAR 推进撮合。资金费在同边界原价及相关成交完成经济应用后结算，再交付该拍策略。缺证期间拒绝新增风险并继续处理可证成交和撤单。任务使用相同冻结输入从头重放。

[`PerpetualBacktestTask::with_page_prefetch`](src/trading/backtest/perpetual.rs) 消费尚未开始的任务。分页回放由两个作用域线程分别重开下一页成交柱、按物理页顺序解码下一页 MARK 或 INDEX。每路使用零容量通道，交付后才准备下一页。策略、撮合和资金费仍由同一事件循环按可见时点推进。提前结束时释放接收端并等待线程，来源错误在消费对应页时返回，线程异常拒绝结果。平面回放直接执行。独立复核不使用预读缓存。

[`backtest_perpetual_observed`](src/trading/backtest/perpetual.rs) 在同一执行路径中向观察者交付每次实际回调的因子、只读账户、在途委托、原始决定和当前原柱的 `MarketInput` 身份。分页回放在整页验真时同步计算行摘要，观察者只收到当前行的身份。观察者可以核对维持或下单的理由，不能修改意图。核对失败时任务停止。无回调的时钟或参考价格事件不产生策略决定。

现货限价任务的 [`SpotLimitBacktestRequest::input_fingerprint`](src/trading/backtest/spot.rs) 用原 `MinuteReplay` 与终止时点计算场所输入身份。分页和完整面板在同一冻结输入上身份一致。事件源、模拟场所与观察者共享当前验真页。场所只将已交付的原柱和全局位置封装为 [`SpotMarketObservation`](src/trading/spot_owner.rs) 交给经济端，`SpotLimitDecision.close` 和 `input_identity` 同取自该柱。会话只保留分页窗口的身份、时段和行数，不持有整窗行情。

冷读现货限价结果时，[`RunBinding::for_frozen_spot_limits`](src/session.rs) 用冻结策略定义、原映像摘要、场所和限价政策恢复绑定。分钟检查点交给 [`Session::restore_minute_spot_prefix`](src/trading/spot_replay.rs)，从独立行情游标和经济原件页逐条核对估值与已应用的券商前缀。随后 `Session::verify_spot_replay` 以场所轨迹字节和摘要组成的元组及 `Some(replay)` 重开原柱，核对场所顺序、账户检查点和权益点。普通现货使用 `Session::restore_spot_prefix` 及检查点内的原件，核验时传 `None`。缺页、换页或绑定不符均拒绝。

永续作业使用 [`PerpetualBacktestRequest::verify_retained`](src/trading/backtest/perpetual.rs)，按冻结窗口、原始 BAR、执行配置、账户检查点和 Broker 原件核对留存的经济结果，返回权益点。该入口只适用于无额外纯时钟输入的窗口。绑定或经济事实不一致时返回错误。两种冷读都不加载策略回调，也不重新撮合。

现金现货和有限永续按原闭合 BAR 的首次可见时间 `ts_init` 推进因子、策略和估值，样本及预热仍归属各自的经济区间。单标的输入要求首次可见时间严格递增，同刻或倒序交付拒绝。以闭合 OHLC 驱动的撮合只使用订单在该 BAR 开盘时已具备资格的区间，同一边界按既有收盘决策和下一开盘顺序处理。成交最早在该 BAR 首次可见时形成并交付。资金费资格读取原模拟 Broker 事实及其经济前缀，BAR 的经济结束时间和明确的经济时钟推进共同约束截点证明。终止释放回报只推进可见时钟。

普通 MARK、INDEX 的原始版本及修订随永续配置的 `source_rows` 一同冻结，按各自的 `ts_init` 在同一事件循环交付。当前槽位的 MARK 修订自发布起参与估值。历史槽位的修订进入已应用序列，当前估值仍使用较新槽位。INDEX 进入已应用序列并保留原始正文。资金费使用同一原始来源行证成的结算 MARK。

同一名义槽结算前已见两种冲突的结算内容时，该槽进入待对账，暂缓入账。若冲突发生在首次入账后，保留原账并拒绝第二笔。样本结束仍有未决资金费时，任务返回 `VENUE_FUNDING_UNRESOLVED`，并保留已应用的经济前缀供核对。

资金费的闭合水位来自截点之后首个已见的冻结 CLOCK 或 BAR。MARK、INDEX 和 FUNDING 帧只推进参考事实的可见时间，回放末端只推进场所回报的收尾时钟。

受控毫秒回放用配置中独立冻结的 `funding_replay` 报告区间及连续规则分段枚举名义槽，并与原输入绑定的样本核对。预热提供因子状态，尾部交付和场所 `DRAIN` 推进可见性。报告日期沿用冻结区间。结算帧按原始观察纳秒和冻结行序交付，等价重复只用首个原对入账。入账先闭合仓位截点所在的经济毫秒，并确认截点前的原成交已观察且已应用。回放结果保留原行与各时点，供冷读复核。

[`PerpetualBacktestTask`](src/trading/backtest/perpetual.rs) 持有已核验的策略、引擎和执行端口。通过 `run` 推进并消费事件，通过 `session` 只读查询已应用事实与当前账户。回放排空后，`finish` 依次核对场所与会话均已闭合，返回 `CompletedSession` 和 `CompletedMemoryVenue`。

可信宿主可以在同一有限任务的两次 `run` 之间，通过 `PerpetualBacktestTask::request_cancel` 提交 `OnlyCancelOrderRequest`。入口采用正在运行的场所时钟，并返回原 Broker 的派发状态。场所关闭后会在登记撤单前拒绝请求。派发后继续推进同一任务，只有原始终态和累计成交证明齐备才释放剩余额度。重放含宿主撤单的回测时，在同一可见事件处提交同一请求。[宿主撤单入口](src/trading/backtest/perpetual.rs)

[`SpotSessionOwner`](src/trading/spot_owner.rs) 与 `MemoryBacktestVenue` 通过 `backtest_with_ports` 接入统一事件循环。`OrderIntent::quote_market_buy` 声明报价币本金上限，装配时核对委托单位和金额，并提供冻结费用上限和市场准入政策。待对账回报继续留在原 Broker 日志中，场所允许处理随后到达的事实，并用推进后的原日志重新检查。输入耗尽后仍未闭合时返回 `VENUE_SPOT_RECONCILIATION_INCOMPLETE`。

[`Session::spot_replay_checkpoint` 和 `restore_spot_prefix`](src/trading/spot_replay.rs) 用调用方保留的摘要绑定现货会话与原 Broker 日志。恢复沿原观察的可见前缀重新验证成交、补费、终态和回执。成交已经入账但 Broker 尚未确认时，补费继续待对账。恢复后先确认原成交，再处理补费，重放期间成交和费用各入账一次。已确认的部分成交及未闭合冻结随同前缀恢复，调用方再接回受控场所。

装配 `SpotSessionOwner` 和 `MemoryBacktestVenue` 时，统一回放先应用闭合行情前缀内可见的 Broker 回报，再用原收盘价和冻结 Run 绑定的固定模型换算价生成本拍 Account 估值。策略与结果共用 Account 权益。非零资产缺少换算价或 Broker 待对账时，本拍权益不可用。因子和回报继续推进，`BarOutcome::decision_block` 给出本拍未调用策略的原因。期初缺价时完整收益和回撤保持不可用。 [有限模拟场所](src/trading/backtest/memory_venue.rs)

`MemoryBacktestVenue::spot_replay_checkpoint` 导出绑定 Run 的冻结行情、原 Broker 观察前缀和会话记录。现场通过 `SpotSessionOwner::finish_with_venue` 核对已完成场所。冷读用 `Session::restore_spot_prefix` 重放，并把返回的 Broker、原场所轨迹字节和单独留存的摘要传入 `Session::finish_spot_replay`。完成时核对冻结 Bar 全数、终止推进时点、Broker 协议日志头和逐笔原回报及应用顺序，所得经济结果绑定原场所轨迹头。绑定了执行驱动的现货会话从首柱前就需要原场所终止证据。终止前可恢复已有前缀，完成请求会被拒绝。 [现货会话恢复](src/trading/spot_replay.rs)

该入口接受一个标的和一个策略资金簇。预热期间只推进因子，样本期按收盘可见状态调用策略。[公共适配层](src/trading/callback.rs) 绑定因子、生成回调上下文，并把目标总持仓与已确认仓位的差额换算为精确订单意图。普通准入拒绝保留原因，已准入订单消费下一开盘的虚拟券商原始回报。`run` 完成后调用 `finish`，由 `CompletedCallbackBacktest::verify` 通过公共 `verify_callback_backtest` 重放因子、回调、经济前缀和场所事实，再返回证据、权益曲线和分析基准。冻结回调目前接入单标的有限回测，SIM／LIVE 仍由宿主传入 `StrategyPort`。

[`finish_with_cause`](src/trading/backtest/callback.rs) 完成同一收尾和复核。原始回放首次计算买入持有基准时，[`NextOpenPolicy::required_baseline_quote`](src/trading/backtest/next_open.rs) 可以通过 `BacktestFinishError::InvalidBaselineQuote` 保留报价方返回的无效输入码和原错误。该方法默认沿用 `analytical_entry_quote`，覆盖时必须保持同一报价和校验。普通订单拒绝仍按事件处理，复核时重算报价失败只返回普通错误。运行宿主须结合冻结的规则解释错误码，并独立复算才能确认确定性拒绝。

[开盘复演](src/trading/backtest/finite.rs)只借用开盘投影，每次独立重建政策绑定、订单请求和模拟场所。逐项核对开盘字段、决策、拒因及受理与成交回报的原文和顺序，不能用交易摘要代替原文比较。

[跨进程交接](src/trading/backtest/completion.rs)时，子进程用 `CompletedCallbackBacktest::write_completion` 按规范顺序写出原件。父端以自己的冻结请求与政策独立运行、复演并逐块比对长度、内容、摘要和 EOF。正式管道不按声明分配整件，不解析对端的完整 JSON 树。`completion_bytes` 和 `OnlyAlphaRuntime::verify_callback_completion` 用于库内导出和独立重开已持有的规范原件。宿主仍须核实认领、子进程退出、回收和发布资格。

[`OnlyAlphaRuntime::verify_retained_next_open`](src/trading/backtest/completion.rs) 在冷读时复核配置 5 的 Run、冻结执行绑定、经济正文、账户检查点、权益点、基准和 Broker 已核对的协议日志。调用方提供样本首柱开盘价。末柱有估值输入时核对基准终值，空仓无末价时只核对可由原件证明的金额格式和现金下界。任何不一致返回错误。该检查不执行回调、撮合或交易主循环，也不授予发布许可。

仅[隔离诊断映像](../../docs/adr/0117-immutable-distribution-runtime-generation-and-new-work-activation.md#隔离诊断映像)的完成预算专项启用 `completion-diagnostic`。`CompletedCallbackBacktest::write_diagnostic_completion` 与普通入口共用编码实现，固定 `DIAGNOSTIC_BYTES` 为 65,536 字节。默认计算和安装探针使用普通编码，准备验证仍核对单件绑定。

[`Session::execution_preflight_peak`](src/session.rs) 返回已通过容量预检的候选前缀中事实条数与输入字节数的独立峰值，含随后被业务规则拒绝的候选，排除幂等重复和未通过容量预检的输入。`Session::recorded_order_commands` 只借用已提交的 Order 命令，按原序迭代。会话失效后拒绝读取命令。候选峰值、留存事实和订单命令分开计量。

[`PlaybackLimit`](src/trading/backtest/completion.rs) 区分 Order 单条命令、执行绑定、单件对象与深度保护及隔离诊断预算。`maximum()` 给出该项预算。`from_execution` 仅识别在原计算路径上由所属组件唯一计量的错误，通用解析失败和分配失败均无法证明实际超限。宿主需独立复算原请求才能确认执行拒绝。

以下单期归因与逐笔仓位周期扩展适用于通用现金配置 2。配置 5 保留常规完成结果中的闭合周期统计，不开放这两个扩展。

单期归因可用 [BacktestAttributionSelection](src/trading/backtest/attribution.rs) 指定两个样本内的 MarketInput 身份，并调用 [finish_with_attribution](src/trading/backtest/callback.rs)。完成验证按精确收盘事件保留两端 owner 状态和窗口内已应用费用。已完成结果的 `attribution_window()` 提供只读投影，读取时无需再执行策略。投影用于尚未发布的库级回测结果。

仓位周期分析可用 [finish_with_position_cycles](src/trading/backtest/callback.rs) 沿现有完成复核保留单簇、单标的现金回测的成交及收盘证据。`position_cycles()` 返回 [VerifiedBacktestPositionCycles](src/trading/backtest/position_cycles.rs)，其中每笔实际成交保留前后分配仓位、费项与完成事件顺序，每个 RAW 收盘保留同一运行的 MarketInput、分配快照及执行前缀。运行、输入及日历随投影冻结，Backtest Analysis 负责选择统计窗口、核对采样覆盖和计算输入。

`EconomicOwner` 提供账户快照、意图准入与经济回报应用。[`apply_finite_reference`](src/trading/execution.rs) 通过 `Cow<'_, Value>` 接收有限回测原件。分钟 MARK 和 INDEX 直接移交正文，常驻冻结切片中的参考价和资金费按需借用。执行端口先请场所核对原回报，再交经济端应用，最后确认交付。派单结果未知时，调用方按原命令查询和对账。虚拟场所已经推进行情、随后读取回报失败时，`VirtualEvents` 保留该行情，调用方可从 `into_parts()` 取回。[执行端口](src/trading/execution.rs)

**内存会话**由 [`RunConfiguration`、`RunBinding`、`TradingInput`、`Session`、`AppliedEvent`、`CompletedSession`](src/session.rs) 提供。装配时按对应路径校验组件和运行绑定。绑定只含 Kernel 执行所需的内容身份，不授予数据权限或外部派发资格。`Session::apply` 持有当前组件状态，按输入身份核对重复和冲突。事件须按序 `acknowledge`，未排空、执行失败或未满足经济结束条件均不能 `finish`。普通资金和风控拒绝保留原经济状态。`Session::apply_original` 在推进前核验 MARK、INDEX 和 FUNDING 的原件，证据缺失或错配时拒绝输入，已确认的状态和事实仍可读取。通过原件核验后，账户上下文错绑等执行错误会使会话失效。

**组合交易（[portfolio](src/trading/portfolio.rs)）** 通过 `PortfolioCallback` 将冻结标的池、交易日历、策略和因子接入 `backtest_with_ports`、`sim` 和 `live`。每个调仓事件调用一次组合策略，提供当期有资格的候选、全量当前持仓和未终结订单。退出成员通过持仓或订单继续留存。`EconomicOwner` 在策略读取账簿前确认该拍估值，再执行账户和风控准入。估值端口可以显式确认本拍无需更新，缺少确认时跳过策略决策。`Session::portfolio_book` 读取有限现金会话的账簿，`apply_cash_venue` 按原 Broker 日志应用接受、部分成交和终结回报，`cash_cancel_command` 从已应用的撤单请求生成有限场所命令。[执行端口](src/trading/execution.rs)

`PortfolioAdmissionTiming::AtDecision` 在决策事件准入。有限回测可冻结 `NextObservation`，在原输入中的下一个行情事件重新读取成员和账户证据。若要用次开盘准入，输入应包含该开盘时点。成员缺档时纯时序仍推进，截面及其下游按当前拍缺测处理。原订单的成交、撤单和对账继续由相应所有者处理。

[每周动量前十等权](../strategy/src/weekly_momentum_top10.rs)由 Strategy 的原生组合入口装载，经 `PortfolioCallback` 调用。策略把当期候选和冻结因子交给组合库，Runtime 使用同一条目标换算和订单执行链。受控有限回测由调用方装配经济与场所端口，生产接线还需要对应宿主和原始证据。

组合 SIM／LIVE 的恢复同时核对成员证据、行情位置、Broker 前缀和经济事实封存。行情封存之后的场所回报须有原 Broker 确认，经济事务追加须与对应的原应用凭据逐笔吻合。无法核对时进入恢复状态。有限回测的 [FillQuantum](src/trading/backtest.rs) 将冻结成交单位及费用估计绑定到原准入。实际成交与订单总量必须是该单位的整数倍。

[单标的分钟回放](src/trading/backtest/inputs.rs)对超过 65,536 行的单来源输入按每页 1,440 根保存版本 2 原件，核对每根的序号、时间网格、可见时刻和来源。面板和输入摘要按固定页序生成，执行步长不参与身份计算。[现货限价任务](src/trading/backtest/spot.rs)与[永续任务](src/trading/backtest/perpetual.rs)的 `run_segment` 接收非零收盘数及事件消费函数。返回 `None` 时在同一任务上继续，只有 `Some(TradingRunState::Drained)` 才表示真正排空。处理与消费错误按原规则返回。

会话只保存紧凑输入、事件和幂等索引，单输入上限 64 KiB。配置 5 允许历史事实增长。[会话](src/session.rs)要求 `minute_input_pin` 与原 Run 绑定的 `input_pin` 相同。绑定了该摘要的配置 4 分钟现货和配置 3 分钟永续回测每 1,440 条执行事实独立计量，完整前缀和累计字节仍可核对。其余会话沿用 128 MiB 和一百万条事实的累计限制。进程内存另行测量。结束时一次性生成 Account／Ledger 时间线、对账和完整经济结果；不把每步的完整 checkpoint 保存为历史。`CompletedSession` 只证明本会话结束，行情耗尽由 Backtest 证明，Backend 另加作业与发布条件。内存丢失后不能宣称可断点续算，由后端在新 Attempt 上按原冻结输入重算。

**持续交易持久端口（[src/durability.rs](src/durability.rs)）**：`DurableFactPort` 提供提交与恢复。`TradingBinding` 从校验过的 SIM／LIVE 配置、内核工件绑定流身份和版本。`RecoveryFacts::from_records` 需要同一快照内的绑定、水位和原事务，按序验证每条原输入、计划及经济投影，重建六个执行组件并对账；投影状态不是 `MATCHED` 时以 `TRADING_RECONCILIATION_MISMATCH` 拒绝恢复。绑定冲突、缺行、投影前驱未就绪或经济内容不符时同样拒绝。仅末条可处于已提交待投影状态；此时可读取恢复后的投影和原记录，必须由仓储确认原事务 Ready，重新读取后才能继续准备。`prepare` 生成的 `PreparedTradingFacts` 绑定原前驱、计划和事件；PG 适配器应在同一事务核对前驱并提交。`DurableCommitReceipt` 核对绑定与完整提交计划，只提供提交观察。数据库暂不可读和提交结果未知分别返回 `Unavailable`、`UnknownCommit`，由驱动继续核对原交易。

场所重复投递时，先用 `RecoveryFacts::observe_input` 按 `input_id` 查询当前已验证水位内的全部原记录，包括已提交待投影的末条事务。输入正文完全一致时返回原 `Record`，保留其 Ready 状态。同一身份对应不同正文时返回 `TRADING_INPUT_CONFLICT`，非法或缺失的身份返回内核校验错误。只有该身份在此快照中确实不存在时才返回 `None`，随后可按正常序列规则调用 `prepare`。

技术组合与持久化边界见[持久化契约](../../docs/rust-runtime-persistence.md)。旧 SQLite 存储、文件 journal、codec 及只读快照入口已随 ADR 0151 退役。

## 状态与生命周期

[`Session::new`](src/session.rs) 与执行工作态共享 `RunConfiguration` 的冻结配置正文。[`RunConfiguration::into_record`](src/session.rs) 消费配置并取回完整原文，仍有其他持有者时才复制。永续会话的[经济端口](src/trading/perpetual_owner.rs)与[参考价和资金费调度](src/trading/backtest/perpetual_reference.rs)使用当前工作态已核验的同一只读切片，交付时按唯一事实身份取回原文。新会话、独立复演和恢复仍各自校验绑定和原件，分别建立交易状态。

[回测完成正文](src/trading/backtest/completion.rs)从已完成的会话借用执行事实、经济结果、收盘曲线与账户原件。导出按实际嵌套深度检查单件、受检计量并顺序写入。接收方按独立复演的紧凑编码逐字节核对。两端不共享校验结果。

- **统一门面（`OnlyAlphaRuntime`）**：持有无状态研究引擎。研究计划和面板按调用借入，报告由调用方持有。
- **研究（`ResearchEngine`）**：完全只读，不改变输入面板、因子或标签，也不推进任何事件状态；同一输入重复运行结果逐位相同。
- **主循环（`TradingEngine`）**：持有各因子的滚动状态、最后行情时间与标的声明，`events()` 表示已处理的行情截面数。行情处理失败时回滚本次因子推进。逐单提交报错时立即停止提交后续意图，并返回端口的原始错误。已产生的事实由执行端口保留。该引擎仍可处理场所回报，后续行情以 `TRADING_SUBMISSION_RECOVERY_REQUIRED` 拒绝。调用方须核对已提交的前缀及出错意图的结果，并按运行模式的正式恢复流程处理。[恢复契约](../../docs/execution_runtime_recovery.md)
- **检查点（`checkpoint`／`restore_checkpoint`）**：只保存恢复内核所需的最小状态——标的集合、最后事件时间、事件数与每个因子的名字、表达式指纹、内核布局和算子状态。恢复时先核对版本、数量、标的、时间与行情计数的组合，再在临时副本中恢复各因子，校验绑定、布局及各自的步数。整份检查点通过后才一起替换因子状态与最后行情时间。任一校验或恢复失败，调用前的引擎状态完整保留。账户与外部成交事实的恢复和对账由执行端口的持久化事实负责，不进入内核检查点。恢复因子检查点也无法解除当前引擎的提交故障。
- [**因子组检查点**](src/trading/checkpoint.rs)：`group_checkpoint()` 返回含组指纹的检查点记录及整批记录的 SHA-256 摘要，`checkpoint_position()` 返回已处理的行情截面数及最后一根行情的精确时间。引擎恢复接口要求宿主独立提供冻结组绑定、精确位置和可信的原始摘要，校验通过后一次性安装整批因子状态。普通 `restore_checkpoint` 遇到组绑定引擎或带组指纹的记录时返回 `TRADING_CHECKPOINT_GROUP_EVIDENCE_REQUIRED`。
- [**任务恢复**](src/trading/task.rs)：SIM／LIVE 的宿主在对齐事件源和执行端口后，可用 `TradingTask::restore_group_checkpoint` 恢复因子状态。有限回测任务通过原冻结输入从头重放，调用此恢复入口会返回 `TRADING_CHECKPOINT_FINITE_REPLAY_REQUIRED`。[恢复契约](../../docs/execution_runtime_recovery.md)
- **有限作业会话（`Session`）**：纯内存运行，不写文件或 SQLite。事件须按序 `acknowledge`。按上述内存会话规则区分可恢复的拒绝和使会话失效的执行错误。失效后拒绝继续推进。
- **持续交易持久端口（`durability`）**：由后端 PostgreSQL 适配实现，维护原绑定、前驱与 committed-unready 投影边界；恢复失败或数据库不可用时拒绝新增风险，保留观察和恢复能力。

## 使用与验证

在调用方 `Cargo.toml` 声明本库路径依赖，从上述入口选择类型或端口；配置、输入记录与身份必须按对应正式契约构建。研究、回测与实盘使用同一份因子定义：研究与回测结果的逐点一致性由 `trading` 的单元测试直接断言。

[现货月档回放](../../plugs/onlyalpha-data-source-binance/tests/support/archive_spot.rs) 从外层使用 `RunConfiguration::cash_backtest`、`SingleInstrumentReplay` 和 `BoundCallbackBacktest` 装配资金、冻结行情、策略与券商。运行结束后，`CompletedCallbackBacktest::summary` 从已复核的 Account 和 Strategy Ledger 结果读取现金、权益和费用。币安数据源及 Crypto 市场政策由插件测试宿主注入。

[整日基准](../../plugs/onlyalpha-data-source-binance/benches/spot_day.rs) 通过 `next_open_cash_backtest` 独立装配所选行情前缀，分别计量主循环、收尾复演、编码和独立复核。原件与计时范围见[回测执行与恢复契约](../../docs/rust-backtest-replay.md#验证和计量)。定向单元测试包含[同会话连续交易与闭合周期](src/tests/finite_cash_cycles.rs)，执行仓库全量单元测试时无需再运行定向组。

在仓库根目录按验证范围选择以下命令。前两条分别运行本库的单元测试和功能测试。交易黄金单测可按组选择，集成测试可用 `--test` 指定 `memory_session`、`memory_perpetual` 或 `perpetual_economics` 等目标。

```sh
python3 scripts/unit_tests.py --package onlyalpha-runtime
python3 scripts/func_tests.py --package onlyalpha-runtime
python3 scripts/unit_tests.py --trading-golden runtime
python3 scripts/func_tests.py --package onlyalpha-runtime --test memory_session
cargo doc -p onlyalpha-runtime --no-deps
```

集成测试位于 [`tests/`](tests/)，独立单元测试统一集中在 `src/tests/`，仍由原业务模块挂载并保留私有访问；内联测试可保留。无外部服务依赖的库验证可在宿主机运行并记录平台；数据库或运行中应用验证使用固定 `onlyalpha-dev` 环境。

一级目录仅允许 `src/`、`tests/`、`examples/`、`benches/`，按需创建。编译资源归入 `src/`，专用测试数据随测试组织，共享参考数据使用根目录 `test-data/`。

性能基准入口与口径见 [BENCHMARK.md](BENCHMARK.md)。
