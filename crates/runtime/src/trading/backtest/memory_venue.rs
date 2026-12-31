//! 冻结行情与内存虚拟券商的有限回测装配。
use super::{
    Error, Inputs, MarketInput, MinuteReplay, boundary, err,
    inputs::{MinuteView, SharedMinuteCursor},
    perpetual_reference::PerpetualReferences,
    virtual_input_fingerprint,
};
use crate::{
    MarketBar, ResearchPanel, RunConfiguration,
    trading::execution::{
        BacktestVenue, FiniteEconomicOwner, ObservationState, VenueFacts, VirtualVenue,
    },
};
use onlyalpha_broker::source_recovery::FiniteApplicationOrder;
use onlyalpha_broker::{BrokerCommand, CommandState, Fact, Scope};
use onlyalpha_broker_virtual::{CompletedMemoryVenue, MemoryVirtualActor};
use onlyalpha_domain::{
    base::OnlyDomainModel,
    numeric::OnlyDecimal,
    time::OnlyTimestamp,
    value::{OnlyCurrency, OnlyMoney},
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// 装配内存场所时分别核对模拟券商来源和冻结行情输入。
pub struct VenueFingerprints<'a> {
    pub source: &'a str,
    pub inputs: &'a str,
}

enum VenueBars<'a> {
    Full(&'a [MarketInput]),
    Minute(SharedMinuteCursor<'a>),
}

impl VenueBars<'_> {
    fn len(&self) -> usize {
        match self {
            Self::Full(rows) => rows.len(),
            Self::Minute(bars) => bars.replay.len(),
        }
    }

    fn with_slice<T>(
        &self,
        offset: usize,
        width: usize,
        consume: impl FnOnce(&[MarketInput]) -> Result<T, Error>,
    ) -> Result<T, Error> {
        match self {
            Self::Full(rows) => consume(
                rows.get(offset..)
                    .and_then(|tail| tail.get(..width))
                    .ok_or_else(|| err("VENUE_BAR_MISSING"))?,
            ),
            Self::Minute(bars) if width == 1 => {
                bars.with_row(offset, |input| consume(std::slice::from_ref(input)))
            }
            Self::Minute(_) => Err(err("VENUE_BAR_MISSING")),
        }
    }
}

struct VenueMarket<'a> {
    records: VenueBars<'a>,
    snapshot: String,
    panel_content: String,
    spot_market: Option<std::sync::Arc<crate::trading::spot_owner::SpotMarketCut>>,
}

pub struct MemoryBacktestVenue<'a> {
    scope: Scope,
    actor: MemoryVirtualActor,
    market: VenueMarket<'a>,
    cursor: usize,
    configuration: String,
    input_fingerprint: String,
    terminal_at: i64,
    closed: bool,
    cash_spot: bool,
    references: Option<PerpetualReferences>,
    application_order: Option<FiniteApplicationOrder>,
    deferred: BTreeMap<String, (u64, String)>,
}

impl<'a> MemoryBacktestVenue<'a> {
    pub fn input_fingerprint(panel: &ResearchPanel, inputs: &Inputs, terminal_at: i64) -> String {
        virtual_input_fingerprint(
            panel.snapshot(),
            panel.content_digest(),
            terminal_at,
            inputs,
        )
    }

