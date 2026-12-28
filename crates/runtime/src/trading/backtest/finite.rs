use super::{
    BacktestAttributionSelection, Error, ExecutionBinding, Inputs, MarketInput, NextOpenPolicy,
    OpeningInput, VerifiedBacktestAttribution, VerifiedBacktestCycleClose,
    VerifiedBacktestCycleFill, VerifiedBacktestPositionCycles, amount,
    attribution::AttributionCapture,
    boundary,
    completion::VenueEvidence,
    err, fields, hash,
    memory_venue::open_actor,
    next_open::{FillOperation, NextOpenModel, context},
    sha, text,
    trading::{BarOperation, bar_request},
};
use crate::{
    RunBinding,
    trading::finite_owner::{account_at, check_open_position, require_no_active_orders},
};
use onlyalpha_broker::{
    ApplicationReceipt, ApplicationStatus, BrokerCommand, Fact, FiniteRuntimeReader, OrderView,
    Scope, SimulationIntent,
};
use onlyalpha_broker_virtual::MemoryVirtualActor;
use onlyalpha_domain::{
    base::OnlyDomainModel,
    fee::{OnlyOrderFeeEstimate, OnlyOrderFeePolicyBinding, OnlyOrderFundingPlan},
    numeric::{only_divide, only_quantize, only_subtract},
    value::{OnlyPrice, OnlyQuantity},
};
use onlyalpha_execution::{CashFillObservation, ReplayCheck, WorkingState, WorkingStep};
use serde_json::{Value, json};

pub(super) enum PlaybackSelection<'a> {
    Plain,
    Attribution(&'a BacktestAttributionSelection),
    PositionCycles,
}

impl PlaybackSelection<'_> {
    pub(super) fn validate_binding(&self, binding: &ExecutionBinding) -> Result<(), Error> {
        if binding.record()["configuration"]["schema_version"] == 5 && !matches!(self, Self::Plain)
        {
            return Err(err("EXECUTION_NEXT_OPEN_ATTRIBUTION_UNSUPPORTED"));
        }
        Ok(())
    }
}

pub(super) enum VerifiedPlayback {
    Plain,
    Attribution(Box<VerifiedBacktestAttribution>),
    PositionCycles(Box<VerifiedBacktestPositionCycles>),
}

