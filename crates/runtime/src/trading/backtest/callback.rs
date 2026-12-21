use super::{
    BacktestAttributionSelection, BacktestFinishError, Error, ExecutionBinding, FrozenReplay,
    FrozenVenue, Inputs, MarketInput, MemoryRunSpec, NextOpenModel, NextOpenPolicy,
    SingleInstrumentReplay, VerifiedBacktestAttribution, VerifiedBacktestPositionCycles, boundary,
    completion::VenueEvidence,
    err,
    finite::{PlaybackSelection, VerifiedPlayback, verify_playback},
    hash,
    memory::complete_curve,
    playback::{CloseOutput, CloseStrategy, PlaybackTask},
};
use crate::{
    CompletedSession, EventOutcome, ExecutionPort, OnlyAlphaRuntime, RunBinding, RunConfiguration,
    Session, StrategyPort, TradingEvent, TradingEventPort, TradingRunError,
    trading::{
        callback::{FrozenFactor, InstrumentCallback, long_target_intent},
        finite_owner::{account_at, require_no_active_orders},
    },
};
use onlyalpha_broker::Fact;
use onlyalpha_broker_virtual::{CompletedMemoryVenue, NextOpenBroker};
use onlyalpha_domain::{
    base::OnlyDomainModel,
    calendar::OnlyTradingCalendar,
    identifiers::{OnlyClusterId, OnlyInstrumentId},
    market::OnlyBarSemantic,
    numeric::OnlyDecimal,
    strategy::{NamedFactor, OrderIntent, ReadonlyAccountState},
    time::{OnlyTimestamp, OnlyTradingDay},
    value::{OnlyCurrency, OnlyMoney, OnlyQuantity},
};
use onlyalpha_strategy::{
    callback::{CallbackStrategy, DecisionTime, MissingFactor, StrategyFactor},
    definition::StrategyInputBinding,
};
use serde_json::{Value, json};
use std::cell::RefCell;

/// 生成固定单标的、按时到达的原始收盘行情绑定。
pub fn single_instrument_input_binding(
    instrument: &OnlyInstrumentId,
    semantic: &OnlyBarSemantic,
    calendar: &OnlyTradingCalendar,
) -> Result<StrategyInputBinding, Error> {
    Ok(StrategyInputBinding {
        universe_sha256: hash(&json!([instrument.to_record()])),
        bar_semantic_sha256: boundary(semantic.fingerprint())?,
        calendar_version: hash(&calendar.to_record()),
        visibility_policy_sha256: hash(&json!({"schema_version":1,"kind":"ON_TIME_RAW_BAR_CLOSE"})),
    })
}

impl SingleInstrumentReplay {
    pub fn strategy_input(
        &self,
        calendar: &OnlyTradingCalendar,
    ) -> Result<StrategyInputBinding, Error> {
        let bar = self.inputs.records()[0].bar();
        let mut binding = single_instrument_input_binding(
            bar.instrument_id(),
            bar.bar_type().semantic(),
            calendar,
        )?;
        if self
            .inputs
            .records()
            .iter()
            .any(|input| input.bar().ts_init() != input.bar().ts_event())
        {
            binding.visibility_policy_sha256 =
                hash(&json!({"schema_version":1,"kind":"ORDERED_FIRST_VISIBLE_RAW_BAR_CLOSE"}));
        }
        Ok(binding)
    }
}

pub struct BoundCallbackBacktest<'a> {
    replay: &'a SingleInstrumentReplay,
    strategy: &'a dyn CallbackStrategy,
    spec: MemoryRunSpec,
    venue: FrozenVenue,
}

