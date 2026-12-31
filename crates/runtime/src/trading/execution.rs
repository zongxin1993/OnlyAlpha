//! 交易任务的经济状态与场所接线。账户、准入及成交应用均由同一个经济 owner 承担。
use super::{
    ExecutionPort, MarketBar, Result, backtest::MemoryBacktestVenue, boundary, error,
    perpetual_owner::PerpetualSessionOwner,
};
use crate::durability::TradingBinding;
use onlyalpha_broker::{
    ApplicationReceipt, Broker, BrokerCommand, CommandState, Fact, Journal, JournalPrefix,
    ObservedFact, Operation, RuntimeReader, Scope, TradingPort,
};
use onlyalpha_domain::{
    execution::OnlyCancelOrderRequest,
    strategy::{OrderIntent, ReadonlyAccountState},
    time::OnlyTimestamp,
};
use serde_json::Value;
use std::{borrow::Cow, collections::VecDeque};

pub struct Admission {
    pub facts: Vec<Value>,
    pub command: Option<BrokerCommand>,
}

use super::portfolio::{
    PortfolioAdmission, PortfolioAdmissionTiming, PortfolioBook, PortfolioInputEvidence,
    PortfolioIntent,
};

pub trait EconomicOwner {
    fn prepare_market(&mut self, _: &MarketBar) -> Result<()> {
        Ok(())
    }

    fn portfolio_binding(&self) -> Option<&str> {
        None
    }

    fn portfolio_book(&self, _: &OnlyTimestamp) -> Result<PortfolioBook> {
        Err(error("TRADING_PORTFOLIO_BOOK_UNAVAILABLE"))
    }

    /// Advance positions' valuation from the full scoped market observation before the strategy reads its book.
    fn value_portfolio_market(&mut self, _: &MarketBar) -> Result<Vec<Value>> {
        Err(error("TRADING_PORTFOLIO_VALUATION_UNAVAILABLE"))
    }

    fn admit_portfolio(&mut self, _: &OrderIntent, _: &PortfolioAdmission) -> Result<Admission> {
        Err(error("TRADING_PORTFOLIO_ADMISSION_UNSUPPORTED"))
    }

    fn scope(&self) -> &Scope;
    fn account(&self, at: &OnlyTimestamp) -> Result<ReadonlyAccountState>;
    fn strategy_account(&self, at: &OnlyTimestamp) -> Result<Option<ReadonlyAccountState>> {
        self.account(at).map(Some)
    }
    fn instrument_open_orders(
        &self,
        _: &OnlyTimestamp,
        _: &onlyalpha_domain::identifiers::OnlyInstrumentId,
    ) -> Result<Vec<onlyalpha_strategy::callback::OpenOrder>> {
        Err(error("TRADING_ORDER_VIEW_UNAVAILABLE"))
    }
    /// 交付有限回测的参考价或资金费原件。分钟参考价移交所有权，冻结切片内的原件可借用。
    fn apply_finite_reference(
        &mut self,
        _: Cow<'_, Value>,
        _: &onlyalpha_broker::MemoryBroker,
        _: u64,
        _: Option<(&Value, &onlyalpha_broker::source::SourceHistory)>,
    ) -> Result<()> {
        Err(error("TRADING_REFERENCE_UNSUPPORTED"))
    }
    fn set_funding_pending(&mut self, _: bool) {}
    /// 先完成风控与准入，普通拒绝返回原事实和空命令；持续交易须在持久提交后返回命令。
    fn admit(&mut self, intent: &OrderIntent, at: &OnlyTimestamp) -> Result<Admission>;

    fn cancel_open(
        &mut self,
        _: &onlyalpha_strategy::callback::OpenOrder,
        _: &'static str,
        _: &OnlyTimestamp,
    ) -> Result<BrokerCommand> {
        Err(error("TRADING_CANCEL_UNAVAILABLE"))
    }
    /// 按原回报身份和正文核对重复、应用并保存经济事实；结果未知时返回错误供对账。
    fn apply_venue(&mut self, fact: &Fact) -> Result<()>;

    fn apply_original_venue(&mut self, observed: &ObservedFact) -> Result<()> {
        self.apply_venue(observed.fact())
    }

    fn apply_finite_venue(
        &mut self,
        fact: &Fact,
        _: &onlyalpha_broker::MemoryBroker,
        _visible_ns: i64,
    ) -> Result<()> {
        self.apply_venue(fact)
    }
}

pub trait FiniteEconomicOwner: EconomicOwner + onlyalpha_broker::FiniteRuntimeReader {
    fn configuration(&self) -> &crate::RunConfiguration;

    /// Apply this original cash-spot market occurrence after its visible Broker prefix.
    fn apply_frozen_spot_market(
        &mut self,
        _: &onlyalpha_broker::MemoryBroker,
        _: &std::sync::Arc<super::spot_owner::SpotMarketCut>,
        _: usize,
        _: &MarketBar,
    ) -> Result<()> {
        Err(error("TRADING_FROZEN_SPOT_VALUATION_UNSUPPORTED"))
    }

    /// Expose the current applied prefix and its frozen input pin at the original
    /// finite venue handoff. Owners without application-order evidence return None.
    fn finite_application_inputs(&self) -> Option<(&str, &[std::sync::Arc<crate::AppliedEvent>])> {
        None
    }

    /// Return the venue source fingerprint and the frozen market input fingerprint.
    fn frozen_venue_binding(&self) -> Option<(&str, &str)> {
        None
    }
}

pub trait DurableEconomicOwner: EconomicOwner + RuntimeReader {
    fn binding(&self) -> &TradingBinding;

    fn confirmed_fact_position(&self) -> Result<crate::durability::RuntimeFactPosition> {
        Err(error("TRADING_RUNTIME_PREFIX_UNAVAILABLE"))
    }

    /// Snapshot the owning committed, projected facts at the time of the send eligibility read.
    fn confirmed_recovery_facts(&self) -> Result<crate::durability::RecoveryFacts> {
        Err(error("TRADING_RUNTIME_PREFIX_UNAVAILABLE"))
    }

    /// Read the input marker committed with this exact admission transaction and payload.
    fn confirmed_admission_input(
        &self,
        _transaction: &str,
        _payload_fingerprint: &str,
    ) -> Result<Option<LiveInputStart>> {
        Err(error("TRADING_INPUT_STORE_UNAVAILABLE"))
    }

