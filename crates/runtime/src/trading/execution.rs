//! 交易任务的经济状态与场所接线。账户、准入及成交应用均由同一个经济 owner 承担。
use super::{ExecutionPort, MarketBar, Result, boundary, error};
use crate::durability::TradingBinding;
use onlyalpha_broker::{
    Broker, BrokerCommand, CommandState, Fact, Journal, Operation, RuntimeReader, Scope,
    TradingPort,
};
use onlyalpha_domain::{
    strategy::{OrderIntent, ReadonlyAccountState},
    time::OnlyTimestamp,
};
use serde_json::Value;

pub struct Admission {
    pub facts: Vec<Value>,
    pub command: Option<BrokerCommand>,
}

pub trait EconomicOwner {
    fn scope(&self) -> &Scope;
    fn account(&self, at: &OnlyTimestamp) -> Result<ReadonlyAccountState>;
    /// 先完成风控与准入，普通拒绝返回原事实和空命令；持续交易须在持久提交后返回命令。
    fn admit(&mut self, intent: &OrderIntent, at: &OnlyTimestamp) -> Result<Admission>;
    /// 按原回报身份和正文核对重复、应用并保存经济事实；结果未知时返回错误供对账。
    fn apply_venue(&mut self, fact: &Fact) -> Result<()>;
}

pub trait FiniteEconomicOwner: EconomicOwner + onlyalpha_broker::FiniteRuntimeReader {
    fn configuration(&self) -> &crate::RunConfiguration;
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
}

pub trait VirtualVenue<O>: VenueFacts<O> {
    /// 以截面定位原闭合行情并推进模拟时钟和场所，保留该输入产生的有序回报。
    fn prepare_market(&mut self, market: &MarketBar) -> Result<()>;
    fn pending_venue(&mut self) -> Result<Option<Fact>>;
    /// 有限场所按冻结的结束时点释放延迟回报；实时场所维持最后记录的时钟。
    fn finish_market_input(&mut self) -> Result<()> {
        Ok(())
    }
    fn dispatch_simulated(&mut self, owner: &O, command: &BrokerCommand) -> Result<CommandState>;
}

pub trait BacktestVenue<O>: VirtualVenue<O> {
    fn verify_inputs(
        &self,
        configuration: &crate::RunConfiguration,
        panel: &crate::ResearchPanel,
    ) -> Result<()>;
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
    dispatch: impl FnOnce(&mut V, &O, &BrokerCommand) -> Result<LiveDispatch>,
) -> Result<super::Submission> {
    let admission = owner.admit(intent, at)?;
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
    apply(owner, venue, fact)?;
    venue.acknowledge(owner, fact)
}

pub struct VirtualExecution<O, V> {
    owner: O,
    venue: V,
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
        Ok(Self { owner, venue })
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
        self.venue.prepare_market(market)
    }
    pub fn pending_venue(&mut self) -> Result<Option<Fact>> {
        self.venue.pending_venue()
    }
    pub fn into_parts(self) -> (O, V) {
        (self.owner, self.venue)
    }
}

impl<O: DurableEconomicOwner, V> VirtualExecution<O, V> {
    pub fn binding(&self) -> &TradingBinding {
        self.owner.binding()
    }
}

