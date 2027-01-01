//! Backtest／SIM／LIVE 共用的统一事件主循环：同一事件链路、同一份 声明式因子定义与同一数值政策。
//!
//! 主循环不知道当前模式。行情与时钟、策略、风控／准入／券商／持久化事实全部由注入端口承担，
//! 因此回测与实盘只在端口实现上不同，不出现 `if mode == Backtest` 之类的分支。
//! 实盘派单权限属于执行端口；本模块不产出任何外部发单能力。
pub mod backtest;
pub mod callback;
mod checkpoint;
pub mod execution;
pub mod finite_owner;
pub mod live;
pub mod perpetual_owner;
pub mod portfolio;
pub mod sim;
pub mod spot_owner;
use onlyalpha_universe::VerifiedMembership;
use portfolio::{
    PortfolioBook, PortfolioCallback, PortfolioInputEvidence, PortfolioIntent, TradingUniverse,
    retained_instruments,
};
mod task;
pub use checkpoint::TradingCheckpointPosition;
pub use task::{TradingTask, VirtualEvents};

use crate::research::Cell;
use onlyalpha_calculation::factor_expr::{
    BoundFactorAsset, BoundFactorGroup, DagState, EventExecutor, FactorExpr, PanelDagState,
    PanelEventExecutor,
};
use onlyalpha_domain::{
    identifiers::OnlyInstrumentId,
    numeric::OnlyDecimal,
    strategy::{NamedFactor, OrderIntent, ReadonlyAccountState},
    time::OnlyTimestamp,
};
use onlyalpha_execution::Error;
use onlyalpha_operators::algebra::Decimal;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

type Result<T> = std::result::Result<T, Error>;

fn error(code: &str) -> Error {
    Error(code.to_string())
}

fn boundary(failure: impl std::fmt::Display) -> Error {
    Error(failure.to_string())
}

/// 领域 Decimal 与算子 Decimal 都是精确十进制，经规范十进制字符串互转无损。
/// 因子按 `DECIMAL28_HALF_EVEN_Q12_V1` 产出，落在领域取值范围之内；
/// 超出范围时 Fail-Closed，不做舍入或截断。
fn domain_decimal(value: &Decimal) -> Result<OnlyDecimal> {
    value
        .normalized()
        .to_plain_string()
        .parse()
        .map_err(|_| error("TRADING_FACTOR_NUMERIC_RANGE"))
}

/// 一个事件时间的完整横截面：标的身份与其输入字段按同一索引对齐。
/// 缺失值保持 `None`，不当作零。
#[derive(Clone, Debug)]
pub struct MarketBar {
    timestamp: OnlyTimestamp,
    instruments: Vec<OnlyInstrumentId>,
    cohort: Vec<BTreeMap<String, Cell>>,
    source: Option<MarketSourcePosition>,
}

/// Position and exact input identity read from the owning ordered source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MarketSourcePosition {
    stream: String,
    sequence: u64,
    input: String,
}

impl MarketSourcePosition {
    pub fn new(stream: String, sequence: u64, input: String) -> Result<Self> {
        if !crate::session::sha(&stream) || !crate::session::sha(&input) || sequence == 0 {
            return Err(error("TRADING_SOURCE_POSITION"));
        }
        Ok(Self {
            stream,
            sequence,
            input,
        })
    }
    pub fn stream(&self) -> &str {
        &self.stream
    }
    pub fn sequence(&self) -> u64 {
        self.sequence
    }
    pub fn input(&self) -> &str {
        &self.input
    }
}

impl MarketBar {
    /// 按标的身份排序并拒绝重复，保证同一横截面的遍历顺序确定。
    pub fn new(
        timestamp: OnlyTimestamp,
        mut legs: Vec<(OnlyInstrumentId, BTreeMap<String, Cell>)>,
    ) -> Result<Self> {
        if legs.is_empty() {
            return Err(error("TRADING_NO_INSTRUMENTS"));
        }
        legs.sort_by_key(|left| left.0.to_string());
        if legs.windows(2).any(|pair| pair[0].0 == pair[1].0) {
            return Err(error("TRADING_DUPLICATE_INSTRUMENT"));
        }
        let (instruments, cohort) = legs.into_iter().unzip();
        Ok(Self {
            timestamp,
            instruments,
            cohort,
            source: None,
        })
    }

    pub fn timestamp(&self) -> &OnlyTimestamp {
        &self.timestamp
    }

    pub fn instruments(&self) -> &[OnlyInstrumentId] {
        &self.instruments
    }

    pub fn cohort(&self) -> &[BTreeMap<String, Cell>] {
        &self.cohort
    }

    pub fn with_source_position(mut self, position: MarketSourcePosition) -> Self {
        self.source = Some(position);
        self
    }

    pub fn source_position(&self) -> Option<&MarketSourcePosition> {
        self.source.as_ref()
    }
}

/// 一个有名字的因子定义。名字是策略绑定身份，表达式是唯一计算来源。
#[derive(Clone, Debug)]
pub struct NamedFactorExpr {
    name: String,
    expr: FactorExpr,
    group: Option<GroupMembership>,
    bound_asset: bool,
}

#[derive(Debug)]
struct FactorGroupBinding {
    fingerprint: String,
    members: Vec<String>,
}

#[derive(Clone, Debug)]
struct GroupMembership {
    binding: Arc<FactorGroupBinding>,
    position: usize,
}

impl NamedFactorExpr {
    /// Carries the compiled expression and its exact asset binding into the trading engine.
    pub fn from_bound_asset(asset: &BoundFactorAsset) -> Result<Self> {
        Self::from_bound_asset_as(asset.name(), asset)
    }