impl<'a> BoundCallbackBacktest<'a> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        replay: &'a SingleInstrumentReplay,
        broker: &NextOpenBroker,
        configuration: RunConfiguration,
        calendar: &OnlyTradingCalendar,
        baseline_quantity: &OnlyQuantity,
        kernel_artifact: &str,
        strategy: &'a dyn CallbackStrategy,
        policy: &dyn NextOpenPolicy,
    ) -> Result<Self, Error> {
        if replay
            .inputs
            .records()
            .iter()
            .any(|input| input.bar().ts_init() != input.bar().ts_event())
        {
            return Err(err("CALLBACK_INPUT_BINDING"));
        }
        let config = configuration.record();
        let scope = broker.scope().record();
        let cash = broker.initial_cash();
        let amount: OnlyDecimal = boundary(
            config["initial_cash"]
                .as_str()
                .ok_or_else(|| err("CALLBACK_BROKER_CONFIGURATION"))?
                .parse(),
        )?;
        if scope
            .as_object()
            .is_none_or(|fields| fields.iter().any(|(key, value)| &config[key] != value))
            || config["currency"] != cash.currency().to_record()
            || &amount != cash.amount()
            || strategy.definition().input() != &replay.strategy_input(calendar)?
        {
            return Err(err("CALLBACK_BROKER_CONFIGURATION"));
        }
        let profiles = config["profiles"]
            .as_object()
            .ok_or_else(|| err("CALLBACK_RUN_BINDING"))?;
        let (cluster, profile) = profiles
            .iter()
            .next()
            .filter(|_| profiles.len() == 1)
            .ok_or_else(|| err("CALLBACK_RUN_BINDING"))?;
        let revision = strategy.definition().fingerprint();
        if profile["revision"] != revision {
            return Err(err("CALLBACK_RUN_BINDING"));
        }
        let settings = broker.settings();
        let matching = &settings["matching"];
        let policy_settings = json!({
            "schema_version":2, "execution":config, "calendar":calendar.to_record(), "instrument":null,
            "policy":{
                "schema_version":1, "kind":"NEXT_OPEN_LONG_ONLY_V1", "quantity":baseline_quantity.to_record(),
                "buy_multiplier":matching["buy_multiplier"], "sell_multiplier":matching["sell_multiplier"],
                "start_ns":replay.start_ns.to_string(), "end_ns":replay.end_ns.to_string(),
            },
        });
        let venue = FrozenVenue {
            artifact: broker.artifact().into(),
            settings: settings.clone(),
            source: broker.source_fingerprint().into(),
        };
        let execution = ExecutionBinding::new(
            &configuration,
            &policy_settings,
            replay.initial_ns,
            cluster,
            &policy.binding(),
            &venue,
            &replay.panel,
        )?;
        let binding = RunBinding::for_callback(
            &configuration,
            kernel_artifact,
            &replay.inputs.fingerprint(),
            revision,
            strategy.definition().fingerprint(),
            strategy.execution_fingerprint(),
        )?
        .with_execution_fingerprint(execution.fingerprint())?;
        let cluster = cluster.clone();
        let spec = MemoryRunSpec {
            configuration,
            binding,
            policy_settings,
            initial_ns: replay.initial_ns,
            cluster,
        };
        Ok(Self {
            replay,
            strategy,
            spec,
            venue,
        })
    }

    pub fn request<'b>(
        &'b self,
        factors: &'b [FrozenFactor],
    ) -> Result<BacktestRequest<'b>, Error> {
        let panel = &self.replay.panel;
        Ok(BacktestRequest {
            replay: FrozenReplay::new(panel, panel.snapshot(), panel.content_digest())?,
            spec: &self.spec,
            inputs: &self.replay.inputs,
            factors,
            strategy: self.strategy,
            venue: &self.venue,
        })
    }
}

/// Kernel inputs assembled by a caller that has verified the revision and its actual executable.
pub struct BacktestRequest<'a> {
    pub replay: FrozenReplay<'a>,
    pub spec: &'a MemoryRunSpec,
    pub inputs: &'a Inputs,
    pub factors: &'a [FrozenFactor],
    pub strategy: &'a dyn CallbackStrategy,
    pub venue: &'a FrozenVenue,
}

