//! 适配 Runtime 已验证的策略和场所端口。观察器只记录实际收到的决定和事件。
use super::{Result, Run, checked, curve, require};
use onlyalpha_broker::digest;
use onlyalpha_domain::{
    base::OnlyDomainModel,
    enums::OnlyOrderSide,
    execution::OnlyOrderRequest,
    instrument::OnlyInstrument,
    market_rules::OnlyStaticLimitRules,
    numeric::only_multiply,
    strategy::{OrderIntent, ReadonlyAccountState},
    time::OnlyTimestamp,
    value::OnlyMoney,
};
use onlyalpha_json::{Value, json};
use onlyalpha_runtime::{
    Error, EventOutcome, OnlyAlphaRuntime, TradingEvent, TradingRunState,
    trading::backtest::{PerpetualBacktestRequest, SpotLimitBacktestRequest},
};
use onlyalpha_strategy::callback::{
    InstrumentDecision, NativeInstrumentStrategy, OpenOrder, OpenOrderStatus, StrategyFactors,
};
use std::sync::Mutex;

// 模拟现货政策只在已核验的双向限价与零费用模型内适用。冻结规则由域模型验证。
pub(super) fn admit(
    rules: &OnlyStaticLimitRules,
    instrument: &OnlyInstrument,
    order: &OnlyOrderRequest,
    at: &OnlyTimestamp,
) -> Result<Value> {
    let spec = instrument.specification();
    let price = order.price().as_ref().ok_or("MINUTE_PRICE")?;
    let qty = order.quantity().as_ref().ok_or("MINUTE_QUANTITY")?;
    require(
        spec.instrument_id() == order.instrument_id()
            && spec.instrument_id() == rules.instrument_id()
            && spec.tick_size().value() == rules.price_tick()
            && spec.step_size().value() == rules.quantity_step()
            && spec.contract_multiplier().value() == rules.multiplier()
            && checked(spec.validates_price(price))?
            && checked(spec.validates_quantity(qty))?
            && checked(rules.validates_at(price, qty, checked(at.to_datetime_exact())?))?,
        "MINUTE_LIMIT_ADMISSION",
    )?;
    let principal = match order.side() {
        OnlyOrderSide::Buy => checked(OnlyMoney::new(
            checked(only_multiply(qty.value(), price.value()))?,
            spec.quote_currency().clone(),
        ))?,
        OnlyOrderSide::Sell => checked(OnlyMoney::new(
            qty.value().clone(),
            spec.base_currency().as_ref().ok_or("MINUTE_BASE")?.clone(),
        ))?,
    };
    let request = order.to_record();
    let request_digest = digest(&request);
    let source_ref = format!(
        "SPOT-LIMIT-MODEL-{}",
        digest(&json!([
            rules.content_fingerprint(),
            request_digest,
            at.to_record()
        ]))
    );
    Ok(
        json!({"schema_version":1,"request":request,"principal":principal.to_record(),"fee_budget":[],
        "market":{"schema_version":1,"verdict":"ACCEPT","source_ref":source_ref,"request_digest":request_digest}}),
    )
}

fn intent_record(intent: &OrderIntent) -> Value {
    json!({"instrument":intent.instrument().to_string(),"side":intent.side().as_str(),
        "type":intent.order_type().as_str(),"quantity":intent.quantity().or_else(||intent.contract_quantity()).map(ToString::to_string),
        "price":intent.limit_price().map(ToString::to_string),"time_in_force":intent.time_in_force().as_str(),
        "execution":intent.execution_intent().map(OnlyDomainModel::to_record),"reason":intent.reason_code()})
}

fn observation(
    factors: &StrategyFactors,
    account: &ReadonlyAccountState,
    orders: &[OpenOrder],
    decision: &InstrumentDecision,
    intent: Option<&OrderIntent>,
) -> Result<Value> {
    let close = checked(factors.get("close"))?.ok_or("MINUTE_FACTOR")?;
    let positions=account.positions().iter().map(|p|json!({"instrument":p.instrument().to_string(),"side":p.side().as_str(),
        "quantity":p.quantity().to_string(),"average_cost":p.average_cost().map(ToString::to_string)})).collect::<Vec<_>>();
    let orders=orders.iter().map(|o|json!({"request_id":o.request_id.to_string(),"instrument":o.instrument.to_string(),
        "side":o.side.as_str(),"status":match o.status {OpenOrderStatus::Known(s)=>s.as_str(),OpenOrderStatus::Unknown=>"UNKNOWN"},
        "filled_quantity":o.filled_quantity.to_string(),"remaining_quantity":o.remaining_quantity.as_ref().map(ToString::to_string)})).collect::<Vec<_>>();
    Ok(
        json!({"timestamp_ns":account.timestamp().to_record()["unix_nanos"],"close":close.to_string(),
        "decision":{"reason":decision.reason(),"target_quantity":decision.quantity().map(ToString::to_string)},
        "intent":intent.map(intent_record),"open_orders":orders,"account":{"cash_available":account.cash_available().to_string(),
        "total_equity":account.total_equity().to_string(),"positions":positions}}),
    )
}