    /// 用策略声明的别名装配同一资产的不同参数，保留原资产与精确参数的身份。
    pub fn from_bound_asset_as(alias: &str, asset: &BoundFactorAsset) -> Result<Self> {
        let mut named = Self::build(alias, asset.expr().clone())?;
        named.bound_asset = true;
        Ok(named)
    }

    pub fn compile(name: &str, source: &str) -> Result<Self> {
        Self::build(name, FactorExpr::compile(source).map_err(boundary)?)
    }

    /// `allowed` 是扩展算子派生字段的声明集合：只有列在其中的字段才能进入表达式。
    pub fn compile_with_allowed_fields(
        name: &str,
        source: &str,
        allowed: &BTreeSet<String>,
    ) -> Result<Self> {
        Self::build(
            name,
            FactorExpr::compile_with_allowed_fields(source, allowed).map_err(boundary)?,
        )
    }

    /// 生成自带组绑定的有名成员，可交给各模式任务和冻结策略回调。
    /// 交易装配会校验整组成员，并按组声明顺序运行。
    pub fn from_group(group: &BoundFactorGroup) -> Result<Vec<Self>> {
        let binding = Arc::new(FactorGroupBinding {
            fingerprint: group.fingerprint().to_owned(),
            members: group
                .members()
                .iter()
                .map(|member| member.name().to_owned())
                .collect(),
        });
        group
            .members()
            .iter()
            .enumerate()
            .map(|(position, member)| {
                let mut expression = Self::build(member.name(), member.expr().clone())?;
                expression.group = Some(GroupMembership {
                    binding: Arc::clone(&binding),
                    position,
                });
                Ok(expression)
            })
            .collect()
    }

    fn build(name: &str, expr: FactorExpr) -> Result<Self> {
        if name.is_empty() || name.chars().count() > 128 {
            return Err(error("TRADING_FACTOR_NAME"));
        }
        Ok(Self {
            name: name.to_owned(),
            expr,
            group: None,
            bound_asset: false,
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn expr(&self) -> &FactorExpr {
        &self.expr
    }

    fn group_fingerprint(&self) -> Option<&str> {
        self.group
            .as_ref()
            .map(|member| member.binding.fingerprint.as_str())
    }
}

fn order_factor_group(factors: &mut [NamedFactorExpr]) -> Result<Option<String>> {
    let Some(group) = factors.iter().find_map(|factor| {
        factor
            .group
            .as_ref()
            .map(|member| Arc::clone(&member.binding))
    }) else {
        return Ok(None);
    };
    // 有组成员在前，独立成员保留调用方的相对顺序。
    factors.sort_by_key(|factor| {
        factor
            .group
            .as_ref()
            .map_or(usize::MAX, |member| member.position)
    });
    let actual = factors.iter().filter_map(|factor| {
        factor
            .group_fingerprint()
            .map(|fingerprint| (fingerprint, factor.name()))
    });
    let expected = group
        .members
        .iter()
        .map(|name| (group.fingerprint.as_str(), name.as_str()));
    if !actual.eq(expected) {
        return Err(error("TRADING_FACTOR_GROUP_MEMBERS"));
    }
    Ok(Some(group.fingerprint.clone()))
}

#[derive(Clone, Debug)]
enum FactorExecutor {
    Series(EventExecutor),
    Panel(PanelEventExecutor),
}

impl FactorExecutor {
    fn new(expr: &FactorExpr, instrument_count: usize) -> Result<Self> {
        if expr.has_cross_section() {
            return Ok(Self::Panel(
                expr.panel_event_executor(instrument_count)
                    .map_err(boundary)?,
            ));
        }
        if instrument_count == 1 {
            return Ok(Self::Series(expr.event_executor().map_err(boundary)?));
        }
        Ok(Self::Panel(
            expr.panel_event_executor(instrument_count)
                .map_err(boundary)?,
        ))
    }

    fn layout(&self) -> &'static str {
        match self {
            Self::Series(_) => "series",
            Self::Panel(_) => "panel",
        }
    }

    fn step_count(&self) -> u64 {
        match self {
            Self::Series(executor) => executor.step_count(),
            Self::Panel(executor) => executor.step_count(),
        }
    }

    fn step(
        &mut self,
        cohort: &[BTreeMap<String, Cell>],
        members: Option<&[bool]>,
        membership_available: bool,
    ) -> Result<Vec<Cell>> {
        match self {
            Self::Series(executor) => Ok(vec![executor.step(&cohort[0]).map_err(boundary)?]),
            Self::Panel(executor) => match members {
                Some(mask) => executor
                    .step_with_membership(cohort, mask)
                    .map_err(boundary),
                None if !membership_available => executor
                    .step_without_cross_section(cohort)
                    .map_err(boundary),
                None => executor.step(cohort).map_err(boundary),
            },
        }
    }

    fn state_record(&self) -> Value {
        match self {
            Self::Series(executor) => executor.capture_state().to_record(),
            Self::Panel(executor) => executor.capture_state().to_record(),
        }
    }

    fn restore_record(&mut self, record: &Value) -> Result<()> {
        match self {
            Self::Series(executor) => executor
                .restore_state(DagState::from_record(record).map_err(boundary)?)
                .map_err(boundary),
            Self::Panel(executor) => executor
                .restore_state(PanelDagState::from_record(record).map_err(boundary)?)
                .map_err(boundary),
        }
    }
}

#[derive(Clone, Debug)]
struct BoundFactor {
    name: String,
    expr: FactorExpr,
    executor: FactorExecutor,
}

#[derive(Clone, Debug)]
pub enum TradingEvent {
    Market(MarketBar),
    Venue(onlyalpha_broker::Fact),
}

#[derive(Clone, Debug)]
pub enum EventOutcome {
    Market(BarOutcome),
    VenueObserved,
    DispatchPending(onlyalpha_broker::DispatchObservation),
}

#[derive(Debug)]
pub enum TradingRunState {
    Drained,
    DispatchPending(onlyalpha_broker::DispatchObservation),
    RecoveryRequired,
}

#[derive(Debug)]
pub enum TradingRunError {
    Source(Error),
    Processing {
        event: Box<TradingEvent>,
        error: Error,
    },
    Consumption {
        event: Box<TradingEvent>,
        error: Error,
    },
}

impl std::fmt::Display for TradingRunError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Source(error) => write!(f, "读取交易事件失败：{error}"),
            Self::Processing { error, .. } => write!(f, "处理交易事件失败：{error}"),
            Self::Consumption { error, .. } => write!(f, "消费交易事件结果失败：{error}"),
        }
    }
}