impl<'a> BacktestRequest<'a> {
    fn prepare(
        &self,
        policy: &dyn NextOpenPolicy,
    ) -> Result<(ExecutionBinding, NextOpenModel, InstrumentCallback<'a>), Error> {
        let callback = InstrumentCallback::new(self.strategy, self.factors)?;
        let spec = self.spec;
        let panel = self.replay.panel;
        let config = spec.configuration.record();
        let run = spec.binding.record();
        let definition = callback.definition();
        let [instrument] = panel.instrument_ids() else {
            return Err(err("CALLBACK_INSTRUMENT"));
        };
        if self.replay.next_row != 0
            || run["schema_version"] != 2
            || run["configuration"] != spec.configuration.fingerprint()
            || run["strategy_definition"] != definition.fingerprint()
            || run["callback_execution"] != self.strategy.execution_fingerprint()
            || run["input_pin"] != self.inputs.fingerprint()
            || config["instruments"]
                .as_array()
                .is_none_or(|items| items.len() != 1)
            || config["instruments"][0]["id"] != instrument.to_string()
            || config["profiles"]
                .as_object()
                .is_none_or(|profiles| profiles.len() != 1)
            || config["profiles"][&spec.cluster]["revision"] != run["strategy_revision"]
            || config["profiles"][&spec.cluster]["instruments"] != json!([instrument.to_string()])
        {
            return Err(err("CALLBACK_RUN_BINDING"));
        }
        let resolver = policy.binding();
        let binding = ExecutionBinding::new(
            &spec.configuration,
            &spec.policy_settings,
            spec.initial_ns,
            &spec.cluster,
            &resolver,
            self.venue,
            panel,
        )?;
        if run["execution"] != binding.fingerprint() {
            return Err(err("CALLBACK_RUN_BINDING"));
        }
        let model = NextOpenModel::new(
            &spec.policy_settings,
            resolver,
            spec.initial_ns.into(),
            &spec.cluster,
        )?;
        let rows = self.inputs.records();
        if rows.len() != panel.periods()
            || panel.warmup() >= rows.len()
            || !self.inputs.matches_snapshot(panel.snapshot())
        {
            return Err(err("CALLBACK_INPUT_BINDING"));
        }
        let calendar_record = &spec.policy_settings["calendar"];
        let calendar = boundary(OnlyTradingCalendar::from_record(calendar_record))?;
        let semantic = rows[0].bar().bar_type().semantic();
        if calendar.to_record() != *calendar_record
            || calendar.venue_id() != instrument.venue()
            || *definition.input()
                != single_instrument_input_binding(instrument, semantic, &calendar)?
        {
            return Err(err("CALLBACK_INPUT_BINDING"));
        }

        for factor in self.factors {
            let expr = factor.expression.expr();
            if expr.has_cross_section()
                || expr.inputs().iter().any(|name| {
                    !matches!(name.as_str(), "open" | "high" | "low" | "close" | "volume")
                        || !panel.instruments()[0]
                            .get(name)
                            .is_some_and(|cells| cells.iter().all(Option::is_some))
                })
            {
                return Err(err("CALLBACK_FACTOR_INPUT"));
            }
        }

        for (row, input) in rows.iter().enumerate() {
            let bar = input.bar();
            let start = input.opening().event_ns();
            let end = input.event_ns();
            if bar.instrument_id() != instrument
                || bar.bar_type().semantic() != semantic
                || panel.timestamps()[row].unix_nanos() != &end
                || input.source() != rows[0].source()
                || input.sequence() != row as u64 + 1
                || start < spec.initial_ns.into()
                || end > model.end
                || (start < model.start) != (row < panel.warmup())
                || row
                    .checked_sub(1)
                    .is_some_and(|previous| rows[previous].event_ns() > start)
                || bar.ts_init() != bar.ts_event()
            {
                return Err(err("CALLBACK_INPUT_BINDING"));
            }
            let day = boundary(OnlyTradingDay::new(*bar.trading_day()))?;
            let session = boundary(calendar.session_at(*bar.bar_start()))?;
            if !calendar.is_effective_on(day)
                || session.is_none_or(|session| !session.allows_market_data())
                || boundary(calendar.trading_day_at(*bar.bar_start()))? != day
                || !boundary(calendar.session_intervals_for_trading_day(day))?
                    .iter()
                    .any(|(open, close)| open <= bar.bar_start() && bar.bar_end() <= close)
            {
                return Err(err("CALLBACK_CALENDAR"));
            }
            let fields = &panel.instruments()[0];
            for (field, raw) in [
                ("open", bar.open().value()),
                ("high", bar.high().value()),
                ("low", bar.low().value()),
                ("close", bar.close().value()),
                ("volume", bar.volume().value()),
            ] {
                if let Some(cell) = fields.get(field).and_then(|column| column[row].as_ref()) {
                    let value: OnlyDecimal = boundary(cell.normalized().to_plain_string().parse())?;
                    if &value != raw {
                        return Err(err("CALLBACK_INPUT_VALUE"));
                    }
                }
            }
        }
        Ok((binding, model, callback))
    }
}