#[derive(Default)]
struct PositionCycleCapture {
    fills: Vec<(u64, CashFillObservation)>,
    closes: Vec<VerifiedBacktestCycleClose>,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn verify_playback(
    inputs: &Inputs,
    execution_binding: &ExecutionBinding,
    policy: &dyn NextOpenPolicy,
    facts: &[&Value],
    curve: &[&Value],
    economic_result: &Value,
    equity_points: &[Value],
    analytical_baseline: &Value,
    venue: VenueEvidence<'_>,
    run: &RunBinding,
    selection: PlaybackSelection<'_>,
    mut decide: impl FnMut(
        usize,
        &MarketInput,
        bool,
        bool,
        &WorkingState,
    ) -> Result<(Value, Value), Error>,
) -> Result<VerifiedPlayback, Error> {
    let frozen = execution_binding.record();
    let settings = &frozen["policy_settings"];
    let configuration = &settings["execution"];
    if run.record()["execution"] != execution_binding.fingerprint()
        || run.record()["configuration"] != hash(configuration)
        || run.record()["input_pin"] != inputs.fingerprint()
        || frozen["resolver"] != policy.binding()
        || frozen["configuration"] != *configuration
    {
        return Err(err("FINITE_RUN_BINDING"));
    }
    let mut profiles = configuration["profiles"]
        .as_object()
        .ok_or_else(|| err("FINITE_PROFILE"))?
        .iter();
    let (cluster, profile) = profiles.next().ok_or_else(|| err("FINITE_PROFILE"))?;
    if settings["schema_version"] != 2 || profiles.next().is_some() {
        return Err(err("FINITE_PROFILE"));
    }
    let rows = inputs.records();
    let first = rows.first().ok_or_else(|| err("FINITE_INPUTS"))?;
    let initial = economic_result["run"]["initial_time"]["unix_nanos"]
        .as_i64()
        .filter(|ns| *ns >= 0)
        .ok_or_else(|| err("FINITE_INITIAL_TIME"))?;
    let initial_text = initial.to_string();
    if frozen["initial_ns"] != initial_text.as_str() || frozen["cluster"] != cluster.as_str() {
        return Err(err("FINITE_RUN_BINDING"));
    }
    selection.validate_binding(execution_binding)?;
    let model = NextOpenModel::new(settings, policy.binding(), initial.into(), cluster)?;
    let final_ns = i64::try_from(&model.end).map_err(|_| err("FINITE_END_TIME"))?;
    let mut transcript = Transcript {
        facts,
        fact_index: 0,
        execution: array(&economic_result["facts"])?,
        execution_index: 0,
        working: if configuration["schema_version"] == 5 {
            WorkingState::for_next_open(
                configuration.clone(),
                run.record(),
                frozen,
                &inputs.fingerprint(),
                &model.binding(),
            )?
        } else {
            WorkingState::for_run(configuration.clone(), run.fingerprint())?
        },
        venue: VenueCursor::new(configuration, &frozen["venue"])?,
        position_cycles: matches!(selection, PlaybackSelection::PositionCycles)
            .then(PositionCycleCapture::default),
    };
    let mut equity = EquityCursor::new(
        equity_points,
        array(&economic_result["account_equity_timeline"])?,
    )?;
    let binding = json!({"policy":settings,"strategy":{"cluster":cluster,"revision":profile["revision"]},"opening_profile":{"schema_version":1,"kind":"OPEN_CLOSE_V1"}});
    let mut pending = Value::Null;
    let mut sample = None;
    let mut close_rows = curve.iter().copied();
    let mut capture = match selection {
        PlaybackSelection::Attribution(selection) => Some(AttributionCapture::new(selection)),
        _ => None,
    };
    for (row, input) in rows.iter().enumerate() {
        let opening = input.opening();
        let start = opening.event_ns();
        let end = input.event_ns();
        if input.source() != first.source()
            || configuration["instruments"][0]["id"] != input.bar().instrument_id().to_string()
            || start < initial.into()
            || end > model.end
        {
            return Err(err("FINITE_INPUT_BINDING"));
        }
        boundary(transcript.venue.actor.on_open(
            input.sequence(),
            boundary(i64::try_from(&start))?,
            opening.instrument_id(),
            opening.price(),
        ))?;
        verify_opening(&model, policy, &opening, &pending, &mut transcript)?;
        boundary(transcript.venue.actor.on_bar(input.sequence(), input.bar()))?;
        let book = transcript.working.current_exposure_book()?;
        let held = super::trading::native_bar_has_exposure(book)?;
        let valuation = held
            .then(|| verify_mark(input, &binding, &mut equity, &mut transcript))
            .transpose()?;
        let in_sample = start >= model.start && start < model.end;
        let (raw_signal, close) = decide(row, input, held, in_sample, &transcript.working)?;
        let market_identity = input.identity();
        let bar = transcript.next("BAR")?;
        if fields(
            bar,
            &["input_identity", "source_sequence", "raw_signal", "policy"],
        )
        .is_err()
            || bar["input_identity"] != market_identity
            || bar["source_sequence"] != input.sequence()
            || bar["raw_signal"] != raw_signal
            || bar["policy"] != close
        {
            return Err(err("FINITE_BAR"));
        }
        pending = close["signal"].clone();
        if in_sample {
            let prefix = transcript.execution_index;
            let point = equity.at(prefix)?;
            let expected = json!({"bar_start_ns":start.to_string(),"bar_end_ns":end.to_string(),"execution_prefix":prefix,"nav":point["nav"],"high_water_mark":point["high_water_mark"],"drawdown":point["drawdown"],"account_sequence":point["account_sequence"]});
            if close_rows.next() != Some(&expected) {
                return Err(err("FINITE_CLOSE_CURVE"));
            }
            if let Some(capture) = &mut capture {
                capture.observe(
                    input,
                    market_identity,
                    transcript.fact_index,
                    valuation.as_ref(),
                    &transcript.working,
                    point,
                )?;
            }
            if let Some(cycles) = &mut transcript.position_cycles {
                cycles.closes.push(VerifiedBacktestCycleClose {
                    ordinal: u64::try_from(transcript.fact_index)
                        .map_err(|_| err("FINITE_POSITION_CYCLE_EVENT_ORDER"))?,
                    execution_prefix: transcript.working.sequence(),
                    input: input.clone(),
                    allocation: transcript.working.cash_allocation_snapshot()?,
                });
            }
            sample = Some((sample.map_or(input, |(first, _)| first), input));
        }
    }
    let signal = if pending.is_null() {
        Value::Null
    } else {
        json!({"status":"CANCELLED","reason":"INPUT_EXHAUSTED","signal":pending})
    };
    if *transcript.next("END")?
        != json!({"schema_version":1,"signal":signal,"cancelled_orders":[],"holdings":"RETAINED_AT_LAST_CLOSE"})
        || transcript.fact_index != facts.len()
        || transcript.execution_index != transcript.execution.len()
        || close_rows.next().is_some()
    {
        return Err(err("FINITE_END"));
    }
    boundary(transcript.venue.actor.advance(final_ns))?;
    venue.verify(&boundary(transcript.venue.actor.finish())?)?;
    let inputs = || transcript.execution.iter().map(|f| &f["input"]);
    let mut selected_attribution = None;
    let mut selected_cycles = None;
    let checkpoint = match venue {
        VenueEvidence::Retained(evidence) => Some(&evidence["account_checkpoint"]),
        VenueEvidence::Local(_) => None,
    };
    let matches = |replay: onlyalpha_execution::CompletedWorkingState| {
        replay.result() == economic_result
            && replay.equity_points() == equity_points
            && checkpoint.is_none_or(|value| replay.account_checkpoint() == value)
    };
    let consistent = if let Some(capture) = capture {
        let [(start, start_owner), (end, end_owner)] = capture.finish()?;
        let (replay, owners) = transcript.working.finish_with_attribution(
            &inputs().cloned().collect::<Vec<_>>(),
            run.record(),
            initial,
            final_ns,
            start_owner,
            end_owner,
        )?;
        selected_attribution = Some(([start, end], owners));
        matches(replay)
    } else if let Some(capture) = transcript.position_cycles.take() {
        let (ordinals, observations): (Vec<_>, Vec<_>) = capture.fills.into_iter().unzip();
        let (replay, fills) = transcript.working.finish_with_cash_position_fills(
            &inputs().cloned().collect::<Vec<_>>(),
            run.record(),
            initial,
            final_ns,
            observations,
        )?;
        if ordinals.len() != fills.len() {
            return Err(err("FINITE_POSITION_CYCLE_EVENT_ORDER"));
        }
        let fills = ordinals
            .into_iter()
            .zip(fills)
            .map(|(ordinal, execution)| VerifiedBacktestCycleFill { ordinal, execution })
            .collect();
        selected_cycles = Some((fills, capture.closes));
        matches(replay)
    } else {
        transcript.working.matches_replay(
            &inputs().collect::<Vec<_>>(),
            run.record(),
            initial,
            final_ns,
            ReplayCheck {
                result: economic_result,
                points: equity_points,
                checkpoint,
            },
            None,
        )?
    };
    if !consistent {
        return Err(err("FINITE_ECONOMIC_REPLAY"));
    }
    let (first, last) = sample.ok_or_else(|| err("FINITE_SAMPLE_WINDOW"))?;
    verify_baseline(&model, policy, first, last, analytical_baseline)?;
    if let Some((witnesses, owners)) = selected_attribution {
        return VerifiedBacktestAttribution::from_verified_playback(
            witnesses,
            owners,
            run,
            settings,
            economic_result,
            facts,
        )
        .map(Box::new)
        .map(VerifiedPlayback::Attribution);
    }
    if let Some((fills, closes)) = selected_cycles {
        let start = i128::try_from(&model.start).map_err(|_| err("FINITE_SAMPLE_WINDOW"))?;
        return VerifiedBacktestPositionCycles::from_verified_playback(
            run,
            settings,
            cluster,
            [start, i128::from(final_ns)],
            fills,
            closes,
        )
        .map(Box::new)
        .map(VerifiedPlayback::PositionCycles);
    }
    Ok(VerifiedPlayback::Plain)
}

struct Transcript<'a> {
    facts: &'a [&'a Value],
    fact_index: usize,
    execution: &'a [Value],
    execution_index: usize,
    working: WorkingState,
    venue: VenueCursor,
    position_cycles: Option<PositionCycleCapture>,
}