    /// Compare the current committed fact head and open input under the send authority's
    /// ordering. This operation must not read durable history, block, or await.
    fn matches_dispatch_cut(
        &self,
        _facts: &crate::durability::RuntimeFactPosition,
        _input: Option<&LiveInputStart>,
    ) -> Result<bool> {
        Err(error("TRADING_RUNTIME_PREFIX_UNAVAILABLE"))
    }

    /// Read the same durable input/admission state that this owner uses for writes.
    fn live_input_state(&self) -> Result<LiveInputState> {
        Err(error("TRADING_INPUT_STORE_UNAVAILABLE"))
    }
    /// Confirm the exact open marker. Subsequent admissions must bind to that marker.
    fn begin_live_input(&mut self, _: &LiveInputStart) -> Result<()> {
        Err(error("TRADING_INPUT_STORE_UNAVAILABLE"))
    }
    fn seal_live_input(&mut self, _: &LiveInputSeal) -> Result<()> {
        Err(error("TRADING_INPUT_STORE_UNAVAILABLE"))
    }
}

pub enum LiveInputState {
    Empty,
    Open(LiveInputStart),
    Sealed(LiveInputSeal),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveInputStart {
    pub binding: String,
    pub source: super::MarketSourcePosition,
    pub previous: super::TradingCheckpointPosition,
    pub facts_before: crate::durability::RuntimeFactPosition,
    pub portfolio: Option<PortfolioInputEvidence>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveInputSeal {
    pub start: LiveInputStart,
    pub position: super::TradingCheckpointPosition,
    pub checkpoint: Value,
    pub checkpoint_sha256: String,
    pub broker_prefix: onlyalpha_broker::JournalPrefix,
    pub facts_after: crate::durability::RuntimeFactPosition,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObservationState {
    Pending,
    Acknowledged,
}

impl ObservationState {
    pub fn from_broker(broker: &Broker, fact: &Fact) -> Result<Option<Self>> {
        if !broker.has_observed(fact).map_err(boundary)? {
            return Ok(None);
        }
        match broker
            .pending()
            .iter()
            .position(|pending| pending.identity() == fact.identity())
        {
            Some(0) => Ok(Some(Self::Pending)),
            Some(_) => Err(error("TRADING_VENUE_OUT_OF_ORDER")),
            None => Ok(Some(Self::Acknowledged)),
        }
    }
}

pub trait VenueFacts<O> {
    fn scope(&self) -> &Scope;
    /// 核对场所观察及完整正文；只有原应用回执已经过协议确认才返回 Acknowledged。
    fn stage(&mut self, fact: &Fact) -> Result<ObservationState>;
    fn acknowledge(&mut self, owner: &O, fact: &Fact) -> Result<()>;

    /// Resolve the first confirmed journal occurrence when the economic owner consumes original observations.
    fn original_observation(&self, _: &Fact) -> Result<Option<ObservedFact>> {
        Ok(None)
    }

    /// The original journal and the venue clock at which the observation is visible.
    fn finite_broker(&self) -> Option<(&onlyalpha_broker::MemoryBroker, i64)> {
        None
    }

    /// Retain the unacknowledged fact for a later attempt after its original evidence advances.
    fn defer_reconciling_fact(&mut self, _: &Fact) -> Result<bool> {
        Ok(false)
    }
}

fn apply_observation<O: EconomicOwner, V: VenueFacts<O>>(
    owner: &mut O,
    venue: &V,
    fact: &Fact,
) -> Result<()> {
    if let Some((broker, visible_ns)) = venue.finite_broker() {
        return owner.apply_finite_venue(fact, broker, visible_ns);
    }
    if let Some(observed) = venue.original_observation(fact)? {
        if observed.fact() != fact {
            return Err(error("TRADING_VENUE_PROVENANCE"));
        }
        return owner.apply_original_venue(&observed);
    }
    owner.apply_venue(fact)
}

pub trait VirtualVenue<O>: VenueFacts<O> {
    /// 以截面定位原闭合行情并推进模拟时钟和场所，保留该输入产生的有序回报。
    fn prepare_market(&mut self, market: &MarketBar) -> Result<()>;
    fn prepare_market_with_owner(&mut self, _: &mut O, market: &MarketBar) -> Result<()> {
        self.prepare_market(market)
    }
    /// Called after the same market occurrence's venue facts have been processed.
    fn close_market_prefix(&mut self, _: &mut O, _: &MarketBar) -> Result<()> {
        Ok(())
    }
    /// Advance one earlier reference/clock frame without matching a BAR.
    fn advance_reference(&mut self, _: &mut O, _: Option<&MarketBar>) -> Result<bool> {
        Ok(false)
    }
    /// Apply reference effects that require the current venue-observation drain.
    fn settle_reference(&mut self, _: &mut O) -> Result<()> {
        Ok(())
    }
    fn pending_venue(&mut self) -> Result<Option<Fact>>;
    /// 有限场所按冻结的结束时点释放延迟回报；实时场所维持最后记录的时钟。
    fn finish_market_input(&mut self) -> Result<()> {
        Ok(())
    }
    /// Read the exact committed journal head for a durable simulated input.
    fn broker_input_prefix(&mut self) -> Result<onlyalpha_broker::JournalPrefix> {
        Err(error("TRADING_BROKER_PREFIX_UNAVAILABLE"))
    }
    fn broker_observation_suffix(
        &mut self,
        expected: &JournalPrefix,
    ) -> Result<Vec<(Fact, ApplicationReceipt)>> {
        if self.broker_input_prefix()? != *expected {
            return Err(error("TRADING_BROKER_PREFIX_MISMATCH"));
        }
        Ok(Vec::new())
    }
    fn dispatch_simulated(&mut self, owner: &O, command: &BrokerCommand) -> Result<CommandState>;
}

pub trait BacktestVenue<O>: VirtualVenue<O> {
    fn verify_inputs(
        &self,
        configuration: &crate::RunConfiguration,
        panel: &crate::ResearchPanel,
    ) -> Result<()>;

    /// Return the checked venue source fingerprint and the frozen market input fingerprint.
    fn frozen_venue_binding(&self) -> Option<(&str, &str)> {
        None
    }
}

pub trait AuthorizedLiveGateway<O>: VenueFacts<O> {
    /// 宿主在派发边界核验此原命令的正式人工授权、当前准入和持久化证明，未知结果按原命令对账。
    fn dispatch_authorized(&mut self, owner: &O, command: &BrokerCommand) -> Result<LiveDispatch>;
    fn dispatch_completed(
        &mut self,
        _: &O,
        _: &onlyalpha_broker::DispatchObservation,
    ) -> Result<bool> {
        Err(error("TRADING_DISPATCH_COMPLETION_UNSUPPORTED"))
    }

    fn requires_durable_input(&self) -> bool {
        false
    }

    fn seal_input_prefix(&mut self, _: &O) -> Result<onlyalpha_broker::JournalPrefix> {
        Err(error("TRADING_BROKER_PREFIX_UNAVAILABLE"))
    }

    fn verify_input_prefix(
        &mut self,
        _: &O,
        _: Option<&onlyalpha_broker::JournalPrefix>,
    ) -> Result<()> {
        Err(error("TRADING_BROKER_PREFIX_UNAVAILABLE"))
    }

    fn broker_observation_suffix(
        &mut self,
        owner: &O,
        expected: &JournalPrefix,
    ) -> Result<Vec<(Fact, ApplicationReceipt)>> {
        self.verify_input_prefix(owner, Some(expected))?;
        Ok(Vec::new())
    }
}

pub enum LiveDispatch {
    Immediate(CommandState),
    Pending(onlyalpha_broker::DispatchObservation),
}

fn submit<O: EconomicOwner, V>(
    owner: &mut O,
    venue: &mut V,
    intent: &OrderIntent,
    at: &OnlyTimestamp,
    portfolio: Option<&PortfolioIntent>,
    dispatch: impl FnOnce(&mut V, &O, &BrokerCommand) -> Result<LiveDispatch>,
) -> Result<super::Submission> {
    let admission = if let Some(proof) = portfolio {
        if owner.portfolio_binding() != Some(proof.binding()) || proof.intent() != intent {
            return Err(error("TRADING_PORTFOLIO_BINDING"));
        }
        let rejected = |reason: &str, admission_membership: Option<&str>| {
            super::Submission::Completed(vec![serde_json::json!({
                "kind": "PORTFOLIO_ADMISSION_REJECTED",
                "reason": reason,
                "decision": intent.reason_code(),
                "decision_at_ns": proof.decision_at().unix_nanos().to_string(),
                "decision_membership": proof.decision_membership(),
                "admission_at_ns": at.unix_nanos().to_string(),
                "admission_membership": admission_membership,
            })])
        };
        let book = match owner.portfolio_book(at) {
            Ok(book) => book,
            Err(fault) => return Ok(rejected(&fault.to_string(), None)),
        };
        let (evidence, admitted) = proof.assess_admission(at, &book)?;
        if !admitted {
            return Ok(rejected(
                "TRADING_PORTFOLIO_NEW_RISK_OR_EXPOSURE_UNPROVEN",
                evidence.admission_membership.as_deref(),
            ));
        }
        owner.admit_portfolio(intent, &evidence)?
    } else {
        if owner.portfolio_binding().is_some() {
            return Err(error("TRADING_PORTFOLIO_EVIDENCE_REQUIRED"));
        }
        owner.admit(intent, at)?
    };
    if let Some(command) = admission.command {
        if command.scope() != owner.scope() || command.operation() != Operation::Submit {
            return Err(error("TRADING_ADMISSION_COMMAND"));
        }
        match dispatch(venue, owner, &command)? {
            LiveDispatch::Pending(original) => {
                if original.command() != &command || original.binding().is_none() {
                    return Err(error("TRADING_DISPATCH_COMPLETION_RELATION"));
                }
                return Ok(super::Submission::Pending {
                    original,
                    facts: admission.facts,
                });
            }
            LiveDispatch::Immediate(CommandState::Known | CommandState::Resolved) => (),
            LiveDispatch::Immediate(CommandState::Unknown | CommandState::Reconciling) => {
                return Err(error(&format!(
                    "TRADING_DISPATCH_RECONCILE:{}",
                    command.id()
                )));
            }
            LiveDispatch::Immediate(CommandState::Durable) => {
                return Err(error("TRADING_DISPATCH_INCOMPLETE"));
            }
        }
    }
    Ok(super::Submission::Completed(admission.facts))
}

fn observe<O: EconomicOwner, V: VenueFacts<O>>(
    owner: &mut O,
    venue: &mut V,
    fact: &Fact,
    apply: impl FnOnce(&mut O, &V, &Fact) -> Result<()>,
) -> Result<()> {
    if &fact.scope() != owner.scope() {
        return Err(error("TRADING_VENUE_SCOPE"));
    }
    if venue.stage(fact)? == ObservationState::Acknowledged {
        return Ok(());
    }
    if let Err(failure) = apply(owner, venue, fact) {
        if matches!(
            failure.0.as_str(),
            "EXECUTION_SPOT_RECONCILING"
                | "EXECUTION_PERPETUAL_RECONCILING"
                | "BROKER_TERMINAL_PREFIX_UNPROVEN"
                | "BROKER_TERMINAL_PREFIX_MISMATCH"
                | "BROKER_FACT_CONFLICT"
        ) && venue.defer_reconciling_fact(fact)?
        {
            return Ok(());
        }
        return Err(failure);
    }
    venue.acknowledge(owner, fact)
}

type DurableOwner<O> = for<'a> fn(&'a mut O) -> &'a mut (dyn DurableEconomicOwner + 'a);

fn as_durable_owner<O: DurableEconomicOwner>(owner: &mut O) -> &mut dyn DurableEconomicOwner {
    owner
}

pub struct VirtualExecution<O, V> {
    owner: O,
    venue: V,
    durable_owner: Option<DurableOwner<O>>,
    open_input: Option<LiveInputStart>,
    deferred_portfolio: VecDeque<PortfolioIntent>,
    deferred_facts: Vec<Value>,
    deferred_failed: bool,
}

impl<O: EconomicOwner, V: VirtualVenue<O>> VirtualExecution<O, V> {
    pub fn new(owner: O, venue: V) -> Result<Self> {
        if owner.scope() != venue.scope()
            || !matches!(
                owner.scope().record()["runtime_kind"].as_str(),
                Some("BACKTEST" | "SIM")
            )
        {
            return Err(error("TRADING_VENUE_SCOPE"));
        }
        Ok(Self {
            owner,
            venue,
            durable_owner: None,
            open_input: None,
            deferred_portfolio: VecDeque::new(),
            deferred_facts: Vec::new(),
            deferred_failed: false,
        })
    }