pub(super) fn run(run: &Run<'_>, strategy: &NativeInstrumentStrategy) -> Result<Value> {
    let engine = checked(OnlyAlphaRuntime::new())?;
    let records = run.replay.inputs().records();
    let mut outcomes = Vec::with_capacity(records.len());
    let consume = |event: &TradingEvent, outcome: EventOutcome| -> std::result::Result<(), Error> {
        if let TradingEvent::Market(market) = event {
            let EventOutcome::Market(bar) = outcome else {
                return Err(Error("MINUTE_MARKET_OUTCOME".into()));
            };
            let [values] = bar.values() else {
                return Err(Error("MINUTE_INSTRUMENT_COUNT".into()));
            };
            let [Some(close)] = values.as_slice() else {
                return Err(Error("MINUTE_FACTOR_COUNT".into()));
            };
            if bar.timestamp() != market.timestamp()
                || bar.intents().len() > 1
                || bar.decision_block().is_some()
            {
                return Err(Error("MINUTE_DECISION_BLOCK".into()));
            }
            outcomes.push((
                bar.timestamp().clone(),
                // Runtime 将算子列无损转换为策略的规范十进制，去掉 Q12 的尾零。
                close.normalized().to_plain_string(),
                bar.intents()
                    .first()
                    .map(|item| intent_record(item.intent())),
            ));
        }
        Ok(())
    };
    let (session, trace, checkpoint, mut decisions) = if let Some(policy) = &run.policy {
        let venue_source = digest(&run.venue_source);
        let mut task = checked(engine.backtest_spot_limits(
            SpotLimitBacktestRequest {
                replay: &run.replay,
                calendar: &run.calendar,
                configuration: &run.configuration,
                binding: &run.binding,
                strategy,
                factors: &run.factors,
                policy,
                venue_config: &run.model["venue_config"],
                venue_source: &venue_source,
                terminal_at: run.terminal_at,
            },
            |rules, order, at| admit(rules, &run.instrument, order, at).map_err(Error),
        ))?;
        require(
            matches!(checked(task.run(consume))?, TradingRunState::Drained),
            "MINUTE_SPOT_DRAIN",
        )?;
        let decisions = task
            .decisions()
            .iter()
            .map(|row| {
                let mut item = observation(
                    &row.factors,
                    &row.account,
                    &row.open_orders,
                    &row.decision,
                    row.intent.as_ref(),
                )?;
                item["decision"]["identity"] = json!(row.decision_identity);
                Ok(item)
            })
            .collect::<Result<Vec<_>>>()?;
        let (checkpoint, pin) = checked(task.spot_replay_checkpoint())?;
        let (session, venue) = checked(task.finish())?;
        let mut retained = json!({"sha256":pin});
        retained["body"] = checkpoint;
        (
            session,
            checked(venue.spot_source_trace())?,
            retained,
            decisions,
        )
    } else {
        let observed = Mutex::new(Vec::with_capacity(records.len()));
        let observe = |factors: &StrategyFactors,
                       account: &ReadonlyAccountState,
                       orders: &[OpenOrder],
                       decision: &InstrumentDecision| {
            let item = observation(factors, account, orders, decision, decision.order_intent())
                .map_err(Error)?;
            observed
                .lock()
                .map_err(|_| Error("MINUTE_OBSERVATION".into()))?
                .push(item);
            Ok(())
        };
        let mut task = checked(engine.backtest_perpetual_observed(
            PerpetualBacktestRequest {
                replay: &run.replay,
                calendar: &run.calendar,
                configuration: &run.configuration,
                binding: &run.binding,
                strategy,
                factors: &run.factors,
                venue_config: &run.model["venue_config"],
                terminal_at: run.terminal_at,
                clock_steps: &[],
            },
            &observe,
        ))?;
        require(
            matches!(checked(task.run(consume))?, TradingRunState::Drained),
            "MINUTE_USDM_DRAIN",
        )?;
        let (session, venue) = checked(task.finish())?;
        (
            session,
            checked(venue.funding_source_trace())?,
            Value::Null,
            checked(observed.into_inner())?,
        )
    };
    require(
        records.len() == decisions.len() && outcomes.len() == records.len(),
        "MINUTE_CALLBACK_COUNT",
    )?;
    for ((row, input), (at, close, intent)) in decisions.iter_mut().zip(records).zip(outcomes) {
        require(
            row["timestamp_ns"] == at.to_record()["unix_nanos"],
            "MINUTE_CALLBACK_TIME",
        )?;
        require(row["close"] == close, "MINUTE_CALLBACK_FACTOR")?;
        require(
            row["intent"] == intent.unwrap_or(Value::Null),
            "MINUTE_CALLBACK_INTENT",
        )?;
        row["input_identity"] = json!(input.identity());
    }
    let (bytes, trace_digest) = trace;
    let mut facts = json!({"broker_trace":checked(String::from_utf8(bytes))?,"trace_sha256":trace_digest,
        "account_checkpoint":session.account_checkpoint(),"funding":session.state()["execution"]["perpetual"]["funding"]});
    facts["spot_checkpoint"] = checkpoint;
    facts["inputs"] = Value::Array(session.facts().iter().map(|e| e.input().clone()).collect());
    let mut proof = json!({"definition":run.definition.to_record(),"binding":run.binding.record(),"configuration":run.configuration.record()});
    proof["observations"] = Value::Array(decisions);
    let curve = curve::close_curve(run, &facts, session.equity_points())?;
    let mut out = json!({"economic_result":session.economic_result()});
    out["execution_facts"] = facts;
    out["causal_evidence"] = proof;
    out["close_curve"] = curve;
    Ok(out)
}