impl<'a> Transcript<'a> {
    fn next(&mut self, family: &str) -> Result<&'a Value, Error> {
        let row = *self
            .facts
            .get(self.fact_index)
            .ok_or_else(|| err("FINITE_EVENT_MISSING"))?;
        fields(row, &["schema_version", "sequence", "family", "body"])?;
        self.fact_index += 1;
        if row["schema_version"] != 1
            || row["sequence"] != self.fact_index
            || row["family"] != family
        {
            return Err(err("FINITE_EVENT_ORDER"));
        }
        Ok(&row["body"])
    }

    fn peek_execution(&self) -> Result<&'a Value, Error> {
        self.execution
            .get(self.execution_index)
            .map(|row| &row["input"])
            .ok_or_else(|| err("FINITE_EXECUTION_MISSING"))
    }

    fn consume_execution(&mut self, expected: &Value) -> Result<WorkingStep, Error> {
        let body = self.next("EXECUTION")?;
        let fact = self
            .execution
            .get(self.execution_index)
            .ok_or_else(|| err("FINITE_EXECUTION_MISSING"))?;
        self.execution_index += 1;
        // 两份事实各自核对完整字段和原始输入，避免为比较复制两次执行输入。
        let transaction = format!("ETX-{}", hash(expected));
        let matches_execution = |row: &Value| {
            row["sequence"] == self.execution_index
                && row["transaction"] == transaction
                && &row["input"] == expected
        };
        if fields(fact, &["sequence", "transaction", "input"]).is_err()
            || !matches_execution(fact)
            || fields(
                body,
                &["schema_version", "sequence", "transaction", "input"],
            )
            .is_err()
            || body["schema_version"] != 1
            || !matches_execution(body)
        {
            return Err(err("FINITE_EXECUTION_RELATION"));
        }
        let before = (self.position_cycles.is_some() && expected["op"] == "FILL")
            .then(|| self.working.cash_fill_before(expected))
            .transpose()?;
        let step = if let Some(record) = expected.get("broker_record") {
            let fact = boundary(Fact::decode(record))?;
            let observed = boundary(
                self.venue
                    .actor
                    .broker()
                    .original()
                    .observed(fact.identity()),
            )?;
            let evidence = self.working.check_cash_observation(expected, &observed)?;
            self.working.apply_verified(expected, evidence)?
        } else {
            self.working.apply(expected)?
        };
        if let (Some(before), Some(cycles)) = (before, &mut self.position_cycles) {
            let ordinal = u64::try_from(self.fact_index)
                .map_err(|_| err("FINITE_POSITION_CYCLE_EVENT_ORDER"))?;
            let fill = self.working.cash_fill_after(before, &step)?;
            cycles.fills.push((ordinal, fill));
        }
        Ok(step)
    }
}