    pub fn new(
        configuration: &RunConfiguration,
        panel: &ResearchPanel,
        artifact: &str,
        venue_config: &Value,
        inputs: &'a Inputs,
        terminal_at: i64,
        expected: VenueFingerprints<'_>,
    ) -> Result<Self, Error> {
        let config = configuration.record();
        if config["runtime_kind"] != "BACKTEST" {
            return Err(err("VENUE_SCOPE"));
        }
        if !inputs.matches_snapshot(panel.snapshot())
            || Self::input_fingerprint(panel, inputs, terminal_at) != expected.inputs
        {
            return Err(err("VENUE_INPUT_BINDING"));
        }
        let records = inputs.records();
        if records.len() != panel.periods() * panel.instrument_count() {
            return Err(err("VENUE_BAR_COUNT"));
        }
        for (row, slice) in records.chunks_exact(panel.instrument_count()).enumerate() {
            for (leg, input) in slice.iter().enumerate() {
                let bar = input.bar();
                if bar.instrument_id() != &panel.instrument_ids()[leg]
                    || &input.visible_ns() != panel.timestamps()[row].unix_nanos()
                {
                    return Err(err("VENUE_BAR_RELATION"));
                }
                let fields = &panel.instruments()[leg];
                for (field, raw) in [
                    ("open", bar.open().value()),
                    ("high", bar.high().value()),
                    ("low", bar.low().value()),
                    ("close", bar.close().value()),
                    ("volume", bar.volume().value()),
                ] {
                    if let Some(value) = fields.get(field).and_then(|column| column[row].as_ref())
                        && &boundary(value.to_string().parse::<OnlyDecimal>())? != raw
                    {
                        return Err(err("VENUE_BAR_VALUE"));
                    }
                }
            }
        }
        if records
            .last()
            .is_some_and(|last| last.visible_ns() > terminal_at.into())
        {
            return Err(err("VENUE_TERMINAL_TIME"));
        }
        let market = VenueMarket {
            records: VenueBars::Full(records),
            snapshot: panel.snapshot().into(),
            panel_content: panel.content_digest().into(),
            spot_market: (config["schema_version"] == 4).then(|| {
                std::sync::Arc::new(crate::trading::spot_owner::SpotMarketCut::new(
                    panel.snapshot(),
                    panel.content_digest(),
                    terminal_at,
                    inputs,
                ))
            }),
        };
        Self::assemble(
            configuration,
            artifact,
            venue_config,
            terminal_at,
            expected,
            market,
        )
    }

    pub(super) fn paged(
        configuration: &RunConfiguration,
        artifact: &str,
        venue_config: &Value,
        bars: SharedMinuteCursor<'a>,
        terminal_at: i64,
        expected: VenueFingerprints<'_>,
    ) -> Result<Self, Error> {
        let config = configuration.record();
        let view = MinuteView::Paged(bars.replay);
        if config["schema_version"] != 3
            || config["runtime_kind"] != "BACKTEST"
            || view.venue_pin(terminal_at) != expected.inputs
        {
            return Err(err("VENUE_INPUT_BINDING"));
        }
        if view.bounds().2 > terminal_at {
            return Err(err("VENUE_TERMINAL_TIME"));
        }
        let market = VenueMarket {
            snapshot: bars.replay.snapshot().into(),
            panel_content: bars.replay.content_digest().into(),
            records: VenueBars::Minute(bars),
            spot_market: None,
        };
        Self::assemble(
            configuration,
            artifact,
            venue_config,
            terminal_at,
            expected,
            market,
        )
    }

    fn assemble(
        configuration: &RunConfiguration,
        artifact: &str,
        venue_config: &Value,
        terminal_at: i64,
        expected: VenueFingerprints<'_>,
        market: VenueMarket<'a>,
    ) -> Result<Self, Error> {
        let config = configuration.record();
        let (scope, actor) = open_actor(config, artifact, venue_config, expected.source)?;
        Ok(Self {
            scope,
            actor,
            market,
            cursor: 0,
            configuration: configuration.fingerprint().into(),
            input_fingerprint: expected.inputs.into(),
            terminal_at,
            closed: false,
            cash_spot: config["schema_version"] == 4,
            references: None,
            application_order: None,
            deferred: BTreeMap::new(),
        })
    }

    pub(super) fn scope(&self) -> &Scope {
        &self.scope
    }

    pub(in crate::trading) fn command_time(&self) -> Result<OnlyTimestamp, Error> {
        if self.closed {
            return Err(err("VENUE_INPUT_CLOSED"));
        }
        Ok(OnlyTimestamp::from_unix_nanos(self.actor.now().into()))
    }

    pub(super) fn bind_perpetual_references(&mut self, references: PerpetualReferences) {
        self.references = Some(references);
    }