    pub fn owner(&self) -> &O {
        &self.owner
    }
    pub(super) fn observe_with(
        &mut self,
        fact: &Fact,
        apply: impl FnOnce(&mut O, &V, &Fact) -> Result<()>,
    ) -> Result<()> {
        observe(&mut self.owner, &mut self.venue, fact, apply)
    }
    pub(super) fn owner_mut(&mut self) -> &mut O {
        &mut self.owner
    }
    pub fn scope(&self) -> &Scope {
        self.owner.scope()
    }
    pub(super) fn venue_mut(&mut self) -> &mut V {
        &mut self.venue
    }
    pub(super) fn venue(&self) -> &V {
        &self.venue
    }
    pub fn prepare_market(&mut self, market: &MarketBar) -> Result<()> {
        self.venue
            .prepare_market_with_owner(&mut self.owner, market)?;
        self.owner.prepare_market(market)
    }
    pub(super) fn close_market_prefix(&mut self, market: &MarketBar) -> Result<()> {
        self.venue.close_market_prefix(&mut self.owner, market)
    }
    pub(super) fn advance_reference(&mut self, before: Option<&MarketBar>) -> Result<bool> {
        self.venue.advance_reference(&mut self.owner, before)
    }
    pub(super) fn settle_reference(&mut self) -> Result<()> {
        self.venue.settle_reference(&mut self.owner)
    }
    pub fn pending_venue(&mut self) -> Result<Option<Fact>> {
        self.venue.pending_venue()
    }