/// 核验时只向模拟场所提供原冻结行情和已由经济 owner 重建的应用步骤。
/// 管道中的命令、回报和摘要都不能驱动这个场所。
struct VenueCursor {
    scope: Scope,
    actor: MemoryVirtualActor,
}

impl VenueCursor {
    fn new(configuration: &Value, venue: &Value) -> Result<Self, Error> {
        let (scope, actor) = open_actor(
            configuration,
            text(&venue["artifact"])?,
            &venue["settings"],
            text(&venue["source"])?,
        )?;
        Ok(Self { scope, actor })
    }

    fn dispatch(
        &mut self,
        admitted: &WorkingStep,
        client: &Value,
        cause: &str,
    ) -> Result<[(String, Value); 2], Error> {
        let payload = &admitted.input()["payload"];
        let command = boundary(BrokerCommand::decode(&json!({
            "schema_version": 1,
            "scope": self.scope.record(),
            "operation": "SUBMIT",
            "command_id": format!("SUBMIT-{cause}"),
            "order": payload["order"],
            "client": client,
            "request": payload["request"],
        })))?;
        boundary(self.actor.dispatch(&ReplayStep(admitted), &command))?;
        let count = boundary(self.actor.publish())?;
        let [accepted, trade] = self.actor.pending() else {
            return Err(err("FINITE_VENUE_BIRTH"));
        };
        let acceptance = accepted.record();
        let fill = trade.record();
        if count != 2 || acceptance["kind"] != "ACCEPTED" || fill["kind"] != "TRADE" {
            return Err(err("FINITE_VENUE_BIRTH"));
        }
        Ok([
            (accepted.identity().into(), acceptance),
            (trade.identity().into(), fill),
        ])
    }