    /// 仅预读冻结分钟参考页。调用方在作用域中先释放场所，再等待线程退出。
    pub(super) fn prefetch_references<'scope, 'env: 'scope>(
        &mut self,
        scope: &'scope std::thread::Scope<'scope, 'env>,
    ) -> Result<Option<std::thread::ScopedJoinHandle<'scope, ()>>, Error> {
        match &mut self.references {
            Some(references) => references.prefetch(scope),
            None => Ok(None),
        }
    }

    fn can_defer_observations(&self) -> bool {
        self.cash_spot || self.references.is_some()
    }

    fn retain_application_order(&mut self, owner: &impl FiniteEconomicOwner) -> Result<(), Error> {
        if self.references.is_none() && !self.cash_spot {
            return Ok(());
        }
        let Some((input_pin, events)) = owner.finite_application_inputs() else {
            if self.cash_spot {
                return Ok(());
            }
            return Err(err("VENUE_APPLICATION_ORDER_UNAVAILABLE"));
        };
        let order = match &mut self.application_order {
            Some(order) => order,
            slot @ None => slot.insert(boundary(FiniteApplicationOrder::new(
                &self.configuration,
                input_pin,
            ))?),
        };
        if !order.matches_run(owner.configuration().fingerprint(), input_pin) {
            return Err(err("VENUE_APPLICATION_ORDER_BINDING"));
        }
        let new_events = events
            .get(order.anchors().len()..)
            .ok_or_else(|| err("VENUE_APPLICATION_ORDER_PREFIX"))?;
        let position = self.actor.source_sequence();
        for event in new_events {
            let identity = event
                .input_id()
                .ok_or_else(|| err("VENUE_APPLICATION_ORDER_INPUT"))?;
            boundary(order.push(position, identity, event.input_fingerprint()))?;
        }
        Ok(())
    }

    pub(super) fn open(&mut self, opening: &super::OpeningInput) -> Result<(), Error> {
        let VenueBars::Full(records) = &self.market.records else {
            return Err(err("VENUE_OPEN_RELATION"));
        };
        if self.closed
            || records.get(self.cursor).map(|row| row.opening().identity())
                != Some(opening.identity())
        {
            return Err(err("VENUE_OPEN_RELATION"));
        }
        let at = i64::try_from(opening.event_ns()).map_err(|_| err("VENUE_OPEN_TIME"))?;
        boundary(self.actor.on_open(
            opening.sequence(),
            at,
            opening.instrument_id(),
            opening.price(),
        ))
    }

    pub(super) fn observed(&self, fact: &Fact) -> Result<onlyalpha_broker::ObservedFact, Error> {
        let original = boundary(self.actor.broker().original().observed(fact.identity()))?;
        if original.fact() != fact {
            return Err(err("VENUE_ORIGINAL_MISMATCH"));
        }
        Ok(original)
    }

    pub fn finish(self) -> Result<CompletedMemoryVenue, Error> {
        if !self.closed {
            return Err(err("VENUE_INPUT_OPEN"));
        }
        if let Some(references) = &self.references {
            references.verify_drained()?;
        }
        if (self.cash_spot || self.references.is_some()) && self.application_order.is_none() {
            return Err(err("VENUE_APPLICATION_ORDER_UNAVAILABLE"));
        }
        boundary(
            self.actor
                .finish_with_application_order(self.application_order),
        )
    }

    /// 导出现金现货前缀，用原冻结输入和当前有限 Broker 日志恢复经济结果。
    pub fn spot_replay_checkpoint(
        &self,
        session: &crate::Session,
    ) -> Result<(Value, String), Error> {
        if !self.cash_spot
            || session.configuration().fingerprint() != self.configuration
            || session.binding().record()["input_pin"] != self.input_fingerprint
        {
            return Err(err("VENUE_INPUT_BINDING"));
        }
        session.spot_replay_checkpoint_with_market(
            self.actor.broker(),
            self.market.spot_market.as_deref(),
        )
    }
}