    fn submit_portfolio_at(
        &mut self,
        proof: &PortfolioIntent,
        at: &OnlyTimestamp,
    ) -> Result<super::Submission> {
        submit(
            &mut self.owner,
            &mut self.venue,
            proof.intent(),
            at,
            Some(proof),
            |venue, owner, command| {
                venue
                    .dispatch_simulated(owner, command)
                    .map(LiveDispatch::Immediate)
            },
        )
    }

    /// 准入一条已到期的原意图。调用者应先处理此前已到的场所观察。
    pub(super) fn admit_next_deferred(&mut self, market: &MarketBar) -> Result<bool> {
        if self.deferred_failed {
            return Err(error("TRADING_SUBMISSION_RECOVERY_REQUIRED"));
        }
        let Some(next) = self.deferred_portfolio.front() else {
            return Ok(false);
        };
        if market.timestamp() <= next.decision_at() {
            return Err(error("TRADING_PORTFOLIO_ADMISSION_TIME"));
        }
        // After calling admit no blind retry is safe, even if the venue result is unknown.
        let proof = self
            .deferred_portfolio
            .pop_front()
            .expect("pending portfolio decision");
        self.deferred_failed = true;
        let super::Submission::Completed(facts) =
            self.submit_portfolio_at(&proof, market.timestamp())?
        else {
            return Err(error("TRADING_PORTFOLIO_VIRTUAL_DISPATCH"));
        };
        self.deferred_facts.extend(facts);
        self.deferred_failed = false;
        Ok(true)
    }

    pub(super) fn verify_deferred_drained(&self) -> Result<()> {
        if self.deferred_failed || !self.deferred_portfolio.is_empty() {
            return Err(error("TRADING_PORTFOLIO_ADMISSION_TIME_UNREACHED"));
        }
        Ok(())
    }

    pub fn into_parts(self) -> (O, V) {
        (self.owner, self.venue)
    }
}

impl VirtualExecution<PerpetualSessionOwner, MemoryBacktestVenue<'_>> {
    pub(super) fn request_cancel(
        &mut self,
        request: &OnlyCancelOrderRequest,
    ) -> Result<CommandState> {
        let at = self.venue.command_time()?;
        let command = self.owner.cancel_command(request, &at)?;
        self.venue.dispatch_simulated(&self.owner, &command)
    }
}

impl<O: DurableEconomicOwner, V: VirtualVenue<O>> VirtualExecution<O, V> {
    pub fn binding(&self) -> &TradingBinding {
        self.owner.binding()
    }

    pub(super) fn recover_sim_portfolio_input(&mut self) -> Result<Option<LiveInputSeal>> {
        self.durable_owner = Some(as_durable_owner::<O>);
        if self.open_input.is_some()
            || self.deferred_failed
            || !self.deferred_portfolio.is_empty()
            || !self.deferred_facts.is_empty()
        {
            return Err(error("TRADING_SUBMISSION_RECOVERY_REQUIRED"));
        }
        recover_durable_input(&self.owner, |_, expected, _| {
            if let Some(expected) = expected {
                return self.venue.broker_observation_suffix(expected);
            }
            if self.venue.broker_input_prefix()?.sequence() != 0 {
                return Err(error("TRADING_BROKER_PREFIX_MISMATCH"));
            }
            Ok(Vec::new())
        })
    }
}

impl<O: EconomicOwner, V: VirtualVenue<O>> ExecutionPort for VirtualExecution<O, V> {
    fn account(&self, at: &OnlyTimestamp) -> Result<ReadonlyAccountState> {
        self.owner.account(at)
    }
    fn strategy_account(&self, at: &OnlyTimestamp) -> Result<Option<ReadonlyAccountState>> {
        self.owner.strategy_account(at)
    }

    fn instrument_open_orders(
        &self,
        at: &OnlyTimestamp,
        instrument: &onlyalpha_domain::identifiers::OnlyInstrumentId,
    ) -> Result<Vec<onlyalpha_strategy::callback::OpenOrder>> {
        self.owner.instrument_open_orders(at, instrument)
    }

    fn portfolio_book(&self, at: &OnlyTimestamp) -> Result<PortfolioBook> {
        self.owner.portfolio_book(at)
    }

    fn value_portfolio_market(&mut self, bar: &MarketBar) -> Result<Vec<Value>> {
        self.owner.value_portfolio_market(bar)
    }