    fn acknowledge(&mut self, identity: &str, applied: &WorkingStep) -> Result<(), Error> {
        boundary(self.actor.acknowledge(&ReplayStep(applied), identity))
    }
}

struct ReplayStep<'a>(&'a WorkingStep);

impl FiniteRuntimeReader for ReplayStep<'_> {
    fn simulation_intent(
        &self,
        command: &BrokerCommand,
    ) -> Result<SimulationIntent, onlyalpha_broker::Error> {
        let input = self.0.input();
        if input["op"] != "ADMIT"
            || input["payload"]["request"] != command.record()["request"]
            || input["payload"]["order"] != command.order()
        {
            return Err(onlyalpha_broker::Error::new("FINITE_DISPATCH_RELATION"));
        }
        SimulationIntent::new(
            command.clone(),
            format!("ETX-{}", self.0.input_fingerprint()),
            self.0.payload_fingerprint().into(),
            &input["time"],
        )
    }

    fn simulation_receipt(
        &self,
        fact: &Fact,
    ) -> Result<Option<ApplicationReceipt>, onlyalpha_broker::Error> {
        let input = self.0.input();
        if input["broker_record"] != fact.record() {
            return Err(onlyalpha_broker::Error::new("FINITE_APPLICATION_RECEIPT"));
        }
        ApplicationReceipt::new(
            fact,
            format!("ETX-{}", self.0.input_fingerprint()),
            self.0.payload_fingerprint().into(),
            ApplicationStatus::Applied,
        )
        .map(Some)
    }

    fn simulation_order(
        &self,
        _: &BrokerCommand,
    ) -> Result<Option<OrderView>, onlyalpha_broker::Error> {
        Err(onlyalpha_broker::Error::new("FINITE_ORDER_UNAVAILABLE"))
    }
}

struct EquityCursor<'a> {
    points: &'a [Value],
    timeline: &'a [Value],
    index: usize,
}

impl<'a> EquityCursor<'a> {
    fn new(points: &'a [Value], timeline: &'a [Value]) -> Result<Self, Error> {
        if points.len() != timeline.len()
            || points.first().and_then(|v| v["execution_prefix"].as_u64()) != Some(0)
        {
            return Err(err("FINITE_EQUITY_POINTS"));
        }
        for (index, point) in points.iter().enumerate() {
            fields(
                point,
                &[
                    "execution_prefix",
                    "account_sequence",
                    "nav",
                    "high_water_mark",
                    "drawdown",
                ],
            )?;
            let prefix = point["execution_prefix"]
                .as_u64()
                .ok_or_else(|| err("FINITE_EQUITY_PREFIX"))?;
            if point["account_sequence"] != index
                || !point["nav"].is_string()
                || !point["high_water_mark"].is_string()
                || (!point["drawdown"].is_null() && !point["drawdown"].is_string())
                || (index > 0
                    && points[index - 1]["execution_prefix"]
                        .as_u64()
                        .is_none_or(|p| p > prefix))
            {
                return Err(err("FINITE_EQUITY_POINTS"));
            }
        }
        Ok(Self {
            points,
            timeline,
            index: 0,
        })
    }

    fn at(&mut self, prefix: usize) -> Result<&'a Value, Error> {
        let prefix = prefix as u64;
        while self
            .points
            .get(self.index + 1)
            .and_then(|point| point["execution_prefix"].as_u64())
            .is_some_and(|n| n <= prefix)
        {
            self.index += 1;
        }
        let point = &self.points[self.index];
        if point["execution_prefix"]
            .as_u64()
            .is_none_or(|n| n > prefix)
        {
            return Err(err("FINITE_EQUITY_PREFIX"));
        }
        Ok(point)
    }

    fn account_entry(&self, point: &Value) -> Result<&'a Value, Error> {
        self.timeline
            .get(self.index)
            .filter(|row| row["account_sequence"] == point["account_sequence"])
            .ok_or_else(|| err("FINITE_ACCOUNT_SNAPSHOT"))
    }
}

