use super::memory::{ExecutionBinding, FrozenVenue, MemoryRunSpec};
use super::{
    BacktestFinishError, FrozenReplay, Inputs, MemoryBacktestVenue, NextOpenModel, NextOpenPolicy,
    VenueFingerprints, err, finite::PlaybackSelection,
};
use crate::trading::{
    execution::{VirtualExecution, VirtualVenue},
    finite_owner::FiniteSessionOwner,
    task::FactorCheckpointRecovery,
};
use crate::{
    EventOutcome, ExecutionPort, Session, StrategyPort, TradingEngine, TradingEvent,
    TradingEventPort, TradingRunError, TradingTask,
};
use onlyalpha_broker::Fact;
use onlyalpha_domain::{
    strategy::{OrderIntent, ReadonlyAccountState},
    time::OnlyTimestamp,
};
use onlyalpha_execution::Error;
use serde_json::{Value, json};

pub(super) struct CloseOutput {
    pub raw: Value,
    pub policy: Value,
}

pub(super) trait CloseStrategy: StrategyPort {
    fn take_close(&self) -> Option<CloseOutput>;
}

type MarketExecution<'a> = VirtualExecution<FiniteSessionOwner, MemoryBacktestVenue<'a>>;
struct DelayedExecution<'a> {
    market: MarketExecution<'a>,
    pending: Option<OrderIntent>,
}

impl ExecutionPort for DelayedExecution<'_> {
    fn account(&self, at: &OnlyTimestamp) -> Result<ReadonlyAccountState, Error> {
        self.market.account(at)
    }
    fn submit(
        &mut self,
        intent: &OrderIntent,
        _: &OnlyTimestamp,
    ) -> Result<crate::trading::Submission, Error> {
        if self.pending.is_some() {
            return Err(err("DUPLICATE_CLOSE_INTENT"));
        }
        self.pending = Some(intent.clone());
        Ok(crate::trading::Submission::Completed(Vec::new()))
    }
    fn observe_venue(&mut self, fact: &Fact) -> Result<(), Error> {
        self.market.observe_with(fact, |owner, venue, fact| {
            owner.apply_observed(&venue.observed(fact)?)
        })
    }
}

struct Playback<'a> {
    replay: FrozenReplay<'a>,
    inputs: &'a Inputs,
    binding: ExecutionBinding,
    driver_binding: Value,
    row: usize,
    opened: bool,
    awaiting_result: bool,
    exhausted: bool,
    pending_signal: Value,
    warmup: usize,
    events: Vec<Value>,
    curve: Vec<Value>,
    bytes: usize,
    next_open: bool,
}

pub(super) fn charge_playback_bytes(
    bytes: &mut usize,
    value: &Value,
    next_open: bool,
) -> Result<(), Error> {
    let next = bytes
        .checked_add(onlyalpha_json::compact_len(value))
        .ok_or_else(|| err("PLAYBACK_OVERFLOW"))?;
    if !next_open && next > 128 << 20 {
        return Err(err("PLAYBACK_BYTES_EXCEEDED"));
    }
    *bytes = next;
    Ok(())
}

pub(super) fn playback_input_bytes(inputs: &Inputs, next_open: bool) -> Result<usize, Error> {
    let mut bytes = 0;
    for input in inputs.records() {
        charge_playback_bytes(&mut bytes, &input.record(), next_open)?;
    }
    Ok(bytes)
}

pub(super) fn append_playback_record(
    bytes: &mut usize,
    records: &mut Vec<Value>,
    row: Value,
    next_open: bool,
) -> Result<(), Error> {
    let mut next = *bytes;
    charge_playback_bytes(&mut next, &row, next_open)?;
    records
        .try_reserve(1)
        .map_err(|_| err("PLAYBACK_ALLOCATION"))?;
    records.push(row);
    *bytes = next;
    Ok(())
}