/// 执行和所属模块复核都从冻结账户及场所配置建立独占的模拟场所。
pub(super) fn open_actor(
    config: &Value,
    artifact: &str,
    venue_config: &Value,
    expected_source: &str,
) -> Result<(Scope, MemoryVirtualActor), Error> {
    let scope = boundary(Scope::decode(&json!({
        "engine":config["engine"], "runtime":config["runtime"], "gateway":config["gateway"],
        "account":config["account"], "generation":config["generation"], "runtime_kind":config["runtime_kind"],
    })))?;
    let currency = boundary(OnlyCurrency::from_record(&config["currency"]))?;
    let amount = config["initial_cash"]
        .as_str()
        .ok_or_else(|| err("VENUE_INITIAL_CASH"))?;
    let cash = boundary(OnlyMoney::new(boundary(amount.parse())?, currency))?;
    let mut actor = boundary(MemoryVirtualActor::new(
        scope.clone(),
        artifact,
        cash,
        venue_config,
        expected_source,
    ))?;
    boundary(actor.connect())?;
    boundary(actor.authenticate())?;
    Ok((scope, actor))
}

impl<O: FiniteEconomicOwner> BacktestVenue<O> for MemoryBacktestVenue<'_> {
    fn verify_inputs(
        &self,
        configuration: &RunConfiguration,
        panel: &ResearchPanel,
    ) -> Result<(), Error> {
        if self.cursor != 0
            || self.closed
            || self.configuration != configuration.fingerprint()
            || self.market.snapshot != panel.snapshot()
            || self.market.panel_content != panel.content_digest()
        {
            return Err(err("VENUE_INPUT_BINDING"));
        }
        Ok(())
    }

    fn frozen_venue_binding(&self) -> Option<(&str, &str)> {
        Some((
            self.actor.broker().source_binding(),
            &self.input_fingerprint,
        ))
    }
}

impl<O: FiniteEconomicOwner> VenueFacts<O> for MemoryBacktestVenue<'_> {
    fn scope(&self) -> &Scope {
        &self.scope
    }

    fn stage(&mut self, fact: &Fact) -> Result<ObservationState, Error> {
        let broker = self.actor.broker().original();
        if self.can_defer_observations() {
            if broker.pending().iter().any(|pending| pending == fact) {
                return Ok(ObservationState::Pending);
            }
            if !boundary(broker.has_observed(fact))? {
                return Err(err("VENUE_FACT_UNOBSERVED"));
            }
            return Ok(ObservationState::Acknowledged);
        }
        ObservationState::from_broker(broker, fact)?.ok_or_else(|| err("VENUE_FACT_UNOBSERVED"))
    }

    fn acknowledge(&mut self, owner: &O, fact: &Fact) -> Result<(), Error> {
        boundary(self.actor.acknowledge(owner, fact.identity()))?;
        self.retain_application_order(owner)?;
        self.deferred.remove(fact.identity());
        Ok(())
    }

    fn finite_broker(&self) -> Option<(&onlyalpha_broker::MemoryBroker, i64)> {
        Some((self.actor.broker(), self.actor.now()))
    }

    fn defer_reconciling_fact(&mut self, fact: &Fact) -> Result<bool, Error> {
        if !self.can_defer_observations() {
            return Ok(false);
        }
        if !self.actor.pending().iter().any(|pending| pending == fact) {
            return Err(err("VENUE_FACT_UNOBSERVED"));
        }
        let (sequence, head) = self.actor.broker().journal_head();
        self.deferred
            .insert(fact.identity().into(), (sequence, head.into()));
        Ok(true)
    }
}

