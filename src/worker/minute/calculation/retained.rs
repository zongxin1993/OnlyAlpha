//! 冷读只查证原件。按冻结配置验证原 Broker 和账户事实，不运行策略、因子或撮合。
use super::{
    Probe, Result, Run, array, checked, curve, execution, number, require, text, timestamp,
};
use crate::{admission::exact_fields, storage::sha256_hex};
use onlyalpha_broker::digest;
use onlyalpha_domain::{
    base::OnlyDomainModel,
    enums::{OnlyOffset, OnlyOrderSide},
    execution::OnlyOrderRequest,
    numeric::OnlyDecimal,
    trading::{
        OnlyCloseScope, OnlyExecutionIntent, OnlyExposureConstraint, OnlyPositionEffect,
        OnlyPositionMode, OnlyPositionSide,
    },
};
use onlyalpha_json::{Value, json};
use onlyalpha_runtime::{Session, trading::backtest::PerpetualBacktestRequest};
use onlyalpha_strategy::callback::canonical_decimal;

pub(crate) fn validate_result(input: &Value, payload: &Value) -> Result<()> {
    validate(input, payload, None)
}

pub(crate) fn validate_probe_result(input: &Value, payload: &Value, probe: Probe) -> Result<()> {
    validate(input, payload, Some(probe))
}

fn validate(input: &Value, payload: &Value, probe: Option<Probe>) -> Result<()> {
    let manifest = digest(&json!({"kind":"NATIVE_INSTRUMENT_ARTIFACT_V1",
        "executable_sha256":text(input,"artifact")?,
        "entry_point":text(&input["model"],"entry_point")?}));
    let run = Run::assemble(input, probe, &manifest)?;
    let proof = &payload["causal_evidence"];
    let facts = &payload["execution_facts"];
    let result = &payload["economic_result"];
    require(
        proof["definition"] == input["definition"]
            && proof["definition"] == run.definition.to_record()
            && &proof["binding"] == run.binding.record()
            && &proof["configuration"] == run.configuration.record(),
        "MINUTE_RETAINED_BINDING",
    )?;
    let inputs = array(facts, "inputs")?;
    require(
        inputs
            .iter()
            .eq(array(result, "facts")?.iter().map(|f| &f["input"])),
        "MINUTE_RETAINED_FACTS",
    )?;
    let trace = text(facts, "broker_trace")?.as_bytes();
    let pin = text(facts, "trace_sha256")?;
    require(sha256_hex(trace) == pin, "MINUTE_RETAINED_TRACE")?;
    let points = if let Some(policy) = &run.policy {
        require(facts["funding"].is_null(), "MINUTE_SPOT_FUNDING")?;
        let checkpoint = &facts["spot_checkpoint"];
        let (mut session, broker) = checked(Session::restore_spot_prefix(
            &run.configuration,
            &run.binding,
            &run.venue_source,
            &digest(&run.venue_source),
            65_536,
            &checkpoint["body"],
            text(checkpoint, "sha256")?,
        ))?;
        for seq in 1..=session.sequence() {
            checked(session.acknowledge(seq))?
        }
        let restored = checked(session.finish_spot_replay(broker, trace, pin))?;
        require(
            restored.economic_result() == result
                && restored.account_checkpoint() == &facts["account_checkpoint"]
                && restored
                    .facts()
                    .iter()
                    .map(|event| event.input())
                    .eq(inputs.iter()),
            "MINUTE_SPOT_ACCOUNT",
        )?;
        for row in inputs.iter().filter(|row| row["op"] == "ADMIT") {
            let mut actual = row["payload"].clone();
            let order = checked(OnlyOrderRequest::from_record(&actual["request"]))?;
            actual
                .as_object_mut()
                .and_then(|v| v.remove("order"))
                .ok_or("MINUTE_SPOT_ORDER")?;
            let rules = checked(
                onlyalpha_domain::market_rules::OnlyStaticLimitRules::from_record(
                    &policy.record()["rules"],
                ),
            )?;
            require(
                actual
                    == execution::admit(
                        &rules,
                        &run.instrument,
                        &order,
                        &timestamp(number(row, "time")?),
                    )?,
                "MINUTE_SPOT_ADMISSION",
            )?;
        }
        restored.equity_points().to_vec()
    } else {
        require(
            facts["spot_checkpoint"].is_null(),
            "MINUTE_USDM_SPOT_CHECKPOINT",
        )?;
        let points = checked(PerpetualBacktestRequest::verify_retained(
            &run.replay,
            run.terminal_at,
            &run.configuration,
            &run.binding,
            result,
            &facts["account_checkpoint"],
            (trace, pin),
        ))?;
        curve::check_funding(&run, facts, result)?;
        points
    };
    require(
        payload["close_curve"] == curve::close_curve(&run, facts, &points)?,
        "MINUTE_RETAINED_CURVE",
    )?;
    check_observations(
        &run,
        array(proof, "observations")?,
        inputs,
        &points,
        array(result, "account_equity_timeline")?,
    )
}

fn decimal(record: &Value, key: &str) -> Result<OnlyDecimal> {
    checked(text(record, key)?.parse())
}