impl std::error::Error for TradingRunError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Source(error)
            | Self::Processing { error, .. }
            | Self::Consumption { error, .. } => Some(error),
        }
    }
}

/// 按应用顺序交付输入；同一时刻的回报和行情保持原始先后关系。
pub trait TradingEventPort {
    fn next_event(&mut self) -> Result<Option<TradingEvent>>;
    /// Confirm this exact market input and its cursor against the original ordered source.
    fn verify_market_input(&self, _: &MarketBar) -> Result<()> {
        Err(error("TRADING_SOURCE_EVIDENCE_UNAVAILABLE"))
    }
    /// Position the same durable event source after its exact committed prefix.
    fn resume_after(&mut self, _: &MarketSourcePosition) -> Result<()> {
        Err(error("TRADING_SOURCE_RESTORE_UNAVAILABLE"))
    }
}

/// 阻断本拍的委托后，原在途回报和下一拍因子仍按序推进。
pub enum InstrumentProposal {
    Intents(Vec<OrderIntent>),
    Blocked(&'static str),
    Cancel(&'static str),
}

/// 策略端口：只读取已绑定因子与只读账户快照，产出规范化下单意图。
/// 实现不得自行发单或改动持久化状态；风控、准入与派单由执行端口负责。
pub trait StrategyPort {
    /// 单标的托管回调只在执行端成功入账后关联清仓成交，不把原始回报交给策略作者。
    fn instrument_callback(&self) -> Option<&callback::InstrumentCallback<'_>> {
        None
    }

    fn portfolio_callback(&self) -> Option<&PortfolioCallback<'_>> {
        None
    }

    /// `instrument` 是本次决策所针对的标的：策略只能看到该标的的因子值。
    /// 跨标的信息只能通过横截面因子进入表达式，不得靠一次调用同时为多只标的决策。
    fn decide(
        &self,
        instrument: &OnlyInstrumentId,
        factors: &[NamedFactor],
        account: &ReadonlyAccountState,
    ) -> Result<Vec<OrderIntent>>;

    /// 可从同一经济前缀读取本标的在途委托，普通策略可以忽略此读取。
    fn decide_with_orders(
        &self,
        instrument: &OnlyInstrumentId,
        factors: &[NamedFactor],
        account: &ReadonlyAccountState,
        _: &dyn Fn() -> Result<Vec<onlyalpha_strategy::callback::OpenOrder>>,
    ) -> Result<Vec<OrderIntent>> {
        self.decide(instrument, factors, account)
    }

    /// 只有可以继续观察的业务阻断返回 Blocked。回调和执行故障仍然向上传递。
    fn propose(
        &self,
        instrument: &OnlyInstrumentId,
        factors: &[NamedFactor],
        account: &ReadonlyAccountState,
        orders: &dyn Fn() -> Result<Vec<onlyalpha_strategy::callback::OpenOrder>>,
    ) -> Result<InstrumentProposal> {
        self.decide_with_orders(instrument, factors, account, orders)
            .map(InstrumentProposal::Intents)
    }
}

/// 执行端口：持有账户、风控、准入、券商回报与持久化事实。
/// 同一份意图重复提交时按事实身份幂等，不得产生第二笔外部成交。
pub trait ExecutionPort {
    fn account(&self, at: &OnlyTimestamp) -> Result<ReadonlyAccountState>;
    /// A known unavailable account blocks a decision at this input while observations continue.
    fn strategy_account(&self, at: &OnlyTimestamp) -> Result<Option<ReadonlyAccountState>> {
        self.account(at).map(Some)
    }
    fn instrument_open_orders(
        &self,
        _: &OnlyTimestamp,
        _: &OnlyInstrumentId,
    ) -> Result<Vec<onlyalpha_strategy::callback::OpenOrder>> {
        Err(error("TRADING_ORDER_VIEW_UNAVAILABLE"))
    }
    fn portfolio_book(&self, _: &OnlyTimestamp) -> Result<PortfolioBook> {
        Err(error("TRADING_PORTFOLIO_BOOK_UNAVAILABLE"))
    }
    fn value_portfolio_market(&mut self, _: &MarketBar) -> Result<Vec<Value>> {
        Err(error("TRADING_PORTFOLIO_VALUATION_UNAVAILABLE"))
    }
    fn prior_admission_facts(&mut self) -> Vec<Value> {
        Vec::new()
    }
    /// 报错时原命令可能已经持久准入或派发，调用方须按原身份核对结果。
    fn submit(&mut self, intent: &OrderIntent, at: &OnlyTimestamp) -> Result<Submission>;