fn verify_opening(
    model: &NextOpenModel,
    policy: &dyn NextOpenPolicy,
    opening: &OpeningInput,
    pending: &Value,
    transcript: &mut Transcript<'_>,
) -> Result<(), Error> {
    if pending.is_null() {
        if *transcript.next("OPEN")? != json!({"status":"NO_PENDING"}) {
            return Err(err("FINITE_OPEN"));
        }
        return Ok(());
    }
    let (price, ctx) = model.opening_terms(opening, pending)?;
    let quantity = model.order_quantity(pending)?;
    let book = transcript.working.current_exposure_book()?;
    require_no_active_orders(book)?;
    let at = onlyalpha_domain::time::OnlyTimestamp::from_unix_nanos(opening.event_ns());
    check_open_position(
        &account_at(
            &model.cluster,
            &at,
            &transcript.working.account_snapshot()?,
            book,
        )?,
        opening.instrument_id(),
        text(&pending["side"])?,
        &quantity,
    )?;
    let cause = text(&ctx["cause"])?;
    let identity = opening.identity();
    let request = model.order_request(opening, pending, cause)?;
    let start = transcript.fact_index;
    let output = transcript.facts[start..]
        .iter()
        .take(5)
        .find(|row| row["family"] != "EXECUTION" && row["family"] == "OPEN")
        .map(|row| &row["body"])
        .ok_or_else(|| err("FINITE_OPEN_MISSING"))?;
    let admission = &output["admission"];
    verify_admission(model, &price, &quantity, &request, &ctx, admission)?;
    let at = ctx["time"]
        .as_u64()
        .ok_or_else(|| err("FINITE_OPEN_TIME"))?;
    let preview = transcript
        .working
        .fee_order_preview(&model.cluster, &request, at)?;
    let resolved = policy.admission(&preview, &price, &ctx)?;
    if resolved != *admission {
        return Err(err("FINITE_ADMISSION"));
    }
    let matches_outcome = match text(&output["status"])? {
        "REJECTED" => {
            let reason = text(&output["reason"])?;
            let working = &mut transcript.working;
            let proved = if resolved["accepted"] == false {
                Some(text(&resolved["reason"])?)
            } else {
                let order = text(&preview["order_id"]["value"])?;
                let payload = model.admit_payload(&request, order, cause, &price, &resolved);
                let command =
                    model.request(working.sequence() + 1, &identity, &ctx, "ADMIT", payload);
                let verdict = working.apply(&command).map(drop);
                model
                    .admission_rejection(verdict, &pending["side"], &resolved, || working.state())?
            };
            if proved != Some(reason) {
                return Err(err("FINITE_OPEN_REJECTION"));
            }
            fields(
                output,
                &[
                    "schema_version",
                    "signal",
                    "opening",
                    "execution_price",
                    "admission",
                    "status",
                    "reason",
                ],
            )
            .is_ok()
        }
        "FILLED" if admission["accepted"] == true => {
            let order = text(&preview["order_id"]["value"])?;
            let payload = model.admit_payload(&request, order, cause, &price, admission);
            let admit = model.request(
                transcript.working.sequence() + 1,
                &identity,
                &ctx,
                "ADMIT",
                payload,
            );
            let admitted = transcript.consume_execution(&admit)?;
            let original_order = transcript.working.order(&model.cluster, order)?;
            if original_order["status"] != "SUBMITTED"
                || transcript.working.order_submission(&model.cluster, order)? != "DISPATCHING"
            {
                return Err(err("FINITE_DISPATCH_RELATION"));
            }
            let [(accept, accepted), (trade, traded)] = transcript.venue.dispatch(
                &admitted,
                &original_order["client_order_id"]["value"],
                cause,
            )?;
            let raw_fill = &traded["payload"]["fill"];
            verify_observed_fill(&accepted, raw_fill, &request, opening, &price, &ctx)?;
            let submission = model.request(
                transcript.working.sequence() + 1,
                &identity,
                &ctx,
                "SUBMISSION",
                json!({"schema_version":1,"order":order,"outcome":"DISPATCHED"}),
            );
            transcript.consume_execution(&submission)?;
            let mut acknowledge = model.request(transcript.working.sequence() + 1, &identity, &ctx, "ACCEPT", json!({"schema_version":1,"order":order,"venue_order":accepted["payload"]["venue"]}));
            acknowledge["broker_record"] = accepted;
            let applied = transcript.consume_execution(&acknowledge)?;
            transcript.venue.acknowledge(&accept, &applied)?;

            let snapshot = transcript.working.order(&model.cluster, order)?;
            let mut fill_context = ctx.clone();
            fill_context["trade"] = raw_fill["trade_id"]["value"].clone();
            let evidence = policy.fill(&snapshot, &price, &quantity, &fill_context)?;
            let n = transcript.working.sequence() + 1;
            let fill_payload = model.fill_payload(FillOperation {
                input: opening,
                price: &price,
                context: &fill_context,
                admitted: &admit["payload"],
                evidence: &evidence,
                sequence: n,
                fill: raw_fill,
            })?;
            let mut fill = model.request(n, &identity, &ctx, "FILL", fill_payload);
            fill["broker_record"] = traded;
            let applied = transcript.consume_execution(&fill)?;
            transcript.venue.acknowledge(&trade, &applied)?;
            fields(
                output,
                &[
                    "schema_version",
                    "signal",
                    "opening",
                    "execution_price",
                    "admission",
                    "status",
                    "order",
                    "trade",
                    "economic_evidence",
                    "venue_facts",
                ],
            )
            .is_ok()
                && output["order"] == order
                && output["trade"] == fill_context["trade"]
                && output["economic_evidence"] == evidence
                && matches!(output["venue_facts"].as_array().map(Vec::as_slice),
                    Some([first,second]) if first == &acknowledge["broker_record"] && second == &fill["broker_record"])
        }
        _ => return Err(err("FINITE_OPEN_STATUS")),
    };
    // 必须恰好消费预读的同一行。准入结论、拒因和场所原件已由本次复演逐项重建。
    if !std::ptr::eq(transcript.next("OPEN")?, output)
        || !matches_outcome
        || output["schema_version"] != 1
        || &output["signal"] != pending
        || &output["opening"] != opening.projection()
        || output["execution_price"] != price.to_record()
    {
        return Err(err("FINITE_OPEN"));
    }
    Ok(())
}