struct CallbackDecision<'a> {
    callback: InstrumentCallback<'a>,
    run: &'a str,
    precision: u8,
}

impl CallbackDecision<'_> {
    fn evaluate(
        &self,
        row: usize,
        input: &MarketInput,
        factors: &[NamedFactor],
        account: &ReadonlyAccountState,
        in_sample: bool,
    ) -> Result<(CloseOutput, Vec<OrderIntent>), Error> {
        let bar = input.bar();
        let instrument = bar.instrument_id();
        let at = account.timestamp();
        if at.unix_nanos() != &input.event_ns() {
            return Err(err("CALLBACK_DECISION_TIME"));
        }
        let position = match account.positions() {
            [] => None,
            [position]
                if position.instrument() == instrument && !position.quantity().is_negative() =>
            {
                Some(position)
            }
            _ => return Err(err("CALLBACK_POSITION")),
        };
        let factors = self.callback.factor_values(factors, row + 1)?;
        let records: serde_json::Map<_, _> = factors
            .iter()
            .map(|(name, factor)| {
                let value = match factor {
                    StrategyFactor::Value(value) => json!({"value":value.to_string()}),
                    StrategyFactor::Missing(reason) => json!({"missing":match reason {
                        MissingFactor::Warmup => "warmup",
                        MissingFactor::MissingObservation => "missing-observation",
                        MissingFactor::MissingInput => "missing-input",
                    }}),
                };
                (name.to_owned(), value)
            })
            .collect();
        let mut raw = json!({"schema_version":1,"factors":records});
        if !in_sample {
            return Ok((
                CloseOutput {
                    raw,
                    policy: json!({"status":"WARMUP"}),
                },
                vec![],
            ));
        }
        let calendar_version = &self.callback.definition().input().calendar_version;
        let time = DecisionTime {
            as_of: at,
            visible_until: at,
            calendar_version,
        };
        let identity = hash(&json!([
            "INSTRUMENT_BAR_CLOSE",
            self.run,
            input.identity(),
            instrument.to_record()
        ]));
        let decision = self
            .callback
            .on_bar(time, instrument, &factors, account, &[])?;
        raw["input"] = json!({"identity":input.identity(),"decision_identity":identity,"instrument":instrument.to_record(),
            "as_of":at.to_record(),"visible_until":at.to_record(),"calendar_version":calendar_version,
            "position":position.map(|position| json!({"quantity":position.quantity().to_string(),"average_cost":position.average_cost().map(ToString::to_string)})),
            "open_orders":[],"account":{"cash_available":account.cash_available().to_string(),"total_equity":account.total_equity().to_string()}});
        raw["decision"] = json!({"target_quantity":decision.quantity().map(ToString::to_string),"reason":decision.reason()});
        let Some(intent) =
            long_target_intent(&decision, instrument, position, self.precision, &identity)?
        else {
            let status = if decision.quantity().is_some() {
                "AT_TARGET"
            } else {
                "HOLD"
            };
            return Ok((
                CloseOutput {
                    raw,
                    policy: json!({"status":status}),
                },
                vec![],
            ));
        };
        let base_quantity = intent
            .quantity()
            .ok_or_else(|| err("BACKTEST_BASE_QUANTITY_REQUIRED"))?;
        let quantity = boundary(OnlyQuantity::new(base_quantity.clone(), self.precision))?;
        let signal = json!({"schema_version":1,"side":intent.side().as_str(),"quantity":quantity.to_record(),"decision_identity":identity,
            "source":input.source(),"source_sequence":input.sequence(),"signal_input":input.identity(),"signal_time":input.event_ns().to_string()});
        Ok((
            CloseOutput {
                raw,
                policy: json!({"status":"PENDING","signal":signal}),
            },
            vec![intent],
        ))
    }
}