    fn cancel_open(
        &mut self,
        _: &onlyalpha_strategy::callback::OpenOrder,
        _: &'static str,
        _: &OnlyTimestamp,
    ) -> Result<()> {
        Err(error("TRADING_CANCEL_UNAVAILABLE"))
    }
    fn submit_verified(&mut self, input: VerifiedOrderIntent<'_>) -> Result<Submission> {
        if input.portfolio.is_some() {
            return Err(error("TRADING_PORTFOLIO_ADMISSION_UNSUPPORTED"));
        }
        self.submit(input.intent, input.at)
    }
    /// Read the original dispatch status from the owning gateway. `false` means still pending.
    fn dispatch_completed(&mut self, _: &onlyalpha_broker::DispatchObservation) -> Result<bool> {
        Err(error("TRADING_DISPATCH_COMPLETION_UNSUPPORTED"))
    }
    fn requires_durable_input(&self) -> bool {
        false
    }
    fn begin_input(&mut self, _: VerifiedMarketInput<'_>) -> Result<()> {
        Err(error("TRADING_INPUT_STORE_UNAVAILABLE"))
    }
    fn complete_input(&mut self, _: CompletedMarketInput<'_>) -> Result<()> {
        Err(error("TRADING_INPUT_STORE_UNAVAILABLE"))
    }
    /// 由执行方核对范围、关联、重复与冲突；观察成功本身不证明成交。
    fn observe_venue(&mut self, fact: &onlyalpha_broker::Fact) -> Result<()>;
}

/// An intent produced by the engine while processing the original market input.
pub struct VerifiedOrderIntent<'a> {
    intent: &'a OrderIntent,
    at: &'a OnlyTimestamp,
    portfolio: Option<&'a PortfolioIntent>,
}

impl<'a> VerifiedOrderIntent<'a> {
    pub fn intent(&self) -> &'a OrderIntent {
        self.intent
    }

    pub fn at(&self) -> &'a OnlyTimestamp {
        self.at
    }

    pub fn portfolio(&self) -> Option<&'a PortfolioIntent> {
        self.portfolio
    }
}

/// A market source position verified by the durable trading task before it opens an input.
pub struct VerifiedMarketInput<'a> {
    source: &'a MarketSourcePosition,
    previous: &'a TradingCheckpointPosition,
    portfolio: Option<PortfolioInputEvidence>,
}

/// The engine's position and checkpoint after the original input was consumed.
pub struct CompletedMarketInput<'a> {
    source: &'a MarketSourcePosition,
    position: &'a TradingCheckpointPosition,
    checkpoint: &'a Value,
}

impl<'a> CompletedMarketInput<'a> {
    pub fn source(&self) -> &'a MarketSourcePosition {
        self.source
    }

    pub fn position(&self) -> &'a TradingCheckpointPosition {
        self.position
    }

    pub fn checkpoint(&self) -> &'a Value {
        self.checkpoint
    }
}

impl<'a> VerifiedMarketInput<'a> {
    pub fn source(&self) -> &'a MarketSourcePosition {
        self.source
    }

    pub fn previous(&self) -> &'a TradingCheckpointPosition {
        self.previous
    }

    pub fn portfolio(&self) -> Option<&PortfolioInputEvidence> {
        self.portfolio.as_ref()
    }
}

pub enum Submission {
    Completed(Vec<Value>),
    Pending {
        original: onlyalpha_broker::DispatchObservation,
        facts: Vec<Value>,
    },
}

/// 策略在一个标的上的确定性产出。
#[derive(Clone, Debug)]
pub struct StrategyDecision {
    instrument: OnlyInstrumentId,
    intent: OrderIntent,
    portfolio: Option<PortfolioIntent>,
}

impl PartialEq for StrategyDecision {
    fn eq(&self, other: &Self) -> bool {
        self.instrument == other.instrument
            && self.intent == other.intent
            && self
                .portfolio
                .as_ref()
                .map(PortfolioIntent::decision_membership)
                == other
                    .portfolio
                    .as_ref()
                    .map(PortfolioIntent::decision_membership)
    }
}
impl Eq for StrategyDecision {}

impl StrategyDecision {
    pub fn instrument(&self) -> &OnlyInstrumentId {
        &self.instrument
    }

    pub fn intent(&self) -> &OrderIntent {
        &self.intent
    }

    pub fn portfolio(&self) -> Option<&PortfolioIntent> {
        self.portfolio.as_ref()
    }
}

#[derive(Clone, Debug)]
pub struct PortfolioObservation {
    pub membership: Option<VerifiedMembership>,
    /// None means evidence could not establish which instruments can be released.
    pub retained: Option<Vec<OnlyInstrumentId>>,
    pub decision_block: Option<String>,
}

/// 一个事件的处理结果：与声明标的对齐的因子矩阵、策略意图和执行端口回报的已应用事实。
#[derive(Clone, Debug)]
pub struct BarOutcome {
    timestamp: OnlyTimestamp,
    values: Vec<Vec<Cell>>,
    intents: Vec<StrategyDecision>,
    facts: Vec<Value>,
    decision_block: Option<&'static str>,
    portfolio: Option<Box<PortfolioObservation>>,
}

impl BarOutcome {
    pub fn timestamp(&self) -> &OnlyTimestamp {
        &self.timestamp
    }