impl Playback<'_> {
    fn event(&mut self, family: &str, body: Value) -> Result<(), Error> {
        let row =
            json!({"schema_version":1,"sequence":self.events.len()+1,"family":family,"body":body});
        append_playback_record(&mut self.bytes, &mut self.events, row, self.next_open)
    }
    fn drain(&mut self, execution: &mut MarketExecution<'_>) -> Result<(), Error> {
        for row in execution.owner_mut().drain_events()? {
            self.event("EXECUTION", row)?;
        }
        Ok(())
    }
    fn next(
        &mut self,
        engine: &TradingEngine,
        strategy: &impl CloseStrategy,
        execution: &mut DelayedExecution<'_>,
    ) -> Result<Option<TradingEvent>, Error> {
        if let Some(CloseOutput { raw, policy }) = strategy.take_close() {
            let input = &self.inputs.records()[self.row];
            self.pending_signal = policy["signal"].clone();
            if self.pending_signal.is_null() == execution.pending.is_some() {
                return Err(err("SIGNAL_INTENT_RELATION"));
            }
            self.event("BAR", json!({"input_identity":input.identity(),"source_sequence":input.sequence(),"raw_signal":raw,"policy":policy}))?;
            if self.row >= self.warmup {
                let marker = json!({"bar_start_ns":input.opening().event_ns().to_string(),"bar_end_ns":input.event_ns().to_string(),"execution_prefix":execution.market.owner().session().sequence()});
                append_playback_record(&mut self.bytes, &mut self.curve, marker, self.next_open)?;
            }
            self.row += 1;
            self.opened = false;
        }
        if let Some(fact) = execution.market.pending_venue()? {
            return Ok(Some(TradingEvent::Venue(fact)));
        }
        let Some(input) = self.inputs.records().get(self.row) else {
            if !self.exhausted {
                if self.replay.next_event()?.is_some() {
                    return Err(err("MEMORY_INPUT_BINDING"));
                }
                <MemoryBacktestVenue as VirtualVenue<FiniteSessionOwner>>::finish_market_input(
                    execution.market.venue_mut(),
                )?;
                self.exhausted = true;
                if let Some(fact) = execution.market.pending_venue()? {
                    return Ok(Some(TradingEvent::Venue(fact)));
                }
            }
            self.drain(&mut execution.market)?;
            let signal = if execution.pending.take().is_some() {
                json!({"status":"CANCELLED","reason":"INPUT_EXHAUSTED","signal":self.pending_signal.take()})
            } else {
                Value::Null
            };
            self.event("END", json!({"schema_version":1,"signal":signal,"cancelled_orders":[],"holdings":"RETAINED_AT_LAST_CLOSE"}))?;
            return Ok(None);
        };
        if !self.opened {
            let opening = input.opening();
            execution.market.venue_mut().open(&opening)?;
            self.opened = true;
            if let Some(intent) = execution.pending.take() {
                execution
                    .market
                    .owner_mut()
                    .prepare_open(&opening, &self.pending_signal.take())?;
                let at = OnlyTimestamp::from_unix_nanos(opening.event_ns());
                execution.market.submit(&intent, &at)?;
                self.awaiting_result = true;
                if let Some(fact) = execution.market.pending_venue()? {
                    return Ok(Some(TradingEvent::Venue(fact)));
                }
            }
        }
        let result = if self.awaiting_result {
            execution.market.owner_mut().take_open_result()?
        } else {
            json!({"status":"NO_PENDING"})
        };
        self.awaiting_result = false;
        self.drain(&mut execution.market)?;
        self.event("OPEN", result)?;
        let Some(TradingEvent::Market(bar)) = self.replay.next_event()? else {
            return Err(err("MEMORY_INPUT_BINDING"));
        };
        engine.validate_bar(&bar)?;
        execution.market.prepare_market(&bar)?;
        if execution.market.pending_venue()?.is_some() {
            return Err(err("UNEXPECTED_CLOSE_FACT"));
        }
        execution
            .market
            .owner_mut()
            .valuation(&self.driver_binding, input)?;
        self.drain(&mut execution.market)?;
        Ok(Some(TradingEvent::Market(bar)))
    }
}

pub(super) struct PlaybackTask<'a, S> {
    task: TradingTask<Playback<'a>, S, DelayedExecution<'a>>,
    initial: i64,
    end: i64,
    completed: bool,
    started: bool,
}

pub(super) struct PlaybackCompletion {
    pub session: crate::CompletedSession,
    pub venue: onlyalpha_broker_virtual::CompletedMemoryVenue,
    pub binding: ExecutionBinding,
    pub policy: Box<dyn NextOpenPolicy>,
    pub events: Vec<Value>,
    pub curve: Vec<Value>,
    pub baseline: Value,
}