struct CallbackState {
    row: usize,
    last: Option<CloseOutput>,
}

struct FiniteCallback<'a> {
    inputs: &'a Inputs,
    decision: CallbackDecision<'a>,
    warmup: usize,
    state: RefCell<CallbackState>,
}

impl StrategyPort for FiniteCallback<'_> {
    fn decide(
        &self,
        instrument: &OnlyInstrumentId,
        factors: &[NamedFactor],
        account: &ReadonlyAccountState,
    ) -> Result<Vec<OrderIntent>, Error> {
        let mut state = self.state.borrow_mut();
        let input = self
            .inputs
            .records()
            .get(state.row)
            .ok_or_else(|| err("CALLBACK_INPUT_EXHAUSTED"))?;
        if state.last.is_some() || instrument != input.bar().instrument_id() {
            return Err(err("CALLBACK_INPUT_BINDING"));
        }
        let (close, intents) =
            self.decision
                .evaluate(state.row, input, factors, account, state.row >= self.warmup)?;
        state.row += 1;
        state.last = Some(close);
        Ok(intents)
    }
}

impl CloseStrategy for FiniteCallback<'_> {
    fn take_close(&self) -> Option<CloseOutput> {
        self.state.borrow_mut().last.take()
    }
}

pub struct CallbackBacktestTask<'a> {
    request: BacktestRequest<'a>,
    playback: PlaybackTask<'a, FiniteCallback<'a>>,
}

impl OnlyAlphaRuntime {
    pub fn backtest_callback<'a>(
        &self,
        request: BacktestRequest<'a>,
        policy: Box<dyn NextOpenPolicy>,
    ) -> Result<CallbackBacktestTask<'a>, Error> {
        let (binding, model, callback) = request.prepare(&*policy)?;
        let replay = request.replay.genesis();
        let engine = callback.engine(replay.panel.instrument_ids().to_vec())?;
        let strategy = FiniteCallback {
            inputs: request.inputs,
            decision: CallbackDecision {
                callback,
                run: request.spec.binding.fingerprint(),
                precision: model.quantity.precision(),
            },
            warmup: replay.panel.warmup(),
            state: RefCell::new(CallbackState { row: 0, last: None }),
        };
        let playback = PlaybackTask::new(
            replay,
            request.spec,
            request.inputs,
            binding,
            model,
            policy,
            request.venue,
            strategy,
            engine,
        )?;
        Ok(CallbackBacktestTask { request, playback })
    }
}

impl CallbackBacktestTask<'_> {
    pub fn session(&self) -> &Session {
        self.playback.session()
    }

    pub fn run(
        &mut self,
        consume: impl FnMut(&TradingEvent, EventOutcome) -> Result<(), Error>,
    ) -> Result<(), TradingRunError> {
        self.playback.run(consume)
    }

    pub fn finish(self) -> Result<CompletedCallbackBacktest, Error> {
        self.finish_with_cause()
            .map_err(BacktestFinishError::into_error)
    }

    /// Complete and verify the same playback as `finish`, retaining the
    /// provider's structured cause if the required initial baseline quote fails.
    pub fn finish_with_cause(self) -> Result<CompletedCallbackBacktest, BacktestFinishError> {
        self.finish_selected(PlaybackSelection::Plain)
    }

    /// Finishes through the normal verification path and also retains two exact
    /// in-sample close projections for read-only attribution.
    pub fn finish_with_attribution(
        self,
        selection: BacktestAttributionSelection,
    ) -> Result<CompletedCallbackBacktest, Error> {
        self.finish_selected(PlaybackSelection::Attribution(&selection))
            .map_err(BacktestFinishError::into_error)
    }

    /// Finish the ordinary Callback and retain independently consumable
    /// closed-position analysis evidence from the same finite verification.
    pub fn finish_with_position_cycles(self) -> Result<CompletedCallbackBacktest, Error> {
        self.finish_selected(PlaybackSelection::PositionCycles)
            .map_err(BacktestFinishError::into_error)
    }

    fn finish_selected(
        self,
        selection: PlaybackSelection<'_>,
    ) -> Result<CompletedCallbackBacktest, BacktestFinishError> {
        let mut playback = self.playback.finish(&selection)?;
        complete_curve(&playback.session, &mut playback.curve)?;
        let mut completed = CompletedCallbackBacktest {
            execution_binding: playback.binding,
            session: playback.session,
            venue: playback.venue,
            facts: playback.events,
            curve: playback.curve,
            baseline: playback.baseline,
            attribution: None,
            position_cycles: None,
        };
        match completed.verify_selected(&self.request, &*playback.policy, selection)? {
            VerifiedPlayback::Plain => (),
            VerifiedPlayback::Attribution(window) => completed.attribution = Some(window),
            VerifiedPlayback::PositionCycles(cycles) => completed.position_cycles = Some(cycles),
        }
        Ok(completed)
    }
}