// 仅适用于已签发的单标的整单模型。按回报可见顺序核对挂单与单笔多仓，
// 不以成交的交易所时间倒推策略何时已看见成交，也不重新撮合。
#[derive(Default)]
struct CallbackBook<'a> {
    pending: Option<&'a Value>,
    long: Option<&'a Value>,
}

fn system_order(request: &Value) -> bool {
    request["request_id"]["value"]
        .as_str()
        .is_some_and(|id| id.starts_with("SYSTEM-REDUCE-"))
}

impl<'a> CallbackBook<'a> {
    fn observe(&mut self, input: &'a Value, spot: bool) -> Result<()> {
        let payload = &input["payload"];
        match text(input, "op")? {
            "ADMIT" => {
                // Runtime 已复核触发条件、原 MARK 与成交。此处只核对策略看到的
                // 订单归属与仓位变化。该日冻结 ADL 为空，系统只可能全平原多仓。
                let request = &payload["request"];
                let metadata = &request["metadata"];
                let opening = self.long.ok_or("MINUTE_EXTRA_ADMISSION")?;
                require(
                    !spot
                        && self.pending.is_none()
                        && system_order(request)
                        && metadata["onlyalpha_reduction"] == "LIQUIDATION"
                        && text(metadata, "opening_trade")? == text(&opening["trade_id"], "value")?
                        && request["side"] == "SELL"
                        && request["offset"] == "CLOSE"
                        && decimal(&request["quantity"], "value")?
                            == decimal(&opening["quantity"], "value")?,
                    "MINUTE_EXTRA_ADMISSION",
                )?;
                self.pending = Some(payload);
            }
            "FILL" => {
                let pending = self.pending.take().ok_or("MINUTE_FILL_WITHOUT_ORDER")?;
                let request = &pending["request"];
                let broker = if spot {
                    &input["broker_record"]
                } else {
                    &payload["broker"]["record"]
                };
                let fill = &broker["payload"]["fill"];
                require(
                    pending["order"] == payload["order"]
                        && decimal(&fill["quantity"], "value")?
                            == decimal(&request["quantity"], "value")?,
                    "MINUTE_WHOLE_FILL",
                )?;
                self.long = match (text(request, "side")?, self.long) {
                    ("BUY", None) => Some(fill),
                    ("SELL", Some(_)) => None,
                    _ => return Err("MINUTE_POSITION_DIRECTION".into()),
                };
            }
            "TERMINAL" if self.pending.is_some_and(|p| p["order"] == payload["order"]) => {
                self.pending = None
            }
            _ => {}
        }
        Ok(())
    }

    fn check(&self, row: &Value, snapshot: &Value, instrument: &str) -> Result<()> {
        let positions = if let Some(fill) = self.long {
            let quantity = canonical_decimal(&decimal(&fill["quantity"], "value")?)
                .ok_or("MINUTE_POSITION_QUANTITY")?;
            json!([{"instrument":instrument,"side":"LONG","quantity":quantity,
                    "average_cost":decimal(&fill["price"],"value")?.to_string()}])
        } else {
            json!([])
        };
        let account = json!({"cash_available":decimal(snapshot,"trade_available")?.to_string(),
            "total_equity":decimal(snapshot,"equity")?.to_string(),"positions":positions});
        // 冻结的零延迟整单委托在下一次回调前已获回报，未终结时只可能处于已接受状态。
        let orders = if let Some(pending) = self.pending {
            let request = &pending["request"];
            json!([{"request_id":request["request_id"]["value"],"instrument":instrument,
                "side":request["side"],"status":"ACCEPTED","filled_quantity":"0",
                "remaining_quantity":request["quantity"]["value"]}])
        } else {
            json!([])
        };
        require(
            row["account"] == account && row["open_orders"] == orders,
            "MINUTE_RETAINED_ACCOUNT",
        )
    }
}