impl<'a, S: CloseStrategy> PlaybackTask<'a, S> {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        replay: FrozenReplay<'a>,
        spec: &MemoryRunSpec,
        inputs: &'a Inputs,
        binding: ExecutionBinding,
        model: NextOpenModel,
        policy: Box<dyn NextOpenPolicy>,
        venue: &FrozenVenue,
        strategy: S,
        engine: TradingEngine,
    ) -> Result<Self, Error> {
        let panel = replay.panel.full()?;
        let end = i64::try_from(&model.end).map_err(|_| err("MEMORY_SAMPLE_WINDOW"))?;
        let revision = &spec.configuration.record()["profiles"][&spec.cluster]["revision"];
        let driver_binding = json!({"policy":spec.policy_settings,"strategy":{"cluster":spec.cluster,"revision":revision},"opening_profile":{"schema_version":1,"kind":"OPEN_CLOSE_V1"}});
        let source = MemoryBacktestVenue::input_fingerprint(panel, inputs, end);
        let venue = MemoryBacktestVenue::new(
            &spec.configuration,
            panel,
            &venue.artifact,
            &venue.settings,
            inputs,
            end,
            VenueFingerprints {
                source: &venue.source,
                inputs: &source,
            },
        )?;
        let next_open = spec.configuration.record()["schema_version"] == 5;
        let session = if next_open {
            Session::for_next_open(
                &spec.configuration,
                &spec.binding,
                binding.record(),
                &inputs.fingerprint(),
                &model.binding(),
            )?
        } else {
            Session::new(&spec.configuration, &spec.binding)?
        };
        let owner = FiniteSessionOwner::new(session, venue.scope().clone(), model, policy)?;
        let market = VirtualExecution::new(owner, venue)?;
        super::verify_backtest_ports(&replay, &spec.configuration, &market)?;
        let tape = Playback {
            replay,
            inputs,
            binding,
            driver_binding,
            row: 0,
            opened: false,
            awaiting_result: false,
            exhausted: false,
            pending_signal: Value::Null,
            warmup: panel.warmup(),
            events: vec![],
            curve: vec![],
            bytes: playback_input_bytes(inputs, next_open)?,
            next_open,
        };
        let task = TradingTask::new(
            engine,
            tape,
            strategy,
            DelayedExecution {
                market,
                pending: None,
            },
            0,
            FactorCheckpointRecovery::FiniteReplay,
            |source, engine, strategy, execution| {
                source
                    .next(engine, strategy, execution)
                    .map_err(TradingRunError::Source)
            },
        );
        Ok(Self {
            task,
            initial: spec.initial_ns,
            end,
            completed: false,
            started: false,
        })
    }

    pub(super) fn session(&self) -> &Session {
        self.task.execution().market.owner().session()
    }
    pub fn run(
        &mut self,
        consume: impl FnMut(&TradingEvent, EventOutcome) -> Result<(), Error>,
    ) -> Result<(), TradingRunError> {
        if self.started {
            return Err(TradingRunError::Source(err("MEMORY_NOT_RUNNING")));
        }
        self.started = true;
        self.task.run(consume)?;
        self.completed = true;
        Ok(())
    }
    pub(super) fn finish(
        self,
        selection: &PlaybackSelection<'_>,
    ) -> Result<PlaybackCompletion, BacktestFinishError> {
        let (engine, tape, _, execution) = self.task.into_parts();
        if !self.completed
            || !tape.exhausted
            || execution.pending.is_some()
            || tape.row != tape.inputs.records().len()
            || engine.events() != tape.row as u64
        {
            return Err(err("MEMORY_INCOMPLETE").into());
        }
        selection.validate_binding(&tape.binding)?;
        let (owner, venue) = execution.market.into_parts();
        let first = &tape.inputs.records()[tape.warmup];
        let last = tape
            .inputs
            .records()
            .last()
            .ok_or_else(|| err("MEMORY_SAMPLE_WINDOW"))?;
        let (price, context) = owner.model().baseline_entry(first)?;
        let quote =
            owner
                .policy()
                .required_baseline_quote(&price, &owner.model().quantity, &context)?;
        let baseline = owner.model().retained_baseline(first, last, &quote)?;
        let venue = venue.finish()?;
        let (session, policy) = owner.finish(self.initial, self.end)?;
        Ok(PlaybackCompletion {
            session,
            venue,
            binding: tape.binding,
            policy,
            events: tape.events,
            curve: tape.curve,
            baseline,
        })
    }
}