    /// 因子矩阵按 `[标的][因子]` 索引，标的顺序与引擎声明一致。
    pub fn values(&self) -> &[Vec<Cell>] {
        &self.values
    }

    pub fn intents(&self) -> &[StrategyDecision] {
        &self.intents
    }

    pub fn facts(&self) -> &[Value] {
        &self.facts
    }

    pub fn decision_block(&self) -> Option<&'static str> {
        self.decision_block
    }

    pub fn portfolio(&self) -> Option<&PortfolioObservation> {
        self.portfolio.as_deref()
    }
}

/// 统一事件主循环。引擎只负责因子求值、事件顺序与策略调用编排；
/// 不含模式字段，也不决定任何市场、券商或存储实现。
#[cfg_attr(test, derive(Clone))]
#[derive(Debug)]
pub struct TradingEngine {
    instruments: Vec<OnlyInstrumentId>,
    factors: Vec<BoundFactor>,
    factor_group: Option<String>,
    timestamp: Option<OnlyTimestamp>,
    events: u64,
    submission_failed: bool,
    pending: Option<PendingBar>,
    recovery_only: bool,
    portfolio: Option<(String, TradingUniverse)>,
}

#[derive(Clone, Debug)]
struct PreparedBar {
    bar: MarketBar,
    factors: Vec<BoundFactor>,
    outcome: BarOutcome,
    next_intent: usize,
    cancellation: Option<(Box<onlyalpha_strategy::callback::OpenOrder>, &'static str)>,
}

#[derive(Clone, Debug)]
struct PendingBar {
    prepared: PreparedBar,
    original: onlyalpha_broker::DispatchObservation,
}

impl TradingEngine {
    pub fn new(instruments: Vec<OnlyInstrumentId>, factors: Vec<NamedFactorExpr>) -> Result<Self> {
        if factors.is_empty() && !instruments.is_empty() {
            return Err(error("TRADING_NO_FACTORS"));
        }
        Self::with_factors(instruments, factors)
    }

    fn with_factors(
        mut instruments: Vec<OnlyInstrumentId>,
        mut factors: Vec<NamedFactorExpr>,
    ) -> Result<Self> {
        if instruments.is_empty() {
            return Err(error("TRADING_NO_INSTRUMENTS"));
        }
        instruments.sort_by_key(|instrument| instrument.to_string());
        if instruments.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(error("TRADING_DUPLICATE_INSTRUMENT"));
        }
        let factor_group = order_factor_group(&mut factors)?;
        let mut seen = BTreeSet::new();
        let mut bound = Vec::with_capacity(factors.len());
        for factor in factors {
            if !seen.insert(factor.name.clone()) {
                return Err(error("TRADING_FACTOR_NAME"));
            }
            let executor = FactorExecutor::new(&factor.expr, instruments.len())?;
            bound.push(BoundFactor {
                name: factor.name,
                expr: factor.expr,
                executor,
            });
        }
        Ok(Self {
            instruments,
            factors: bound,
            factor_group,
            timestamp: None,
            events: 0,
            submission_failed: false,
            pending: None,
            recovery_only: false,
            portfolio: None,
        })
    }

    pub(super) fn bind_portfolio<S: StrategyPort + ?Sized>(
        mut self,
        strategy: &S,
        configuration: &crate::RunConfiguration,
        expected: Option<&str>,
    ) -> Result<Self> {
        let callback = strategy.portfolio_callback();
        if callback.map(PortfolioCallback::fingerprint) != expected {
            return Err(error("TRADING_PORTFOLIO_BINDING"));
        }
        if let Some(callback) = callback {
            callback.validate_axis(&self.instruments)?;
            callback.validate_configuration(configuration)?;
            let supplied = callback.factors();
            if self.factors.len() != supplied.len()
                || self.factors.iter().any(|factor| {
                    !supplied.iter().any(|expr| {
                        expr.name() == factor.name
                            && expr.expr().fingerprint() == factor.expr.fingerprint()
                    })
                })
            {
                return Err(error("CALLBACK_FACTOR_BINDING"));
            }
            self.portfolio = Some((callback.fingerprint().into(), callback.universe().clone()));
        }
        Ok(self)
    }

    pub fn instruments(&self) -> &[OnlyInstrumentId] {
        &self.instruments
    }

    pub fn factor_names(&self) -> Vec<&str> {
        self.factors
            .iter()
            .map(|factor| factor.name.as_str())
            .collect()
    }

    pub fn events(&self) -> u64 {
        self.events
    }

    pub fn timestamp(&self) -> Option<&OnlyTimestamp> {
        self.timestamp.as_ref()
    }

    pub fn handle_event<S, E>(
        &mut self,
        event: &TradingEvent,
        strategy: &S,
        execution: &mut E,
    ) -> Result<EventOutcome>
    where
        S: StrategyPort + ?Sized,
        E: ExecutionPort + ?Sized,
    {
        if execution.requires_durable_input() && matches!(event, TradingEvent::Market(_)) {
            return Err(error("TRADING_DURABLE_TASK_REQUIRED"));
        }
        self.process(event, Some(strategy), execution)
    }

    fn process<S: StrategyPort + ?Sized, E: ExecutionPort + ?Sized>(
        &mut self,
        event: &TradingEvent,
        strategy: Option<&S>,
        execution: &mut E,
    ) -> Result<EventOutcome> {
        if self.pending.is_some() {
            return Err(error("TRADING_INPUT_BACKPRESSURE"));
        }
        match event {
            TradingEvent::Market(bar) => self.advance_input(bar, strategy, execution),
            TradingEvent::Venue(fact) => {
                execution.observe_venue(fact)?;
                if let Some(callback) = strategy.and_then(|s| s.instrument_callback()) {
                    callback.observe_applied_venue(fact)?;
                }
                Ok(EventOutcome::VenueObserved)
            }
        }
    }

