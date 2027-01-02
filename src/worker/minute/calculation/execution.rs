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
    InstrumentDecision, NativeInstrumentStrategy, OpenOrder, OpenOrderStatus, StrategyFactor,
    StrategyFactors, canonical_decimal,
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

pub(super) fn intent_record(intent: &OrderIntent) -> Value {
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
    let mut observed = json!({});
    // 与 Runtime 列和复核口径一致。小币种或均值偏离量可能小于 1e-6，不能写成科学记数。
    for (name, factor) in factors.iter() {
        observed[name] = match factor {
            StrategyFactor::Value(value) => {
                Value::String(canonical_decimal(value).ok_or("MINUTE_FACTOR_DECIMAL")?)
            }
            StrategyFactor::Missing(_) => Value::Null,
        };
    }
    let positions=account.positions().iter().map(|p|json!({"instrument":p.instrument().to_string(),"side":p.side().as_str(),
        "quantity":p.quantity().to_string(),"average_cost":p.average_cost().map(ToString::to_string)})).collect::<Vec<_>>();
    let orders=orders.iter().map(|o|json!({"request_id":o.request_id.to_string(),"instrument":o.instrument.to_string(),
        "side":o.side.as_str(),"status":match o.status {OpenOrderStatus::Known(s)=>s.as_str(),OpenOrderStatus::Unknown=>"UNKNOWN"},
        "filled_quantity":o.filled_quantity.to_string(),"remaining_quantity":o.remaining_quantity.as_ref().map(ToString::to_string)})).collect::<Vec<_>>();
    let timestamp_ns = checked(i64::try_from(account.timestamp().unix_nanos()))?;
    let mut row = json!({"timestamp_ns":timestamp_ns,
        "decision":{"reason":decision.reason(),"target_quantity":decision.quantity().map(ToString::to_string)},
        "intent":intent.map(intent_record),"open_orders":orders,"account":{"cash_available":account.cash_available().to_string(),
        "total_equity":account.total_equity().to_string(),"positions":positions}});
    row["factors"] = observed;
    Ok(row)
}

#[test]
fn weighted_observation_keeps_small_decimals_distinct_from_warmup() {
    use onlyalpha_strategy::callback::MissingFactor;
    let factors = StrategyFactors::new(
        [
            (
                "close".into(),
                StrategyFactor::Value("-0.000000000001".parse().unwrap()),
            ),
            (
                "fast".into(),
                StrategyFactor::Value("1.2300".parse().unwrap()),
            ),
            (
                "slow".into(),
                StrategyFactor::Missing(MissingFactor::Warmup),
            ),
        ]
        .into(),
    );
    let account = ReadonlyAccountState::new(
        OnlyTimestamp::from_unix_nanos(1.into()),
        "1".parse().unwrap(),
        "1".parse().unwrap(),
        vec![],
    )
    .unwrap();
    let decision = InstrumentDecision::hold("blend-hold").unwrap();
    let row = observation(&factors, &account, &[], &decision, None).unwrap();
    assert_eq!(
        row["factors"],
        json!({"close":"-0.000000000001","fast":"1.23","slow":null})
    );
    assert!(row.get("close").is_none());
    let single = StrategyFactors::new(
        [(
            "close".into(),
            StrategyFactor::Value("321".parse().unwrap()),
        )]
        .into(),
    );
    let row = observation(&single, &account, &[], &decision, None).unwrap();
    assert_eq!(row["factors"], json!({"close":"321"}));
    assert!(row.get("close").is_none());
}