    fn submit_verified(
        &mut self,
        input: super::VerifiedOrderIntent<'_>,
    ) -> Result<super::Submission> {
        if self.requires_durable_input()
            && let Some(proof) = input.portfolio()
            && !self
                .open_input
                .as_ref()
                .and_then(|start| start.portfolio.as_ref())
                .is_some_and(|at| {
                    at.binding == proof.binding()
                        && &at.at == input.at()
                        && at.membership.as_deref() == Some(proof.decision_membership())
                })
        {
            return Err(error("TRADING_ADMISSION_INPUT_MISMATCH"));
        }
        match input.portfolio() {
            Some(proof)
                if proof.admission_timing() == PortfolioAdmissionTiming::NextObservation =>
            {
                if self
                    .deferred_portfolio
                    .iter()
                    .any(|pending| pending.intent().instrument() == proof.intent().instrument())
                {
                    return Ok(super::Submission::Completed(vec![serde_json::json!({
                        "kind": "PORTFOLIO_ADMISSION_REJECTED",
                        "reason": "TRADING_PORTFOLIO_ADMISSION_ALREADY_PENDING",
                        "decision": proof.intent().reason_code(),
                    })]));
                }
                self.deferred_portfolio.push_back(proof.clone());
                Ok(super::Submission::Completed(vec![serde_json::json!({
                    "kind": "PORTFOLIO_ADMISSION_DEFERRED",
                    "decision": proof.intent().reason_code(),
                    "decision_membership": proof.decision_membership(),
                })]))
            }
            Some(proof) => self.submit_portfolio_at(proof, input.at()),
            None => self.submit(input.intent(), input.at()),
        }
    }

    fn cancel_open(
        &mut self,
        order: &onlyalpha_strategy::callback::OpenOrder,
        reason: &'static str,
        at: &OnlyTimestamp,
    ) -> Result<()> {
        let command = self.owner.cancel_open(order, reason, at)?;
        if command.scope() != self.owner.scope() || command.operation() != Operation::Cancel {
            return Err(error("TRADING_CANCEL_SCOPE"));
        }
        match self.venue.dispatch_simulated(&self.owner, &command)? {
            CommandState::Known | CommandState::Resolved => Ok(()),
            _ => Err(error("TRADING_CANCEL_UNRESOLVED")),
        }
    }

    fn prior_admission_facts(&mut self) -> Vec<Value> {
        std::mem::take(&mut self.deferred_facts)
    }

    fn submit(&mut self, intent: &OrderIntent, at: &OnlyTimestamp) -> Result<super::Submission> {
        submit(
            &mut self.owner,
            &mut self.venue,
            intent,
            at,
            None,
            |venue, owner, command| {
                venue
                    .dispatch_simulated(owner, command)
                    .map(LiveDispatch::Immediate)
            },
        )
    }
    fn requires_durable_input(&self) -> bool {
        self.durable_owner.is_some()
    }

    fn begin_input(&mut self, input: super::VerifiedMarketInput<'_>) -> Result<()> {
        let owner = self
            .durable_owner
            .ok_or_else(|| error("TRADING_DURABLE_TASK_REQUIRED"))?;
        begin_durable_input(owner(&mut self.owner), &mut self.open_input, input)
    }

    fn complete_input(&mut self, input: super::CompletedMarketInput<'_>) -> Result<()> {
        let owner = self
            .durable_owner
            .ok_or_else(|| error("TRADING_DURABLE_TASK_REQUIRED"))?;
        complete_durable_input(owner(&mut self.owner), &mut self.open_input, input, |_| {
            self.venue.broker_input_prefix()
        })
    }

    fn observe_venue(&mut self, fact: &Fact) -> Result<()> {
        self.observe_with(fact, apply_observation)
    }
}

pub struct LiveExecution<O, G> {
    owner: O,
    gateway: G,
    open_input: Option<LiveInputStart>,
}

pub struct LiveBrokerReader<'a, O> {
    owner: &'a O,
    open_input: Option<&'a LiveInputStart>,
}

impl<O: DurableEconomicOwner> RuntimeReader for LiveBrokerReader<'_, O> {
    fn ready_intent(
        &self,
        command: &BrokerCommand,
    ) -> std::result::Result<onlyalpha_broker::ReadyIntent, onlyalpha_broker::Error> {
        self.owner.ready_intent(command)
    }

    fn application_receipt(
        &self,
        fact: &Fact,
    ) -> std::result::Result<Option<onlyalpha_broker::ApplicationReceipt>, onlyalpha_broker::Error>
    {
        self.owner.application_receipt(fact)
    }

    fn order_view(
        &self,
        command: &BrokerCommand,
    ) -> std::result::Result<Option<onlyalpha_broker::OrderView>, onlyalpha_broker::Error> {
        self.owner.order_view(command)
    }
}

pub struct PreparedLiveDispatch<'a, O> {
    owner: &'a O,
    original: onlyalpha_broker::DispatchObservation,
    ready: onlyalpha_broker::ReadyIntent,
    facts: crate::durability::RuntimeFactPosition,
    opened: Option<&'a LiveInputStart>,
}

impl<O: DurableEconomicOwner> PreparedLiveDispatch<'_, O> {
    pub fn confirm(
        self,
        actual: &onlyalpha_broker::DispatchObservation,
    ) -> std::result::Result<onlyalpha_broker::ReadyIntent, onlyalpha_broker::Error> {
        if *actual != self.original {
            return Err(onlyalpha_broker::Error::new(
                "TRADING_READY_COMMAND_MISMATCH",
            ));
        }
        let matches = self
            .owner
            .matches_dispatch_cut(&self.facts, self.opened)
            .map_err(|error| onlyalpha_broker::Error::new(&error.to_string()))?;
        if !matches {
            return Err(onlyalpha_broker::Error::new(if self.opened.is_some() {
                "TRADING_INPUT_START_NOT_OBSERVABLE"
            } else {
                "TRADING_RUNTIME_PREFIX_MISMATCH"
            }));
        }
        Ok(self.ready)
    }
}