    fn advance<S: StrategyPort + ?Sized, E: ExecutionPort + ?Sized>(
        &mut self,
        bar: &MarketBar,
        strategy: Option<&S>,
        execution: &mut E,
    ) -> Result<BarOutcome> {
        match self.advance_input(bar, strategy, execution)? {
            EventOutcome::Market(outcome) => Ok(outcome),
            _ => Err(error("TRADING_SYNCHRONOUS_MARKET_REQUIRED")),
        }
    }

    fn advance_input<S, E>(
        &mut self,
        bar: &MarketBar,
        strategy: Option<&S>,
        execution: &mut E,
    ) -> Result<EventOutcome>
    where
        S: StrategyPort + ?Sized,
        E: ExecutionPort + ?Sized,
    {
        self.validate_bar(bar)?;
        let resolved = self
            .portfolio
            .as_ref()
            .map(|(_, universe)| universe.resolve(bar.timestamp()))
            .transpose()?
            .flatten();
        let durable = execution.requires_durable_input();
        let portfolio = self.portfolio.is_some();
        if durable && portfolio {
            self.begin_input(bar, resolved.as_ref(), execution)?;
        }
        let prepared = match self.prepare_bar(bar, resolved, strategy, execution) {
            Ok(prepared) => prepared,
            Err(failure) => {
                self.recovery_only |= durable && portfolio;
                self.submission_failed |= portfolio;
                return Err(failure);
            }
        };
        if durable && !portfolio {
            self.begin_input(bar, None, execution)?;
        }
        self.submit_bar(prepared, execution)
    }

    fn begin_input<E: ExecutionPort + ?Sized>(
        &mut self,
        bar: &MarketBar,
        resolved: Option<&VerifiedMembership>,
        execution: &mut E,
    ) -> Result<()> {
        let result =
            bar.source_position()
                .ok_or_else(|| error("TRADING_SOURCE_POSITION_REQUIRED"))
                .and_then(|source| {
                    execution.begin_input(VerifiedMarketInput {
                        source,
                        previous: &self.checkpoint_position(),
                        portfolio: self.portfolio.as_ref().map(|(binding, _)| {
                            PortfolioInputEvidence {
                                binding: binding.clone(),
                                at: bar.timestamp().clone(),
                                membership: resolved.map(|cut| cut.proof_fingerprint().into()),
                            }
                        }),
                    })
                });
        if result.is_err() {
            self.recovery_only = true;
        }
        result
    }

    fn validate_bar(&self, bar: &MarketBar) -> Result<()> {
        if self.submission_failed || self.recovery_only {
            return Err(error("TRADING_SUBMISSION_RECOVERY_REQUIRED"));
        }
        if bar.instruments() != self.instruments {
            return Err(error("TRADING_SCHEMA_MISMATCH"));
        }
        if self
            .timestamp
            .as_ref()
            .is_some_and(|last| last >= bar.timestamp())
        {
            return Err(error("TRADING_EVENT_ORDER"));
        }
        Ok(())
    }