pub struct CompletedCallbackBacktest {
    execution_binding: ExecutionBinding,
    session: CompletedSession,
    venue: CompletedMemoryVenue,
    facts: Vec<Value>,
    curve: Vec<Value>,
    baseline: Value,
    attribution: Option<VerifiedBacktestAttribution>,
    position_cycles: Option<VerifiedBacktestPositionCycles>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct CallbackBacktestSummary {
    pub trade_count: u64,
    pub final_cash: OnlyMoney,
    pub cluster: OnlyClusterId,
    pub cluster_equity: OnlyMoney,
    pub cluster_fees: OnlyMoney,
}

impl CompletedCallbackBacktest {
    pub fn summary(&self) -> Result<CallbackBacktestSummary, Error> {
        let result = self.session.economic_result();
        let currency = boundary(OnlyCurrency::from_record(&result["scope"]["currency"]))?;
        let money = |value: &Value| -> Result<OnlyMoney, Error> {
            let text = value.as_str().ok_or_else(|| err("CALLBACK_RESULT_MONEY"))?;
            boundary(OnlyMoney::new(boundary(text.parse())?, currency.clone()))
        };
        let cluster = self.execution_binding.record()["cluster"]
            .as_str()
            .ok_or_else(|| err("CALLBACK_RESULT_CLUSTER"))?;
        let performance = result["cluster_results"]
            .as_array()
            .and_then(|rows| rows.iter().find(|row| row["cluster"] == cluster))
            .map(|row| &row["cluster_performance"])
            .filter(|performance| performance["authority"] == "STRATEGY_LEDGER")
            .ok_or_else(|| err("CALLBACK_RESULT_CLUSTER"))?;
        Ok(CallbackBacktestSummary {
            trade_count: result["execution"]["trade_count"]
                .as_u64()
                .ok_or_else(|| err("CALLBACK_RESULT_TRADE_COUNT"))?,
            final_cash: money(&result["final_account"]["cash"])?,
            cluster: boundary(cluster.parse())?,
            cluster_equity: money(&performance["summary"]["equity"])?,
            cluster_fees: money(&performance["summary"]["fees"])?,
        })
    }

    pub fn binding(&self) -> &RunBinding {
        self.session.binding()
    }
    pub fn execution_binding(&self) -> &ExecutionBinding {
        &self.execution_binding
    }
    pub fn session(&self) -> &CompletedSession {
        &self.session
    }
    pub fn venue(&self) -> &CompletedMemoryVenue {
        &self.venue
    }
    pub fn execution_facts(&self) -> &[Value] {
        &self.facts
    }
    pub fn close_curve(&self) -> &[Value] {
        &self.curve
    }
    pub fn baseline(&self) -> &Value {
        &self.baseline
    }

    pub fn attribution_window(&self) -> Option<&VerifiedBacktestAttribution> {
        self.attribution.as_ref()
    }

    pub fn position_cycles(&self) -> Option<&VerifiedBacktestPositionCycles> {
        self.position_cycles.as_ref()
    }

    pub fn verify(
        &self,
        request: &BacktestRequest<'_>,
        policy: &dyn NextOpenPolicy,
    ) -> Result<(), Error> {
        self.verify_selected(request, policy, PlaybackSelection::Plain)
            .map(|_| ())
    }