impl<O: FiniteEconomicOwner> VirtualVenue<O> for MemoryBacktestVenue<'_> {
    fn close_market_prefix(&mut self, owner: &mut O, market: &MarketBar) -> Result<(), Error> {
        if let Some(cut) = &self.market.spot_market {
            let index = self
                .cursor
                .checked_sub(1)
                .ok_or_else(|| err("VENUE_BAR_RELATION"))?;
            owner.apply_frozen_spot_market(self.actor.broker(), cut, index, market)?;
        }
        Ok(())
    }

    fn prepare_market(&mut self, market: &MarketBar) -> Result<(), Error> {
        self.market
            .records
            .with_slice(self.cursor, market.instruments().len(), |row| {
                for (input, id) in row.iter().zip(market.instruments()) {
                    if input.bar().instrument_id() != id
                        || &input.visible_ns() != market.timestamp().unix_nanos()
                    {
                        return Err(err("VENUE_BAR_RELATION"));
                    }
                }
                for (sequence, input) in ((self.cursor as u64 + 1)..).zip(row) {
                    boundary(self.actor.on_bar(sequence, input.bar()))?;
                }
                if let Some(references) = &mut self.references {
                    for input in row {
                        references
                            .observe_economic_clock(boundary(u64::try_from(input.event_ns()))?);
                    }
                }
                self.cursor += row.len();
                Ok(())
            })
    }

    fn prepare_market_with_owner(
        &mut self,
        owner: &mut O,
        market: &MarketBar,
    ) -> Result<(), Error> {
        if let Some(references) = &mut self.references {
            let at = boundary(u64::try_from(market.timestamp().unix_nanos()))?;
            if references.next_frame() == Some((at, true))
                && self
                    .market
                    .records
                    .with_slice(self.cursor, 1, |row| Ok(row[0].event_ns() < at.into()))?
            {
                boundary(self.actor.advance(boundary(i64::try_from(at))?))?;
                references.observe_economic_clock(at);
            }
            references.prepare(at, &self.actor, owner)?;
        }
        self.retain_application_order(owner)?;
        <Self as VirtualVenue<O>>::prepare_market(self, market)
    }

    fn advance_reference(
        &mut self,
        owner: &mut O,
        before: Option<&MarketBar>,
    ) -> Result<bool, Error> {
        let Some(references) = &mut self.references else {
            return Ok(false);
        };
        let Some((at, clock)) = references.next_frame() else {
            return Ok(false);
        };
        if before.is_some_and(|market| market.timestamp().unix_nanos() <= &at.into()) {
            return Ok(false);
        }
        if clock {
            boundary(self.actor.advance(boundary(i64::try_from(at))?))?;
            references.observe_economic_clock(at);
        }
        references.prepare(at, &self.actor, owner)?;
        self.retain_application_order(owner)?;
        Ok(true)
    }

    fn settle_reference(&mut self, owner: &mut O) -> Result<(), Error> {
        if let Some(references) = &mut self.references {
            references.settle(&self.actor, owner)?;
            if self.closed {
                references.verify_drained()?;
            }
        }
        self.retain_application_order(owner)?;
        Ok(())
    }

    fn finish_market_input(&mut self) -> Result<(), Error> {
        if self.cursor != self.market.records.len() {
            return Err(err("VENUE_UNCONSUMED_BARS"));
        }
        if !self.closed {
            if self.references.is_some() || self.cash_spot {
                boundary(self.actor.drain(self.terminal_at))?;
            } else {
                boundary(self.actor.advance(self.terminal_at))?;
            }
            self.closed = true;
        }
        Ok(())
    }

    fn pending_venue(&mut self) -> Result<Option<Fact>, Error> {
        if self.can_defer_observations() || self.actor.pending().is_empty() {
            boundary(self.actor.publish())?;
        }
        let pending = self.actor.pending();
        if !self.can_defer_observations() {
            return Ok(pending.first().cloned());
        }
        let (sequence, head) = self.actor.broker().journal_head();
        let ready = pending.iter().find(|fact| {
            self.deferred
                .get(fact.identity())
                .is_none_or(|(attempt, digest)| *attempt != sequence || digest != head)
        });
        if ready.is_none() && self.closed && !pending.is_empty() {
            return Err(err(if self.cash_spot {
                "VENUE_SPOT_RECONCILIATION_INCOMPLETE"
            } else {
                "VENUE_PERPETUAL_RECONCILIATION_INCOMPLETE"
            }));
        }
        Ok(ready.cloned())
    }

    fn dispatch_simulated(
        &mut self,
        owner: &O,
        command: &BrokerCommand,
    ) -> Result<CommandState, Error> {
        if self.closed {
            return Err(err("VENUE_INPUT_CLOSED"));
        }
        self.retain_application_order(owner)?;
        boundary(self.actor.dispatch(owner, command))
    }
}