    fn prepare_bar<S, E>(
        &self,
        bar: &MarketBar,
        resolved: Option<VerifiedMembership>,
        strategy: Option<&S>,
        execution: &mut E,
    ) -> Result<PreparedBar>
    where
        S: StrategyPort + ?Sized,
        E: ExecutionPort + ?Sized,
    {
        let membership = resolved.as_ref().map(|cut| {
            self.instruments
                .iter()
                .map(|id| cut.members().contains(id))
                .collect::<Vec<_>>()
        });
        if let (Some(mask), Some(cut)) = (&membership, &resolved)
            && mask.iter().filter(|chosen| **chosen).count() != cut.members().len()
        {
            return Err(error("TRADING_PORTFOLIO_AXIS"));
        }

        let membership_available = self.portfolio.is_none() || resolved.is_some();
        let mut factors = self.factors.clone();
        let mut values = vec![Vec::with_capacity(self.factors.len()); self.instruments.len()];
        for factor in &mut factors {
            let column =
                factor
                    .executor
                    .step(bar.cohort(), membership.as_deref(), membership_available)?;
            for (row, cell) in values.iter_mut().zip(column) {
                row.push(cell);
            }
        }

        let mut intents = Vec::new();
        let mut cancellation = None;
        let mut decision_block = None;
        let mut portfolio = None;
        let mut facts = execution.prior_admission_facts();
        if let Some((binding, universe)) = &self.portfolio {
            let callback = strategy.and_then(|strategy| strategy.portfolio_callback());
            if strategy.is_some()
                && callback.map(PortfolioCallback::fingerprint) != Some(binding.as_str())
            {
                return Err(error("TRADING_PORTFOLIO_BINDING"));
            }
            let book = execution.value_portfolio_market(bar).and_then(|valuation| {
                facts.extend(valuation);
                execution.portfolio_book(bar.timestamp())
            });
            let mut observation = PortfolioObservation {
                membership: resolved,
                retained: None,
                decision_block: (!membership_available)
                    .then(|| "TRADING_PORTFOLIO_MEMBERSHIP_UNKNOWN".into()),
            };
            match book {
                Ok(book) if book.account().timestamp() == bar.timestamp() => {
                    if let Some(cut) = &observation.membership {
                        observation.retained = Some(retained_instruments(
                            cut.members(),
                            book.account().positions(),
                            book.open_orders(),
                        ));
                        if let Some(callback) = callback {
                            let named = values
                                .iter()
                                .map(|row| self.named_values(row))
                                .collect::<Result<Vec<_>>>()?;
                            for intent in callback.decisions(
                                bar,
                                cut,
                                &book,
                                &named,
                                usize::try_from(self.events)
                                    .unwrap_or(usize::MAX)
                                    .saturating_add(1),
                            )? {
                                let proof = PortfolioIntent::new(
                                    intent.clone(),
                                    universe.clone(),
                                    bar.timestamp(),
                                    cut,
                                    binding,
                                    callback.admission_timing(),
                                );
                                intents.push(StrategyDecision {
                                    instrument: intent.instrument().clone(),
                                    intent,
                                    portfolio: Some(proof),
                                });
                            }
                        }
                    }
                }
                Ok(_) => observation.decision_block = Some("TRADING_PORTFOLIO_BOOK_TIME".into()),
                Err(fault) => observation.decision_block = Some(fault.to_string()),
            }
            portfolio = Some(observation);
        } else if let Some(strategy) = strategy {
            if strategy.portfolio_callback().is_some() {
                return Err(error("TRADING_PORTFOLIO_BINDING"));
            }
            if let Some(account) = execution.strategy_account(bar.timestamp())? {
                for (index, instrument) in self.instruments.iter().enumerate() {
                    let bindings = self.named_values(&values[index])?;
                    let orders = || execution.instrument_open_orders(bar.timestamp(), instrument);
                    let decisions = match strategy
                        .propose(instrument, &bindings, &account, &orders)?
                    {
                        InstrumentProposal::Intents(decisions) => decisions,
                        InstrumentProposal::Cancel(reason) => {
                            let orders = orders()?;
                            let [order] = orders.as_slice() else {
                                return Err(error("TRADING_CANCEL_OPEN_ORDER"));
                            };
                            if self.instruments.len() != 1 || order.instrument != *instrument ||
                                    !matches!(order.status, onlyalpha_strategy::callback::OpenOrderStatus::Known(
                                        onlyalpha_domain::enums::OnlyOrderStatus::Accepted | onlyalpha_domain::enums::OnlyOrderStatus::PartiallyFilled)) {
                                    return Err(error("TRADING_CANCEL_OPEN_ORDER"));
                                }
                            cancellation = Some((Box::new(order.clone()), reason));
                            continue;
                        }
                        InstrumentProposal::Blocked(reason) => {
                            decision_block = Some(reason);
                            continue;
                        }
                    };
                    for intent in decisions {
                        if intent.instrument() != instrument {
                            return Err(error("TRADING_INTENT_INSTRUMENT_MISMATCH"));
                        }
                        intents.push(StrategyDecision {
                            instrument: instrument.clone(),
                            intent,
                            portfolio: None,
                        });
                    }
                }
            } else {
                decision_block = Some("TRADING_STRATEGY_ACCOUNT_UNAVAILABLE");
            }
        }
        Ok(PreparedBar {
            bar: bar.clone(),
            factors,
            outcome: BarOutcome {
                timestamp: bar.timestamp().clone(),
                values,
                intents,
                facts,
                decision_block,
                portfolio: portfolio.map(Box::new),
            },
            next_intent: 0,
            cancellation,
        })
    }

    fn submit_bar<E: ExecutionPort + ?Sized>(
        &mut self,
        mut prepared: PreparedBar,
        execution: &mut E,
    ) -> Result<EventOutcome> {
        if let Some((order, reason)) = prepared.cancellation.take()
            && let Err(failure) = execution.cancel_open(&order, reason, prepared.bar.timestamp())
        {
            self.submission_failed = true;
            self.recovery_only |= execution.requires_durable_input();
            return Err(failure);
        }
        while let Some(decision) = prepared.outcome.intents.get(prepared.next_intent) {
            match execution.submit_verified(VerifiedOrderIntent {
                intent: decision.intent(),
                at: prepared.bar.timestamp(),
                portfolio: decision.portfolio(),
            }) {
                Ok(Submission::Completed(facts)) => prepared.outcome.facts.extend(facts),
                Ok(Submission::Pending { original, facts }) => {
                    prepared.outcome.facts.extend(facts);
                    prepared.next_intent += 1;
                    self.pending = Some(PendingBar {
                        prepared,
                        original: original.clone(),
                    });
                    return Ok(EventOutcome::DispatchPending(original));
                }
                Err(failure) => {
                    self.submission_failed = true;
                    self.recovery_only |= execution.requires_durable_input();
                    return Err(failure);
                }
            }
            prepared.next_intent += 1;
        }
        self.factors = prepared.factors;
        self.timestamp = Some(prepared.bar.timestamp().clone());
        self.events += 1;
        Ok(EventOutcome::Market(prepared.outcome))
    }

    fn named_values(&self, cells: &[Cell]) -> Result<Vec<NamedFactor>> {
        self.factors
            .iter()
            .zip(cells)
            .map(|(factor, cell)| {
                let value = cell.as_ref().map(domain_decimal).transpose()?;
                NamedFactor::new(&factor.name, value).map_err(boundary)
            })
            .collect()
    }

    /// Re-read the original dispatch and run only its suspended market input. The caller
    /// delivers this control signal independently of the ordered Market/Venue event stream.
    pub fn resume_dispatch<E: ExecutionPort + ?Sized>(
        &mut self,
        original: &onlyalpha_broker::DispatchObservation,
        execution: &mut E,
    ) -> Result<Option<(TradingEvent, EventOutcome)>> {
        if execution.requires_durable_input() {
            return Err(error("TRADING_DURABLE_TASK_REQUIRED"));
        }
        self.resume_pending(original, execution)
    }