impl<'a, O: DurableEconomicOwner> LiveBrokerReader<'a, O> {
    pub fn prepare_external_dispatch(
        &self,
        original: &onlyalpha_broker::DispatchObservation,
    ) -> std::result::Result<PreparedLiveDispatch<'a, O>, onlyalpha_broker::Error> {
        let missing = || onlyalpha_broker::Error::new("TRADING_INPUT_START_NOT_OBSERVABLE");
        let opened = if original.command().operation() == Operation::Submit {
            let opened = self.open_input.ok_or_else(missing)?;
            if !matches!(self.owner.live_input_state().map_err(|_| missing())?, LiveInputState::Open(actual) if actual == *opened)
            {
                return Err(missing());
            }
            Some(opened)
        } else {
            None
        };
        let facts = self
            .owner
            .confirmed_recovery_facts()
            .map_err(|err| onlyalpha_broker::Error::new(&err.to_string()))?;
        if facts.binding().fingerprint() != self.owner.binding().fingerprint()
            || original.command().scope() != self.owner.scope()
        {
            return Err(onlyalpha_broker::Error::new(
                "TRADING_RUNTIME_PREFIX_MISMATCH",
            ));
        }
        let revision = opened.map_or(0, |input| input.facts_before.sequence);
        let ready = facts
            .ready_broker_intent(original.command(), revision)
            .map_err(|err| onlyalpha_broker::Error::new(&err.to_string()))?;
        if let Some(opened) = opened {
            let relation_error =
                || onlyalpha_broker::Error::new("TRADING_ADMISSION_INPUT_MISMATCH");
            if facts.position_at(revision).map_err(|_| relation_error())? != opened.facts_before {
                return Err(relation_error());
            }
            let record = ready.record();
            let actual = self
                .owner
                .confirmed_admission_input(
                    record["transaction"].as_str().ok_or_else(relation_error)?,
                    record["payload_hash"].as_str().ok_or_else(relation_error)?,
                )
                .map_err(|_| relation_error())?;
            if actual.as_ref() != Some(opened) {
                return Err(relation_error());
            }
        }
        Ok(PreparedLiveDispatch {
            owner: self.owner,
            original: original.clone(),
            facts: facts
                .confirmed_position()
                .map_err(|error| onlyalpha_broker::Error::new(&error.to_string()))?,
            ready,
            opened,
        })
    }
}

impl<O: DurableEconomicOwner, G: AuthorizedLiveGateway<O>> LiveExecution<O, G> {
    pub fn new(owner: O, gateway: G) -> Result<Self> {
        if owner.scope() != gateway.scope() || owner.scope().record()["runtime_kind"] != "LIVE" {
            return Err(error("TRADING_VENUE_SCOPE"));
        }
        Ok(Self {
            owner,
            gateway,
            open_input: None,
        })
    }

    pub fn owner(&self) -> &O {
        &self.owner
    }
    pub fn scope(&self) -> &Scope {
        self.owner.scope()
    }
    pub fn binding(&self) -> &TradingBinding {
        self.owner.binding()
    }
    pub fn into_parts(self) -> (O, G) {
        (self.owner, self.gateway)
    }

    pub fn verified_gateway_parts(&mut self) -> (LiveBrokerReader<'_, O>, &mut G) {
        (
            LiveBrokerReader {
                owner: &self.owner,
                open_input: self.open_input.as_ref(),
            },
            &mut self.gateway,
        )
    }

    pub(super) fn recover_input(&mut self) -> Result<Option<LiveInputSeal>> {
        if !self.gateway.requires_durable_input() {
            return Ok(None);
        }
        recover_durable_input(&self.owner, |owner, expected, portfolio| {
            if portfolio && let Some(expected) = expected {
                return self.gateway.broker_observation_suffix(owner, expected);
            }
            self.gateway.verify_input_prefix(owner, expected)?;
            Ok(Vec::new())
        })
    }

    fn submit_intent(
        &mut self,
        intent: &OrderIntent,
        at: &OnlyTimestamp,
        portfolio: Option<&PortfolioIntent>,
    ) -> Result<super::Submission> {
        if self.requires_durable_input() && self.open_input.is_none() {
            return Err(error("TRADING_INPUT_STORE_UNAVAILABLE"));
        }
        if let Some(proof) = portfolio
            && !self
                .open_input
                .as_ref()
                .and_then(|start| start.portfolio.as_ref())
                .is_some_and(|input| {
                    input.binding == proof.binding()
                        && &input.at == at
                        && input.membership.as_deref() == Some(proof.decision_membership())
                })
        {
            return Err(error("TRADING_ADMISSION_INPUT_MISMATCH"));
        }
        submit(
            &mut self.owner,
            &mut self.gateway,
            intent,
            at,
            portfolio,
            |gateway, owner, command| {
                let ready = owner.ready_intent(command).map_err(boundary)?;
                if ready.record()["command"] != command.record() {
                    return Err(error("TRADING_READY_COMMAND_MISMATCH"));
                }
                gateway.dispatch_authorized(owner, command)
            },
        )
    }
}

impl<O: DurableEconomicOwner, G: AuthorizedLiveGateway<O>> ExecutionPort for LiveExecution<O, G> {
    fn account(&self, at: &OnlyTimestamp) -> Result<ReadonlyAccountState> {
        self.owner.account(at)
    }
    fn strategy_account(&self, at: &OnlyTimestamp) -> Result<Option<ReadonlyAccountState>> {
        self.owner.strategy_account(at)
    }

    fn portfolio_book(&self, at: &OnlyTimestamp) -> Result<PortfolioBook> {
        self.owner.portfolio_book(at)
    }

    fn value_portfolio_market(&mut self, bar: &MarketBar) -> Result<Vec<Value>> {
        self.owner.value_portfolio_market(bar)
    }

    fn submit(&mut self, intent: &OrderIntent, at: &OnlyTimestamp) -> Result<super::Submission> {
        if self.requires_durable_input() {
            return Err(error("TRADING_DURABLE_TASK_REQUIRED"));
        }
        self.submit_intent(intent, at, None)
    }

    fn submit_verified(
        &mut self,
        input: super::VerifiedOrderIntent<'_>,
    ) -> Result<super::Submission> {
        self.submit_intent(input.intent(), input.at(), input.portfolio())
    }
    fn dispatch_completed(
        &mut self,
        original: &onlyalpha_broker::DispatchObservation,
    ) -> Result<bool> {
        self.gateway.dispatch_completed(&self.owner, original)
    }

    fn requires_durable_input(&self) -> bool {
        self.gateway.requires_durable_input()
    }

    fn begin_input(&mut self, input: super::VerifiedMarketInput<'_>) -> Result<()> {
        begin_durable_input(&mut self.owner, &mut self.open_input, input)
    }

    fn complete_input(&mut self, input: super::CompletedMarketInput<'_>) -> Result<()> {
        complete_durable_input(&mut self.owner, &mut self.open_input, input, |owner| {
            self.gateway.seal_input_prefix(owner)
        })
    }
    fn observe_venue(&mut self, fact: &Fact) -> Result<()> {
        observe(&mut self.owner, &mut self.gateway, fact, apply_observation)
    }
}