fn verify_observed_fill(
    accepted: &Value,
    fill: &Value,
    request: &Value,
    opening: &OpeningInput,
    price: &OnlyPrice,
    ctx: &Value,
) -> Result<(), Error> {
    if fill["venue_order_id"]["value"] != accepted["payload"]["venue"]
        || fill["order_id"]["value"] != accepted["payload"]["order"]
        || fill["quantity"] != request["quantity"]
        || fill["price"] != price.to_record()
        || fill["reference_price"] != opening.price().to_record()
        || fill["ts_event"]["unix_nanos"] != ctx["time"]
    {
        return Err(err("FINITE_VENUE_FILL_RELATION"));
    }
    Ok(())
}

fn verify_admission(
    model: &NextOpenModel,
    price: &OnlyPrice,
    quantity: &OnlyQuantity,
    request: &Value,
    ctx: &Value,
    admission: &Value,
) -> Result<(), Error> {
    if model
        .market_rejection(price, quantity, ctx, admission)?
        .is_some()
    {
        return Ok(());
    }
    let contract = &admission["contract"];
    fields(contract, &["binding", "estimate", "funding"])?;
    let binding = boundary(OnlyOrderFeePolicyBinding::from_record(&contract["binding"]))?;
    let estimate = boundary(OnlyOrderFeeEstimate::from_record(&contract["estimate"]))?;
    let funding = boundary(OnlyOrderFundingPlan::from_record(&contract["funding"]))?;
    let budget = amount(&admission["fee_budget"])?;
    if binding.to_record() != contract["binding"]
        || estimate.to_record() != contract["estimate"]
        || funding.to_record() != contract["funding"]
        || budget.is_negative()
        || contract["binding"]["instrument_id"] != request["instrument_id"]
        || contract["binding"]["bound_at"]["unix_nanos"] != ctx["time"]
    {
        return Err(err("FINITE_ADMISSION_CONTRACT"));
    }
    Ok(())
}