    fn resume_pending<E: ExecutionPort + ?Sized>(
        &mut self,
        original: &onlyalpha_broker::DispatchObservation,
        execution: &mut E,
    ) -> Result<Option<(TradingEvent, EventOutcome)>> {
        let Some(pending) = &self.pending else {
            return Ok(None);
        };
        if pending.original.command() != original.command()
            || pending.original.record() != original.record()
            || pending.original.binding() != original.binding()
        {
            return Err(error("TRADING_DISPATCH_COMPLETION_RELATION"));
        }
        let event = TradingEvent::Market(pending.prepared.bar.clone());
        match execution.dispatch_completed(&pending.original) {
            Ok(false) => {
                return Ok(Some((
                    event,
                    EventOutcome::DispatchPending(original.clone()),
                )));
            }
            Ok(true) => (),
            Err(failure) => {
                self.pending = None;
                self.submission_failed = true;
                self.recovery_only |= execution.requires_durable_input();
                return Err(failure);
            }
        }
        let prepared = self
            .pending
            .take()
            .expect("matching pending dispatch")
            .prepared;
        Ok(Some((event, self.submit_bar(prepared, execution)?)))
    }

    pub fn run<P, S, E>(
        &mut self,
        source: &mut P,
        strategy: &S,
        execution: &mut E,
        consume: impl FnMut(&TradingEvent, EventOutcome) -> Result<()>,
    ) -> std::result::Result<TradingRunState, TradingRunError>
    where
        P: TradingEventPort + ?Sized,
        S: StrategyPort + ?Sized,
        E: ExecutionPort + ?Sized,
    {
        if execution.requires_durable_input() {
            return Err(TradingRunError::Source(error(
                "TRADING_DURABLE_TASK_REQUIRED",
            )));
        }
        self.drive(
            |_, _| source.next_event().map_err(TradingRunError::Source),
            strategy,
            execution,
            0,
            consume,
        )
    }

    fn drive<S, E>(
        &mut self,
        mut next: impl FnMut(
            &Self,
            &mut E,
        ) -> std::result::Result<Option<TradingEvent>, TradingRunError>,
        strategy: &S,
        execution: &mut E,
        warmup: u64,
        mut consume: impl FnMut(&TradingEvent, EventOutcome) -> Result<()>,
    ) -> std::result::Result<TradingRunState, TradingRunError>
    where
        S: StrategyPort + ?Sized,
        E: ExecutionPort + ?Sized,
    {
        if self.recovery_only {
            return Ok(TradingRunState::RecoveryRequired);
        }
        if let Some(pending) = &self.pending {
            let original = pending.original.clone();
            let current = TradingEvent::Market(pending.prepared.bar.clone());
            if let Some((event, outcome)) =
                self.resume_pending(&original, execution).map_err(|error| {
                    TradingRunError::Processing {
                        event: Box::new(current),
                        error,
                    }
                })?
            {
                if let EventOutcome::DispatchPending(original) = outcome {
                    return Ok(TradingRunState::DispatchPending(original));
                }
                self.consume_outcome(event, outcome, execution, &mut consume)?;
            }
        }
        loop {
            let event = match next(self, execution) {
                Ok(Some(event)) => event,
                Ok(None) => return Ok(TradingRunState::Drained),
                Err(failure) => {
                    self.recovery_only |= execution.requires_durable_input();
                    return Err(failure);
                }
            };
            let result = self.process(
                &event,
                (self.events() >= warmup).then_some(strategy),
                execution,
            );
            let outcome = match result {
                Ok(outcome) => outcome,
                Err(error) => {
                    self.recovery_only |= execution.requires_durable_input();
                    return Err(TradingRunError::Processing {
                        event: Box::new(event),
                        error,
                    });
                }
            };
            if let EventOutcome::DispatchPending(original) = outcome {
                return Ok(TradingRunState::DispatchPending(original));
            }
            self.consume_outcome(event, outcome, execution, &mut consume)?;
        }
    }

    fn consume_outcome<E: ExecutionPort + ?Sized>(
        &mut self,
        event: TradingEvent,
        outcome: EventOutcome,
        execution: &mut E,
        consume: &mut impl FnMut(&TradingEvent, EventOutcome) -> Result<()>,
    ) -> std::result::Result<(), TradingRunError> {
        let durable = execution.requires_durable_input();
        if let Err(error) = consume(&event, outcome) {
            self.recovery_only |= durable;
            return Err(TradingRunError::Consumption {
                event: Box::new(event),
                error,
            });
        }
        if durable && let TradingEvent::Market(bar) = &event {
            let mut seal = || {
                let source = bar
                    .source_position()
                    .ok_or_else(|| error("TRADING_SOURCE_POSITION_REQUIRED"))?;
                execution.complete_input(CompletedMarketInput {
                    source,
                    position: &self.checkpoint_position(),
                    checkpoint: &self.checkpoint()?,
                })
            };
            if let Err(error) = seal() {
                self.recovery_only = true;
                return Err(TradingRunError::Consumption {
                    event: Box::new(event),
                    error,
                });
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "../tests/support/bar.rs"]
mod bar_support;
#[cfg(test)]
#[path = "../tests/support/memory_run.rs"]
mod memory_run;

#[cfg(test)]
#[path = "tests/trading_tests.rs"]
mod tests;