fn recover_durable_input<O: DurableEconomicOwner + ?Sized>(
    owner: &O,
    verify_broker: impl FnOnce(
        &O,
        Option<&JournalPrefix>,
        bool,
    ) -> Result<Vec<(Fact, ApplicationReceipt)>>,
) -> Result<Option<LiveInputSeal>> {
    match owner.live_input_state()? {
        LiveInputState::Empty => {
            let facts = owner.confirmed_fact_position()?;
            if facts.binding != owner.binding().fingerprint() || facts.sequence != 0 {
                return Err(error("TRADING_RUNTIME_PREFIX_MISMATCH"));
            }
            verify_broker(owner, None, false)?;
            Ok(None)
        }
        LiveInputState::Open(_) => Err(error("TRADING_SUBMISSION_RECOVERY_REQUIRED")),
        LiveInputState::Sealed(seal) => {
            let portfolio = seal.start.portfolio.is_some();
            let actual = owner.confirmed_fact_position()?;
            if seal.start.binding != owner.binding().fingerprint()
                || seal
                    .start
                    .portfolio
                    .as_ref()
                    .map(|proof| proof.binding.as_str())
                    != owner.binding().portfolio()
                || (!portfolio && actual != seal.facts_after)
                || seal.facts_after.binding != seal.start.facts_before.binding
                || seal.facts_after.sequence < seal.start.facts_before.sequence
                || seal.start.previous.events.checked_add(1) != Some(seal.position.events)
                || onlyalpha_execution::digest(&onlyalpha_json::compact_bytes(&seal.checkpoint))
                    != seal.checkpoint_sha256
                || !portfolio_checkpoint_matches(&seal.start, &seal.position, &seal.checkpoint)
            {
                return Err(error("TRADING_INPUT_SEAL_RELATION"));
            }
            let suffix = verify_broker(owner, Some(&seal.broker_prefix), portfolio)?;
            if portfolio {
                verify_portfolio_observations(owner, &seal.facts_after, &actual, &suffix)?;
            }
            Ok(Some(seal))
        }
    }
}

fn verify_portfolio_observations(
    owner: &(impl DurableEconomicOwner + ?Sized),
    before: &crate::durability::RuntimeFactPosition,
    after: &crate::durability::RuntimeFactPosition,
    suffix: &[(Fact, ApplicationReceipt)],
) -> Result<()> {
    let failed = || error("TRADING_VENUE_SUFFIX_RELATION");
    let mut economic = Vec::new();
    for (fact, receipt) in suffix {
        let current = owner
            .application_receipt(fact)
            .map_err(boundary)?
            .ok_or_else(failed)?;
        if !current.matches(fact)
            || current.transaction() != receipt.transaction()
            || current.payload_fingerprint() != receipt.payload_fingerprint()
        {
            return Err(failed());
        }
        let record = fact.record();
        match record["kind"].as_str() {
            Some("CONNECTION" | "ACCOUNT" | "POSITION" | "BALANCES") => (),
            Some("ACCEPTED" | "TRADE" | "CANCELLED" | "REJECTED" | "EXPIRED") => {
                economic.push((record, receipt))
            }
            _ => return Err(failed()),
        }
    }
    if before == after && economic.is_empty() {
        return Ok(());
    }
    let facts = owner.confirmed_recovery_facts()?;
    if facts.position_at(before.sequence).map_err(boundary)? != *before
        || facts.confirmed_position().map_err(boundary)? != *after
    {
        return Err(failed());
    }
    let mut proved_through = before.sequence;
    for (fact, receipt) in economic {
        let original = facts
            .records()
            .iter()
            .find(|row| {
                let input = row.prepared();
                input.id() == receipt.transaction()
                    && input.payload_fingerprint() == receipt.payload_fingerprint()
            })
            .ok_or_else(failed)?
            .prepared();
        if !venue_transaction_matches(&fact, original.input()) {
            return Err(failed());
        }
        if original.sequence() > before.sequence {
            proved_through += 1;
            if original.sequence() != proved_through {
                return Err(failed());
            }
        }
    }
    (proved_through == after.sequence)
        .then_some(())
        .ok_or_else(failed)
}

fn venue_transaction_matches(fact: &Value, input: &Value) -> bool {
    if [
        "engine",
        "runtime",
        "account",
        "gateway",
        "generation",
        "runtime_kind",
    ]
    .iter()
    .any(|key| input[key] != fact["scope"][key])
        || input["payload"]["order"] != fact["payload"]["order"]
    {
        return false;
    }
    let payload = &input["payload"];
    let source = &fact["payload"];
    let native = input
        .get("broker_record")
        .or_else(|| payload["broker"].get("record"));
    if native.map_or_else(
        || input["time"] != fact["ts_event"],
        |original| original != fact,
    ) {
        return false;
    }
    match (fact["kind"].as_str(), input["op"].as_str()) {
        (Some("ACCEPTED"), Some("ACCEPT")) => {
            native.is_some() || payload["venue_order"] == source["venue"]
        }
        (Some("TRADE"), Some("FILL")) => {
            let fill = &source["fill"];
            native.is_some()
                || (payload["trade"] == fill["trade_id"]["value"]
                    && payload["venue_trade"] == fill["venue_trade_id"]["value"]
                    && payload["venue_order"] == fill["venue_order_id"]["value"]
                    && payload["quantity"] == fill["quantity"]["value"]
                    && payload["price"] == fill["price"]["value"])
        }
        (Some(kind @ ("CANCELLED" | "REJECTED" | "EXPIRED")), Some("TERMINAL")) => {
            native.is_some() || payload["outcome"] == kind
        }
        _ => false,
    }
}

fn begin_durable_input<O: DurableEconomicOwner + ?Sized>(
    owner: &mut O,
    open_input: &mut Option<LiveInputStart>,
    input: super::VerifiedMarketInput<'_>,
) -> Result<()> {
    let (source, previous) = (input.source(), input.previous());
    if open_input.is_some() {
        return Err(error("TRADING_SUBMISSION_RECOVERY_REQUIRED"));
    }
    if input.portfolio().map(|proof| proof.binding.as_str()) != owner.binding().portfolio() {
        return Err(error("TRADING_PORTFOLIO_BINDING"));
    }
    match owner.live_input_state()? {
        LiveInputState::Empty if previous.events == 0 => (),
        LiveInputState::Sealed(seal)
            if seal.start.binding == owner.binding().fingerprint()
                && seal.position == *previous
                && seal.start.source.stream() == source.stream()
                && seal.start.source.sequence() < source.sequence() => {}
        _ => return Err(error("TRADING_INPUT_START_RELATION")),
    }
    let start = LiveInputStart {
        binding: owner.binding().fingerprint().to_owned(),
        source: source.clone(),
        previous: previous.clone(),
        facts_before: owner.confirmed_fact_position()?,
        portfolio: input.portfolio().cloned(),
    };
    if start.facts_before.binding != start.binding {
        return Err(error("TRADING_RUNTIME_PREFIX_MISMATCH"));
    }
    owner.begin_live_input(&start)?;
    if !matches!(owner.live_input_state()?, LiveInputState::Open(actual) if actual == start) {
        return Err(error("TRADING_INPUT_START_NOT_OBSERVABLE"));
    }
    *open_input = Some(start);
    Ok(())
}