fn verify_mark(
    input: &MarketInput,
    binding: &Value,
    equity: &mut EquityCursor<'_>,
    transcript: &mut Transcript<'_>,
) -> Result<WorkingStep, Error> {
    let retained = transcript.peek_execution()?;
    let position = text(&retained["payload"]["position_evidence"])?;
    sha(position)?;
    let index = transcript.execution_index;
    let before = equity.at(index)?;
    let before_index = equity.index;
    let economic_version = &equity.account_entry(before)?["snapshot"]["economic_version"];
    if !economic_version.is_u64() {
        return Err(err("FINITE_VALUATION_VERSION"));
    }
    let n = index + 1;
    let identity = input.identity();
    let bar = input.bar().to_record();
    let ctx = context(&identity, input.event_ns(), &bar["trading_day"])?;
    let time = ctx["time"]
        .as_u64()
        .ok_or_else(|| err("FINITE_VALUATION_TIME"))?;
    let mark = json!({"schema_version":1,"instrument":input.bar().instrument_id().to_string(),"mark":bar["close"]["value"],"source_ref":format!("BAR-{identity}"),"family":"CLOSED_BAR","version":n,"time":time,"as_of_sequence":n});
    let payload = json!({"schema_version":1,"valuation":format!("VALUATION-{identity}"),"version":n,"position_evidence":position,"economic_version":economic_version,"marks":[mark]});
    let expected = bar_request(
        binding,
        input,
        time,
        index,
        BarOperation {
            kind: "VALUATION",
            payload,
            cause: &identity,
        },
        ctx["day_index"].clone(),
    );
    let step = transcript.consume_execution(&expected)?;
    let after = equity.at(n)?;
    let entry = equity.account_entry(after)?;
    let snapshot = &entry["snapshot"];
    if equity.index != before_index + 1
        || after["execution_prefix"] != n
        || entry["source"] != "VALUATION"
        || entry["provenance"]["upstream_cause"] != step.input_fingerprint()
        || snapshot["valuation_version"] != n
        || snapshot["economic_version"] != *economic_version
        || snapshot["position_evidence"] != position
    {
        return Err(err("FINITE_VALUATION_ACCOUNT_RELATION"));
    }
    Ok(step)
}

fn verify_baseline(
    model: &NextOpenModel,
    policy: &dyn NextOpenPolicy,
    first: &MarketInput,
    last: &MarketInput,
    baseline: &Value,
) -> Result<(), Error> {
    let (price, ctx) = model.baseline_entry(first)?;
    let quote = policy.analytical_entry_quote(&price, &model.quantity, &ctx)?;
    let mut expected = model.retained_baseline(first, last, &quote)?;
    if baseline.get("net_pnl").is_some() || baseline.get("return_since_start").is_some() {
        let initial = amount(&expected["initial_equity"])?;
        let final_equity = amount(&expected["final_equity"])?;
        let net = boundary(only_subtract(&final_equity, &initial))?;
        let rate = boundary(only_divide(&net, &initial))?;
        let quantum = boundary("0.00000001".parse())?;
        expected["net_pnl"] = json!(net.to_string());
        expected["return_since_start"] =
            json!(boundary(only_quantize(&rate, &quantum))?.to_string());
    }
    if *baseline != expected {
        return Err(err("FINITE_BASELINE"));
    }
    Ok(())
}

fn array(value: &Value) -> Result<&[Value], Error> {
    value
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| err("FINITE_ARRAY"))
}

#[cfg(test)]
#[path = "../../tests/finite_verification.rs"]
mod verification_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use onlyalpha_domain::numeric::OnlyDecimal;

    #[test]
    fn finite_amount_accepts_exact_fee_records_at_eight_decimal_places() {
        for fixed in ["0.00000000", "0.00000001", "0.00300000"] {
            let value: OnlyDecimal = fixed.parse().unwrap();
            assert_eq!(amount(&json!(value.to_string())).unwrap(), value);
            assert_eq!(amount(&json!(fixed)).unwrap(), value);
        }
        assert_eq!(
            "0.00000000".parse::<OnlyDecimal>().unwrap().to_string(),
            "0E-8"
        );
    }

    #[test]
    fn finite_amount_rejects_noncanonical_or_unbounded_exponents() {
        for text in ["0e-8", "0E-08", "0E-999999999", "1E+999999999", "1_0"] {
            assert!(amount(&json!(text)).is_err(), "{text}");
        }
    }
}