    fn verify_selected(
        &self,
        request: &BacktestRequest<'_>,
        policy: &dyn NextOpenPolicy,
        selection: PlaybackSelection<'_>,
    ) -> Result<VerifiedPlayback, Error> {
        verify_callback_backtest_selected(
            request,
            policy,
            self.execution_binding.record(),
            self.binding(),
            &self.facts.iter().collect::<Vec<_>>(),
            &self.curve.iter().collect::<Vec<_>>(),
            self.session.economic_result(),
            self.session.equity_points(),
            &self.baseline,
            VenueEvidence::Local(&self.venue),
            selection,
        )
    }
}

/// 使用冻结回调及因子重新计算决策，并核验原始券商事实和经济结果。
#[allow(clippy::too_many_arguments)]
pub fn verify_callback_backtest(
    request: &BacktestRequest<'_>,
    policy: &dyn NextOpenPolicy,
    execution_binding: &ExecutionBinding,
    run: &RunBinding,
    facts: &[&Value],
    curve: &[&Value],
    economic_result: &Value,
    equity_points: &[Value],
    baseline: &Value,
    venue: &CompletedMemoryVenue,
) -> Result<(), Error> {
    verify_callback_backtest_selected(
        request,
        policy,
        execution_binding.record(),
        run,
        facts,
        curve,
        economic_result,
        equity_points,
        baseline,
        VenueEvidence::Local(venue),
        PlaybackSelection::Plain,
    )
    .map(|_| ())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn verify_callback_backtest_selected(
    request: &BacktestRequest<'_>,
    policy: &dyn NextOpenPolicy,
    execution_binding: &Value,
    run: &RunBinding,
    facts: &[&Value],
    curve: &[&Value],
    economic_result: &Value,
    equity_points: &[Value],
    baseline: &Value,
    venue: VenueEvidence<'_>,
    selection: PlaybackSelection<'_>,
) -> Result<VerifiedPlayback, Error> {
    let (binding, model, callback) = request.prepare(policy)?;
    if execution_binding != binding.record() || run.record() != request.spec.binding.record() {
        return Err(err("CALLBACK_RUN_BINDING"));
    }
    let mut replay = request.replay.genesis();
    let mut engine = callback.engine(replay.panel.instrument_ids().to_vec())?;
    let mut unused = FactorReplay;
    let decide = CallbackDecision {
        callback,
        run: run.fingerprint(),
        precision: model.quantity.precision(),
    };
    verify_playback(
        request.inputs,
        &binding,
        policy,
        facts,
        curve,
        economic_result,
        equity_points,
        baseline,
        venue,
        run,
        selection,
        |row, input, _, in_sample, working| {
            let Some(TradingEvent::Market(bar)) = replay.next_event()? else {
                return Err(err("CALLBACK_INPUT_EXHAUSTED"));
            };
            let outcome = engine.advance::<FiniteCallback<'_>, _>(&bar, None, &mut unused)?;
            let factors = engine.named_values(&outcome.values()[0])?;
            let book = working.current_exposure_book()?;
            require_no_active_orders(book)?;
            let account = account_at(
                &model.cluster,
                bar.timestamp(),
                &working.account_snapshot()?,
                book,
            )?;
            let (close, _) = decide.evaluate(row, input, &factors, &account, in_sample)?;
            Ok((close.raw, close.policy))
        },
    )
}

struct FactorReplay;

impl ExecutionPort for FactorReplay {
    fn account(&self, _: &OnlyTimestamp) -> Result<ReadonlyAccountState, Error> {
        Err(err("CALLBACK_FACTOR_REPLAY"))
    }
    fn submit(
        &mut self,
        _: &OrderIntent,
        _: &OnlyTimestamp,
    ) -> Result<crate::trading::Submission, Error> {
        Err(err("CALLBACK_FACTOR_REPLAY"))
    }
    fn observe_venue(&mut self, _: &Fact) -> Result<(), Error> {
        Err(err("CALLBACK_FACTOR_REPLAY"))
    }
}