pub(super) fn run(
    run: Run<'_>,
    strategy: &NativeInstrumentStrategy,
    segment: std::num::NonZeroUsize,
    #[cfg(test)] mut timer: Option<&mut super::Timing>,
) -> Result<(Value, Value)> {
    let engine = checked(OnlyAlphaRuntime::new())?;
    let spot_records = if run.policy.is_some() {
        Some(checked(run.replay.flat())?.inputs().records())
    } else {
        None
    };
    type Outcome = (
        OnlyTimestamp,
        Value,
        Option<Value>,
        Option<String>,
        Option<String>,
    );
    let mean = run.model["entry_point"] == crate::admission::MOVING_AVERAGE_ENTRY;
    // 固定量缩减后，卖出时的名义额可能低于市场下限。逐单合法性仍由留存复演核对。
    let management = checked(onlyalpha_strategy::management::Management::parse(
        run.definition.params(),
    ))?;
    let variable_lots = run.model.get("offsets_bps").is_some()
        || run.model["quantity"].is_object()
        || management.controls_size()
        || management.has_daily_reduction();
    let continuous = mean
        || run.model["entry_point"] == crate::admission::USDM_MEAN_ENTRY
        || run.model.get("weights_q18").is_some()
        || crate::admission::is_threshold(super::text(run.model, "entry_point")?)
        || crate::admission::is_conditional(super::text(run.model, "entry_point")?)
        || crate::admission::is_dual(super::text(run.model, "entry_point")?);
    let mut outcomes = Vec::new();
    let mut decisions = super::super::pages::Builder::default();
    let mut probe_rows = Vec::new();
    let mut cursor = 0;
    let mut append = |batch: Vec<Value>, outcomes: &mut Vec<Outcome>| -> Result<()> {
        require(batch.len() == outcomes.len(), "MINUTE_CALLBACK_COUNT")?;
        for (mut row, (at, values, intent, close, rejected)) in
            batch.into_iter().zip(outcomes.drain(..))
        {
            require(
                row["timestamp_ns"] == checked(i64::try_from(at.unix_nanos()))?,
                "MINUTE_CALLBACK_TIME",
            )?;
            // 原始收盘价与因子别名分开保留，组合里的 close 不一定是交易柱收盘价。
            if let Some(price) = close {
                row["close"] = json!(price);
            }
            let input = spot_records.and_then(|rows| rows.get(cursor));
            require(
                row["input_identity"].is_string()
                    && match input {
                        Some(record) => record.event_ns() == *at.unix_nanos(),
                        None => spot_records.is_none() && run.replay.index_of(&at) == Some(cursor),
                    },
                "MINUTE_CALLBACK_INPUT",
            )?;
            require(row["factors"] == values, "MINUTE_CALLBACK_FACTOR")?;
            if continuous {
                if let Some(input) = input {
                    row["close"] = json!(
                        canonical_decimal(input.bar().close().value()).ok_or("MINUTE_CLOSE")?
                    );
                }
                require(row["close"].is_string(), "MINUTE_CLOSE")?;
            } else {
                // 只有定时策略直接使用原始收盘列。条件里的 close 可以绑定其他已认证信号。
                let timed = row
                    .as_object_mut()
                    .and_then(|r| r.remove("factors"))
                    .ok_or("MINUTE_CALLBACK_FACTOR")?;
                row["close"] = timed["close"].clone();
                require(
                    row["close"] == values["close"] && row["close"].is_string(),
                    "MINUTE_CALLBACK_FACTOR",
                )?;
            }
            require(
                row["intent"] == intent.unwrap_or(Value::Null),
                "MINUTE_CALLBACK_INTENT",
            )?;
            if let Some(code) = rejected {
                require(
                    row["decision"]["blocked"].is_null(),
                    "MINUTE_ADMISSION_REJECTION",
                )?;
                row["decision"]["blocked"] = json!(code);
            }
            if run.probe {
                probe_rows.push(row);
            } else {
                decisions.push(row);
            }
            cursor += 1;
        }
        Ok(())
    };
    let consume = |outcomes: &mut Vec<Outcome>,
                   event: &TradingEvent,
                   outcome: EventOutcome|
     -> std::result::Result<(), Error> {
        if let TradingEvent::Market(market) = event {
            let EventOutcome::Market(bar) = outcome else {
                return Err(Error("MINUTE_MARKET_OUTCOME".into()));
            };
            let [values] = bar.values() else {
                return Err(Error("MINUTE_INSTRUMENT_COUNT".into()));
            };
            if values.len() != run.factors.len() {
                return Err(Error("MINUTE_FACTOR_COUNT".into()));
            }
            let mut observed = json!({});
            for (factor, value) in run.factors.iter().zip(values) {
                observed[factor.expression.name()] =
                    json!(value.as_ref().map(|v| v.normalized().to_plain_string()));
            }
            if bar.timestamp() != market.timestamp()
                || bar.intents().len() > 1
                || bar.decision_block().is_some_and(|reason| match reason {
                    "CALLBACK_OPEN_ORDER_CONFLICT" => !mean,
                    "SPOT_LIMIT_RULES" => run.policy.is_none() || !variable_lots,
                    _ => true,
                })
            {
                return Err(Error("MINUTE_DECISION_BLOCK".into()));
            }
            let close = if continuous && run.policy.is_none() {
                let [leg] = market.cohort() else {
                    return Err(Error("MINUTE_INSTRUMENT_COUNT".into()));
                };
                Some(
                    leg.get("close")
                        .and_then(Option::as_ref)
                        .ok_or_else(|| Error("MINUTE_CLOSE".into()))?
                        .normalized()
                        .to_plain_string(),
                )
            } else {
                None
            };
            let mut rejected = None;
            for fact in bar.facts() {
                let spot = match fact["kind"].as_str() {
                    Some("SPOT_ADMISSION_REJECTED") => true,
                    Some("PERPETUAL_ADMISSION_REJECTED") => false,
                    _ => continue,
                };
                let reason = fact["reason"]
                    .as_str()
                    .ok_or_else(|| Error("MINUTE_ADMISSION_REJECTION".into()))?;
                if rejected.is_some()
                    || spot != run.policy.is_some()
                    || bar.intents().len() != 1
                    || !matches!(
                        (spot, reason),
                        (_, "EXECUTION_RISK_DENIED")
                            | (
                                false,
                                "EXECUTION_MARKET_LIMIT_RULES"
                                    | "EXECUTION_MARGIN_NOTIONAL_DOMAIN"
                                    | "MEMORY_PERPETUAL_FUNDING_UNRESOLVED"
                            )
                    )
                {
                    return Err(Error("MINUTE_ADMISSION_REJECTION".into()));
                }
                rejected = Some(reason.to_owned());
            }
            outcomes.push((
                bar.timestamp().clone(),
                // Runtime 将算子列无损转换为策略的规范十进制，去掉 Q12 的尾零。
                observed,
                bar.intents()
                    .first()
                    .map(|item| intent_record(item.intent())),
                close,
                rejected,
            ));
        }
        Ok(())
    };
    let (session, trace, checkpoint) = if let Some(policy) = &run.policy {
        let venue_source = digest(&run.venue_source);
        let mut task = checked(engine.backtest_spot_limits(
            SpotLimitBacktestRequest {
                replay: checked(run.replay.flat())?,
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
        #[cfg(test)]
        if let Some(t) = timer.as_deref_mut() {
            t.ready();
        }
        let state = loop {
            #[cfg(test)]
            if let Some(t) = timer.as_deref_mut() {
                t.resume();
            }
            let state = checked(task.run_segment(segment, |event, outcome| {
                consume(&mut outcomes, event, outcome)?;
                #[cfg(test)]
                if let Some(t) = timer.as_deref_mut() {
                    t.event(event, outcomes.last().is_some_and(|row| row.2.is_some()));
                }
                Ok(())
            }))?;
            let batch = task
                .take_decisions()
                .into_iter()
                .map(|row| {
                    let mut item = observation(
                        &row.factors,
                        &row.account,
                        &row.open_orders,
                        &row.decision,
                        row.intent.as_ref(),
                    )?;
                    if mean || row.decision_block.is_some() {
                        item["decision"]["blocked"] = json!(row.decision_block);
                    }
                    item["decision"]["identity"] = Value::String(row.decision_identity);
                    item["input_identity"] = Value::String(row.input_identity);
                    Ok(item)
                })
                .collect::<Result<Vec<_>>>()?;

            append(batch, &mut outcomes)?;
            if let Some(state) = state {
                break state;
            }
        };
        require(
            matches!(state, TradingRunState::Drained),
            "MINUTE_SPOT_DRAIN",
        )?;
        #[cfg(test)]
        if let Some(t) = timer.as_deref_mut() {
            t.drained(run.replay.len());
        }
        let (checkpoint, pin) = checked(task.spot_replay_checkpoint())?;
        let (session, trace) = checked(task.finish_with_source())?;
        let mut retained = json!({"sha256":pin});
        retained["body"] = checkpoint;
        (session, trace, retained)
    } else {
        let observed = Mutex::new(Vec::new());
        let observe = |factors: &StrategyFactors,
                       account: &ReadonlyAccountState,
                       orders: &[OpenOrder],
                       decision: &InstrumentDecision,
                       input_identity: &str| {
            let mut item = observation(factors, account, orders, decision, decision.order_intent())
                .map_err(Error)?;
            item["input_identity"] = Value::String(input_identity.to_owned());
            observed
                .lock()
                .map_err(|_| Error("MINUTE_OBSERVATION".into()))?
                .push(item);
            Ok(())
        };
        let task = checked(engine.backtest_perpetual_observed(
            PerpetualBacktestRequest {
                replay: run.replay.as_ref(),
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
        #[cfg(test)]
        if let Some(t) = timer.as_deref_mut() {
            t.ready();
        }
        let (session, venue) = checked(task.with_page_prefetch(|mut task| -> Result<_> {
            let state = loop {
                #[cfg(test)]
                if let Some(t) = timer.as_deref_mut() {
                    t.resume();
                }
                // 参考价和资金费在 Runtime 内处理，交付的事件只区分市场柱和场所回报。
                #[cfg(test)]
                let mut consume = |outcomes: &mut Vec<Outcome>, event: &TradingEvent, outcome| {
                    consume(outcomes, event, outcome)?;
                    if let Some(t) = timer.as_deref_mut() {
                        t.event(event, outcomes.last().is_some_and(|row| row.2.is_some()));
                    }
                    Ok(())
                };
                let state = checked(task.run_segment(segment, |event, outcome| {
                    consume(&mut outcomes, event, outcome)
                }))?;
                let batch = std::mem::take(&mut *checked(observed.lock())?);
                append(batch, &mut outcomes)?;
                if let Some(state) = state {
                    break state;
                }
            };
            require(
                matches!(state, TradingRunState::Drained),
                "MINUTE_USDM_DRAIN",
            )?;
            #[cfg(test)]
            if let Some(t) = timer.as_deref_mut() {
                t.drained(run.replay.len());
            }
            checked(task.finish())
        }))??;
        (session, checked(venue.funding_source_trace())?, Value::Null)
    };
    #[cfg(test)]
    if let Some(t) = timer {
        t.finished();
    }
    require(run.replay.len() == cursor, "MINUTE_CALLBACK_COUNT")?;
    let (bytes, trace_digest) = trace;
    let mut facts = json!({"trace_sha256":trace_digest,"funding":session.funding()});
    let (result, account, points, inputs, directory) = if run.policy.is_none() {
        let (result, account, points) = session.into_minute_parts();
        let (inputs, directory) = super::usdm_input_index(&result, run.probe)?;
        (result, account, points, inputs, directory)
    } else {
        let (result, account, points, inputs) = session.into_result_parts();
        (result, account, points, inputs, Value::Null)
    };
    facts["broker_trace"] = Value::String(checked(String::from_utf8(bytes))?);
    facts["account_checkpoint"] = account;
    facts["spot_checkpoint"] = checkpoint;
    let mut proof = json!({"definition":run.definition.to_record(),"binding":run.binding.record()});
    proof["observations"] = if run.probe {
        Value::Array(probe_rows)
    } else {
        decisions.finish()
    };
    let rows = inputs.iter().collect::<Vec<_>>();
    let curve = curve::close_curve(&run, &rows, points)?;
    let paged = run.policy.is_none() && !run.probe;
    facts["inputs"] = if paged {
        directory
    } else if run.probe {
        Value::Array(inputs)
    } else {
        onlyalpha_domain::execution_history::EconomicPages::encode(inputs)
    };
    let (config, source) = super::retained_configuration(run.configuration, paged)?;
    proof["configuration"] = config;
    let mut out = json!({});
    out["economic_result"] = result;
    out["execution_facts"] = facts;
    out["causal_evidence"] = proof;
    out["close_curve"] = curve;
    Ok((out, source))
}