impl<O: EconomicOwner, V: VirtualVenue<O>> ExecutionPort for VirtualExecution<O, V> {
    fn account(&self, at: &OnlyTimestamp) -> Result<ReadonlyAccountState> {
        self.owner.account(at)
    }
    fn submit(&mut self, intent: &OrderIntent, at: &OnlyTimestamp) -> Result<super::Submission> {
        submit(
            &mut self.owner,
            &mut self.venue,
            intent,
            at,
            |venue, owner, command| {
                venue
                    .dispatch_simulated(owner, command)
                    .map(LiveDispatch::Immediate)
            },
        )
    }
    fn observe_venue(&mut self, fact: &Fact) -> Result<()> {
        self.observe_with(fact, |owner, _, fact| owner.apply_venue(fact))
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
        match self.owner.live_input_state()? {
            LiveInputState::Empty => {
                let facts = self.owner.confirmed_fact_position()?;
                if facts.binding != self.owner.binding().fingerprint() || facts.sequence != 0 {
                    return Err(error("TRADING_RUNTIME_PREFIX_MISMATCH"));
                }
                self.gateway.verify_input_prefix(&self.owner, None)?;
                Ok(None)
            }
            LiveInputState::Open(_) => Err(error("TRADING_SUBMISSION_RECOVERY_REQUIRED")),
            LiveInputState::Sealed(seal) => {
                if seal.start.binding != self.owner.binding().fingerprint()
                    || self.owner.confirmed_fact_position()? != seal.facts_after
                    || seal.facts_after.binding != seal.start.facts_before.binding
                    || seal.facts_after.sequence < seal.start.facts_before.sequence
                    || seal.start.previous.events.checked_add(1) != Some(seal.position.events)
                    || onlyalpha_execution::digest(&onlyalpha_json::compact_bytes(&seal.checkpoint))
                        != seal.checkpoint_sha256
                {
                    return Err(error("TRADING_INPUT_SEAL_RELATION"));
                }
                self.gateway
                    .verify_input_prefix(&self.owner, Some(&seal.broker_prefix))?;
                Ok(Some(seal))
            }
        }
    }
    fn submit_intent(
        &mut self,
        intent: &OrderIntent,
        at: &OnlyTimestamp,
    ) -> Result<super::Submission> {
        if self.requires_durable_input() && self.open_input.is_none() {
            return Err(error("TRADING_INPUT_STORE_UNAVAILABLE"));
        }
        submit(
            &mut self.owner,
            &mut self.gateway,
            intent,
            at,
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
    fn submit(&mut self, intent: &OrderIntent, at: &OnlyTimestamp) -> Result<super::Submission> {
        if self.requires_durable_input() {
            return Err(error("TRADING_DURABLE_TASK_REQUIRED"));
        }
        self.submit_intent(intent, at)
    }

    fn submit_verified(
        &mut self,
        input: super::VerifiedOrderIntent<'_>,
    ) -> Result<super::Submission> {
        self.submit_intent(input.intent(), input.at())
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
        let (source, previous) = (input.source(), input.previous());
        if self.open_input.is_some() {
            return Err(error("TRADING_SUBMISSION_RECOVERY_REQUIRED"));
        }
        match self.owner.live_input_state()? {
            LiveInputState::Empty if previous.events == 0 => (),
            LiveInputState::Sealed(seal)
                if seal.start.binding == self.owner.binding().fingerprint()
                    && seal.position == *previous
                    && seal.start.source.stream() == source.stream()
                    && seal.start.source.sequence() < source.sequence() =>
            {
                ()
            }
            _ => return Err(error("TRADING_INPUT_START_RELATION")),
        }
        let start = LiveInputStart {
            binding: self.owner.binding().fingerprint().to_owned(),
            source: source.clone(),
            previous: previous.clone(),
            facts_before: self.owner.confirmed_fact_position()?,
        };
        if start.facts_before.binding != start.binding {
            return Err(error("TRADING_RUNTIME_PREFIX_MISMATCH"));
        }
        self.owner.begin_live_input(&start)?;
        if !matches!(self.owner.live_input_state()?, LiveInputState::Open(actual) if actual == start)
        {
            return Err(error("TRADING_INPUT_START_NOT_OBSERVABLE"));
        }
        self.open_input = Some(start);
        Ok(())
    }

    fn complete_input(&mut self, input: super::CompletedMarketInput<'_>) -> Result<()> {
        let (source, position, checkpoint) = (input.source(), input.position(), input.checkpoint());
        let start = self
            .open_input
            .as_ref()
            .filter(|start| {
                start.source == *source
                    && start.previous.events.checked_add(1) == Some(position.events)
            })
            .ok_or_else(|| error("TRADING_INPUT_SEAL_RELATION"))?;
        let seal = LiveInputSeal {
            start: start.clone(),
            position: position.clone(),
            checkpoint: checkpoint.clone(),
            checkpoint_sha256: onlyalpha_execution::digest(&onlyalpha_json::compact_bytes(
                checkpoint,
            )),
            broker_prefix: self.gateway.seal_input_prefix(&self.owner)?,
            facts_after: self.owner.confirmed_fact_position()?,
        };
        if seal.facts_after.binding != seal.start.binding
            || seal.facts_after.sequence < seal.start.facts_before.sequence
        {
            return Err(error("TRADING_RUNTIME_PREFIX_MISMATCH"));
        }
        self.owner.seal_live_input(&seal)?;
        if !matches!(self.owner.live_input_state()?, LiveInputState::Sealed(actual) if actual == seal)
        {
            return Err(error("TRADING_INPUT_SEAL_NOT_OBSERVABLE"));
        }
        self.open_input = None;
        Ok(())
    }
    fn observe_venue(&mut self, fact: &Fact) -> Result<()> {
        observe(
            &mut self.owner,
            &mut self.gateway,
            fact,
            |owner, _, fact| owner.apply_venue(fact),
        )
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
    fn dispatch_simulated(&mut self, owner: &O, command: &BrokerCommand) -> Result<CommandState> {
        self.broker
            .dispatch(&mut self.journal, owner, &mut self.venue, command)
            .map_err(boundary)
    }
}

#[cfg(test)]
#[path = "../tests/journaled_virtual_venue.rs"]
mod tests;