fn complete_durable_input<O: DurableEconomicOwner + ?Sized>(
    owner: &mut O,
    open_input: &mut Option<LiveInputStart>,
    input: super::CompletedMarketInput<'_>,
    broker_prefix: impl FnOnce(&O) -> Result<onlyalpha_broker::JournalPrefix>,
) -> Result<()> {
    let (source, position, checkpoint) = (input.source(), input.position(), input.checkpoint());
    let start = open_input
        .as_ref()
        .filter(|start| {
            start.source == *source && start.previous.events.checked_add(1) == Some(position.events)
        })
        .ok_or_else(|| error("TRADING_INPUT_SEAL_RELATION"))?;
    let seal = LiveInputSeal {
        start: start.clone(),
        position: position.clone(),
        checkpoint: checkpoint.clone(),
        checkpoint_sha256: onlyalpha_execution::digest(&onlyalpha_json::compact_bytes(checkpoint)),
        broker_prefix: broker_prefix(owner)?,
        facts_after: owner.confirmed_fact_position()?,
    };
    if seal.facts_after.binding != seal.start.binding
        || seal.facts_after.sequence < seal.start.facts_before.sequence
        || !portfolio_checkpoint_matches(&seal.start, &seal.position, &seal.checkpoint)
    {
        return Err(error("TRADING_RUNTIME_PREFIX_MISMATCH"));
    }
    owner.seal_live_input(&seal)?;
    if !matches!(owner.live_input_state()?, LiveInputState::Sealed(actual) if actual == seal) {
        return Err(error("TRADING_INPUT_SEAL_NOT_OBSERVABLE"));
    }
    *open_input = None;
    Ok(())
}

fn portfolio_checkpoint_matches(
    start: &LiveInputStart,
    position: &super::TradingCheckpointPosition,
    checkpoint: &Value,
) -> bool {
    match (&start.portfolio, checkpoint.get("portfolio")) {
        (None, None) => true,
        (Some(proof), Some(state)) => {
            position.timestamp.as_ref() == Some(&proof.at)
                && state["binding"] == proof.binding
                && state.get("last_membership") == Some(&serde_json::json!(proof.membership))
        }
        _ => false,
    }
}

/// 持续模拟场所的显式行情输入和发布游标，由持有原始行情与虚拟券商实例的适配器实现。
pub trait SimulatedTradingPort<J>: TradingPort {
    fn scope(&self) -> &Scope;
    fn prepare_market(&mut self, market: &MarketBar) -> Result<()>;
    fn publish(&mut self, broker: &mut Broker, journal: &mut J) -> Result<()>;
}

pub struct JournaledVirtualVenue<J, V> {
    journal: J,
    broker: Broker,
    venue: V,
}

impl<J: Journal, V: SimulatedTradingPort<J>> JournaledVirtualVenue<J, V> {
    pub fn new(journal: J, venue: V, capacity: usize) -> Result<Self> {
        if venue.scope().record()["runtime_kind"] != "SIM" {
            return Err(error("TRADING_VENUE_SCOPE"));
        }
        let broker =
            Broker::recover(venue.scope().clone(), &journal, capacity).map_err(boundary)?;
        Ok(Self {
            journal,
            broker,
            venue,
        })
    }

    /// 宿主用原协议与同一 Journal 记录连接健康、核对未知命令并恢复场所状态。
    pub fn parts_mut(&mut self) -> (&mut Broker, &mut J, &mut V) {
        (&mut self.broker, &mut self.journal, &mut self.venue)
    }
}

impl<O: DurableEconomicOwner, J: Journal, V: SimulatedTradingPort<J>> VenueFacts<O>
    for JournaledVirtualVenue<J, V>
{
    fn scope(&self) -> &Scope {
        self.venue.scope()
    }
    fn stage(&mut self, fact: &Fact) -> Result<ObservationState> {
        self.broker.refresh(&self.journal).map_err(boundary)?;
        if let Some(state) = ObservationState::from_broker(&self.broker, fact)? {
            return Ok(state);
        }
        if self.broker.pending().is_empty() {
            self.venue.publish(&mut self.broker, &mut self.journal)?;
            if let Some(state) = ObservationState::from_broker(&self.broker, fact)? {
                return Ok(state);
            }
        }
        Err(error("TRADING_VENUE_UNOBSERVED"))
    }
    fn acknowledge(&mut self, owner: &O, fact: &Fact) -> Result<()> {
        self.broker
            .acknowledge(&mut self.journal, owner, fact.identity())
            .map_err(boundary)
    }
}

impl<O: DurableEconomicOwner, J: Journal, V: SimulatedTradingPort<J>> VirtualVenue<O>
    for JournaledVirtualVenue<J, V>
{
    fn prepare_market(&mut self, market: &MarketBar) -> Result<()> {
        self.venue.prepare_market(market)
    }
    fn pending_venue(&mut self) -> Result<Option<Fact>> {
        self.broker.refresh(&self.journal).map_err(boundary)?;
        if self.broker.pending().is_empty() {
            self.venue.publish(&mut self.broker, &mut self.journal)?;
        }
        Ok(self.broker.pending().first().cloned())
    }
    fn broker_input_prefix(&mut self) -> Result<onlyalpha_broker::JournalPrefix> {
        self.broker
            .journal_prefix(&self.journal, None)
            .map_err(boundary)
    }

    fn broker_observation_suffix(
        &mut self,
        expected: &JournalPrefix,
    ) -> Result<Vec<(Fact, ApplicationReceipt)>> {
        self.broker
            .acknowledged_observation_suffix(&self.journal, expected)
            .map_err(boundary)
    }

    fn dispatch_simulated(&mut self, owner: &O, command: &BrokerCommand) -> Result<CommandState> {
        self.broker
            .dispatch(&mut self.journal, owner, &mut self.venue, command)
            .map_err(boundary)
    }
}

#[cfg(test)]
#[path = "../tests/journaled_virtual_venue.rs"]
mod tests;