fn check_observations(
    run: &Run<'_>,
    rows: &[Value],
    inputs: &[Value],
    points: &[Value],
    timeline: &[Value],
) -> Result<()> {
    let bars = run.replay.inputs().records();
    require(rows.len() == bars.len(), "MINUTE_RETAINED_COUNT")?;
    require(
        !points.is_empty() && points.len() == timeline.len(),
        "MINUTE_RETAINED_TIMELINE",
    )?;
    let mut book = CallbackBook::default();
    let (mut prefix, mut point) = (0, 0);
    let instrument = text(&run.model["policy"], "instrument_id")?;
    let spot = run.policy.is_some();
    for (row, bar) in rows.iter().zip(bars) {
        let at = number(row, "timestamp_ns")?;
        checked(exact_fields(
            row,
            &[
                "timestamp_ns",
                "close",
                "account",
                "open_orders",
                "decision",
                "intent",
                "input_identity",
            ],
        ))?;
        require(
            row["input_identity"] == bar.identity()
                && row["close"]
                    == canonical_decimal(bar.bar().close().value()).ok_or("MINUTE_FACTOR")?
                && timestamp(at)
                    == onlyalpha_domain::time::OnlyTimestamp::from_datetime(*bar.bar().ts_init()),
            "MINUTE_RETAINED_OBSERVATION",
        )?;
        // 同刻强平与原场所回报在回调前可见，策略自己的 ADMIT 在回调后发生。
        while let Some(input) = inputs.get(prefix) {
            let time = number(input, "time")?;
            if time > at
                || (time == at
                    && input["op"] == "ADMIT"
                    && !system_order(&input["payload"]["request"]))
            {
                break;
            }
            book.observe(input, spot)?;
            prefix += 1;
        }
        while let Some(next) = points.get(point + 1) {
            if checked(usize::try_from(number(next, "execution_prefix")?))? > prefix {
                break;
            }
            point += 1;
        }
        // 现货时间线仅收估值点，账户序号并不等于时间线下标。
        require(
            points[point]["account_sequence"] == timeline[point]["account_sequence"],
            "MINUTE_RETAINED_TIMELINE",
        )?;
        book.check(row, &timeline[point]["snapshot"], instrument)?;
        let open = book.pending.is_none() && book.long.is_none() && run.model["open_at_ns"] == at;
        let close = book.pending.is_none() && book.long.is_some() && run.model["close_at_ns"] == at;
        let reason = match (spot, open, close) {
            (true, true, _) => "open-spot",
            (true, _, true) => "close-spot",
            (true, _, _) => "hold-spot",
            (false, true, _) => "open on day signal",
            (false, _, true) => "reduce on day signal",
            (false, _, _) => "hold-perpetual",
        };
        let target = if spot && open {
            Some(
                canonical_decimal(&decimal(run.model, "quantity")?)
                    .ok_or("MINUTE_TARGET_QUANTITY")?,
            )
        } else if spot && close {
            Some("0".to_owned())
        } else {
            None
        };
        let mut decision = json!({"reason":reason,"target_quantity":target});
        if spot {
            decision["identity"] = json!(digest(&json!([
                "SPOT_LIMIT_TARGET_V1",
                run.binding.fingerprint(),
                bar.identity(),
                target,
                reason
            ])));
        }
        require(row["decision"] == decision, "MINUTE_RETAINED_DECISION")?;
        if open || close {
            let original = inputs.get(prefix).ok_or("MINUTE_MISSING_ADMISSION")?;
            require(
                original["op"] == "ADMIT" && original["time"] == at,
                "MINUTE_MISSING_ADMISSION",
            )?;
            check_intent(run, row, &original["payload"]["request"], open)?;
            book.pending = Some(&original["payload"]);
            prefix += 1;
        } else {
            require(row["intent"].is_null(), "MINUTE_HOLD_INTENT")?;
        }
    }
    for input in &inputs[prefix..] {
        book.observe(input, spot)?;
    }
    Ok(())
}

fn check_intent(run: &Run<'_>, row: &Value, request: &Value, open: bool) -> Result<()> {
    let order = checked(OnlyOrderRequest::from_record(request))?;
    let spot = run.policy.is_some();
    let side = if open {
        OnlyOrderSide::Buy
    } else {
        OnlyOrderSide::Sell
    };
    let offset = if spot {
        OnlyOffset::None
    } else if open {
        OnlyOffset::Open
    } else {
        OnlyOffset::Close
    };
    let execution = checked(OnlyExecutionIntent::new(
        side,
        OnlyPositionSide::Long,
        if open {
            OnlyPositionEffect::Open
        } else {
            OnlyPositionEffect::Close
        },
        OnlyCloseScope::Any,
        if spot || open {
            OnlyExposureConstraint::None
        } else {
            OnlyExposureConstraint::ReduceOnly
        },
        OnlyPositionMode::Netting,
    ))?
    .to_record();
    let reason = if spot {
        let id = text(&row["decision"], "identity")?;
        require(order.request_id().value() == id, "MINUTE_TARGET_IDENTITY")?;
        id
    } else {
        let reason = text(&row["decision"], "reason")?;
        require(
            !system_order(request) && request["metadata"] == json!({"reason_code":reason}),
            "MINUTE_CONTRACT_INTENT",
        )?;
        reason
    };
    let instrument = text(&run.model["policy"], "instrument_id")?;
    let price = order.price().as_ref().ok_or("MINUTE_LIMIT")?.value();
    let quantity = order.quantity().as_ref().ok_or("MINUTE_QUANTITY")?.value();
    require(
        *order.side() == side
            && *order.offset() == offset
            && request["execution_intent"] == execution
            && order.instrument_id().to_string() == instrument
            && order.order_type().as_str() == "LIMIT"
            && order.time_in_force().as_str() == "GTC"
            && *price == decimal(run.model, if open { "buy_limit" } else { "sell_limit" })?
            && *quantity == decimal(run.model, "quantity")?
            && row["intent"]
                == json!({"instrument":instrument,"side":side.as_str(),"type":"LIMIT",
                "time_in_force":"GTC","price":price.to_string(),"quantity":quantity.to_string(),
                "execution":(!spot).then_some(execution),"reason":reason}),
        "MINUTE_RETAINED_INTENT",
    )
}
