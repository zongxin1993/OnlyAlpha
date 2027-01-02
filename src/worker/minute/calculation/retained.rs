//! 冷读只查证原件。按冻结配置验证原 Broker 和账户事实，不运行策略、因子或撮合。
use super::{Result, Run, array, checked, curve, execution, number, require, text, timestamp};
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
use onlyalpha_strategy::{
    callback::canonical_decimal,
    partial::{DrawdownStage, PartialStage},
};

pub(crate) fn validate_verified<T>(
    mut input: Value,
    payload: &Value,
    replay: Box<dyn super::MinuteReplay + '_>,
    review: impl FnOnce(&[&Value]) -> T,
) -> Result<T> {
    let references = input["references"].take();
    validate(&input, payload, false, Some((replay, references)), review)
}

#[cfg(test)]
pub(crate) fn validate_result(input: &Value, payload: &Value) -> Result<()> {
    validate(input, payload, false, None, |_| ())
}

pub(crate) fn validate_probe_result(input: &Value, payload: &Value) -> Result<()> {
    validate(input, payload, true, None, |_| ())
}

fn validate<'a, T>(
    input: &'a Value,
    payload: &Value,
    probe: bool,
    prepared: Option<(Box<dyn super::MinuteReplay + 'a>, Value)>,
    review: impl FnOnce(&[&Value]) -> T,
) -> Result<T> {
    let manifest = digest(&json!({"kind":"NATIVE_INSTRUMENT_ARTIFACT_V1",
        "executable_sha256":text(input,"artifact")?,
        "entry_point":text(&input["model"],"entry_point")?}));
    let run = Run::assemble(input, probe, &manifest, prepared)?;
    let proof = &payload["causal_evidence"];
    let facts = &payload["execution_facts"];
    let result = &payload["economic_result"];
    require(
        proof["definition"] == input["definition"]
            && proof["definition"] == run.definition.to_record()
            && &proof["binding"] == run.binding.record()
            && (run.policy.is_none() || &proof["configuration"] == run.configuration.record()),
        "MINUTE_RETAINED_BINDING",
    )?;
    let trace = text(facts, "broker_trace")?.as_bytes();
    let pin = text(facts, "trace_sha256")?;
    require(sha256_hex(trace) == pin, "MINUTE_RETAINED_TRACE")?;
    let verify = |inputs: &[&Value], points: &[Value]| -> Result<()> {
        curve::check_curve(&run, points, &payload["close_curve"], inputs)?;
        check_observations(
            &run,
            array(proof, "observations")?,
            inputs,
            points,
            &result["account_equity_timeline"],
        )?;
        Ok(())
    };
    if let Some(policy) = &run.policy {
        require(facts["funding"].is_null(), "MINUTE_SPOT_FUNDING")?;
        let checkpoint = &facts["spot_checkpoint"];
        let probe_pages;
        let pages = if probe {
            probe_pages = onlyalpha_domain::execution_history::EconomicPages::encode(
                array(facts, "inputs")?.iter().cloned(),
            );
            &probe_pages
        } else {
            &facts["inputs"]
        };
        let (mut session, broker) = checked(Session::restore_minute_spot_prefix(
            &run.configuration,
            &run.binding,
            onlyalpha_runtime::SpotRecovery {
                broker_binding: &run.venue_source,
                expected_broker_binding: &digest(&run.venue_source),
                capacity: 65_536,
                checkpoint: &checkpoint["body"],
                expected_digest: text(checkpoint, "sha256")?,
            },
            checked(run.replay.flat())?,
            run.terminal_at,
            pages,
        ))?;
        for seq in 1..=session.sequence() {
            checked(session.acknowledge(seq))?
        }
        let points = array(&payload["close_curve"], "equity_points")?;
        let inputs = session
            .retained_facts()
            .iter()
            .map(|event| event.input())
            .collect::<Vec<_>>();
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
        verify(&inputs, points)?;
        let reviewed = review(&inputs);
        drop(inputs);
        // 从输入逐项重建原会话。独立复演会核对执行页目录、逐笔成交引用和全部权益原件。
        checked(session.verify_spot_replay(
            broker,
            trace,
            pin,
            result,
            points,
            &facts["account_checkpoint"],
        ))?;
        Ok(reviewed)
    } else {
        require(
            facts["spot_checkpoint"].is_null(),
            "MINUTE_USDM_SPOT_CHECKPOINT",
        )?;
        let points = checked(PerpetualBacktestRequest::verify_retained(
            run.replay.as_ref(),
            run.terminal_at,
            &run.configuration,
            &run.binding,
            result,
            &facts["account_checkpoint"],
            (trace, pin),
        ))?;
        // 原始经济结果已由 Execution 独立复演。按全局顺序重建页目录，绝不从目录推导事实。
        let (originals, directory) = super::usdm_input_index(result, probe)?;
        let inputs = originals.iter().collect::<Vec<_>>();
        let bound = if probe {
            array(facts, "inputs")?.iter().eq(inputs.iter().copied())
        } else {
            facts["inputs"] == directory
        };
        require(bound, "MINUTE_RETAINED_FACTS")?;
        curve::check_funding(&run, facts, result, &inputs)?;
        verify(&inputs, &points)?;
        require(
            proof["configuration"] == super::retained_configuration(run.configuration, !probe)?.0,
            "MINUTE_RETAINED_BINDING",
        )?;
        Ok(review(&inputs))
    }
}

fn decimal(record: &Value, key: &str) -> Result<OnlyDecimal> {
    checked(text(record, key)?.parse())
}

// 仅适用于已签发的单标的整单模型。按回报可见顺序核对挂单与单笔多仓，
// 不以成交的交易所时间倒推策略何时已看见成交，也不重新撮合。
#[derive(Default)]
struct CallbackBook<'a> {
    pending_reason: Option<&'a str>,
    closing_fill: Option<onlyalpha_strategy::reentry::ClosingFill>,
    pending: Option<&'a Value>,
    pending_at: usize,
    cancelling: bool,
    long: Option<&'a Value>,
    // 档位随受理单记录，只有同一张委托的实际成交才能推进持仓。
    pending_stage: Option<PartialStage>,
    filled_stage: Option<PartialStage>,
    filled_drawdown: [usize; 3],
    remaining: Option<OnlyDecimal>,
}

impl<'a> CallbackBook<'a> {
    fn observe(&mut self, input: &'a Value, spot: bool) -> Result<()> {
        let payload = &input["payload"];
        match text(input, "op")? {
            "ADMIT" | "CANCEL" => return Err("MINUTE_EXTRA_ADMISSION".into()),
            "FILL" => {
                require(!self.cancelling, "MINUTE_CANCEL_FILL")?;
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
                    ("SELL", Some(buy)) => {
                        let before = self
                            .remaining
                            .take()
                            .unwrap_or(decimal(&buy["quantity"], "value")?);
                        let sold = decimal(&fill["quantity"], "value")?;
                        require(
                            sold <= before && !sold.is_zero() && !sold.is_negative(),
                            "MINUTE_POSITION_QUANTITY",
                        )?;
                        let stage = self.pending_stage.take();
                        let drawdown = self.pending_reason.and_then(DrawdownStage::from_reason);
                        if sold == before {
                            require(
                                stage.is_none() && drawdown.is_none(),
                                "MINUTE_POSITION_QUANTITY",
                            )?;
                            self.closing_fill = Some(onlyalpha_strategy::reentry::ClosingFill {
                                reason: self
                                    .pending_reason
                                    .take()
                                    .ok_or("MINUTE_EXIT_REASON")?
                                    .to_owned(),
                                price: decimal(&fill["price"], "value")?,
                            });
                            self.filled_stage = None;
                            self.filled_drawdown = [0; 3];
                            None
                        } else {
                            self.pending_reason = None;
                            if let Some(sale) = drawdown {
                                let last = &mut self.filled_drawdown[sale.source() as usize];
                                require(
                                    stage.is_none() && sale.number() > *last,
                                    "MINUTE_PARTIAL_STAGE",
                                )?;
                                *last = sale.number();
                            } else {
                                require(stage > self.filled_stage, "MINUTE_PARTIAL_STAGE")?;
                                self.filled_stage = stage;
                            }
                            self.remaining = Some(checked(
                                onlyalpha_domain::numeric::only_subtract(&before, &sold),
                            )?);
                            Some(buy)
                        }
                    }
                    _ => return Err("MINUTE_POSITION_DIRECTION".into()),
                };
            }
            "TERMINAL" if self.pending.is_some_and(|p| p["order"] == payload["order"]) => {
                let outcome = if spot {
                    &payload["outcome"]
                } else {
                    &payload["broker"]["record"]["kind"]
                };
                require(
                    outcome
                        == if self.cancelling {
                            "CANCELLED"
                        } else {
                            "EXPIRED"
                        },
                    "MINUTE_TERMINAL_REASON",
                )?;
                self.cancelling = false;
                self.pending_stage = None;
                self.pending_reason = None;
                self.pending = None
            }
            _ => {}
        }
        Ok(())
    }

    fn check(&self, row: &Value, snapshot: &Value, instrument: &str) -> Result<()> {
        let positions = if let Some(fill) = self.long {
            let initial = decimal(&fill["quantity"], "value")?;
            let quantity = canonical_decimal(self.remaining.as_ref().unwrap_or(&initial))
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

#[test]
fn only_the_admitted_reduction_can_advance_the_stage() {
    // 受控整单回报。即使成交 2.1 后恰好剩 0.9，也必须核对本轮受理单身份。
    let entry = json!({"quantity":{"value":"3"}});
    let admitted = json!({"order":"original","request":{"side":"SELL","quantity":{"value":"2.1"}}});
    for spot in [true, false] {
        let record = json!({"payload":{"fill":{"quantity":{"value":"2.1"}}}});
        let mut input = json!({"op":"FILL","payload":{"order":"other"}});
        if spot {
            input["broker_record"] = record;
        } else {
            input["payload"]["broker"] = json!({"record":record});
        }
        let book = || CallbackBook {
            pending: Some(&admitted),
            pending_stage: Some(PartialStage::Second),
            long: Some(&entry),
            ..Default::default()
        };
        let mut rejected = CallbackBook {
            long: Some(&entry),
            ..Default::default()
        };
        assert_eq!(
            rejected.observe(&input, spot).unwrap_err(),
            "MINUTE_FILL_WITHOUT_ORDER"
        );
        assert_eq!(
            book().observe(&input, spot).unwrap_err(),
            "MINUTE_WHOLE_FILL"
        );
        input["payload"]["order"] = json!("original");
        let mut matched = book();
        matched.observe(&input, spot).unwrap();
        assert_eq!(matched.filled_stage, Some(PartialStage::Second));
        assert_eq!(matched.remaining, Some("0.9".parse().unwrap()));
        let mut protected = CallbackBook {
            pending_stage: None,
            pending_reason: Some("drawdown-reduce"),
            filled_stage: Some(PartialStage::First),
            ..book()
        };
        protected.observe(&input, spot).unwrap();
        assert_eq!(protected.filled_stage, Some(PartialStage::First));
        assert_eq!(protected.remaining, matched.remaining);
        assert_eq!(protected.filled_drawdown, [1, 0, 0]);
        for source in onlyalpha_strategy::partial::ReductionSource::ALL {
            for last in [0, 1, 2] {
                let mut staged = CallbackBook {
                    pending_stage: None,
                    pending_reason: Some(source.stages()[1].reason()),
                    filled_drawdown: [2; 3],
                    ..book()
                };
                staged.filled_drawdown[source as usize] = last;
                let result = staged.observe(&input, spot);
                if last == 2 {
                    assert_eq!(result.unwrap_err(), "MINUTE_PARTIAL_STAGE");
                } else {
                    result.unwrap();
                    assert_eq!(staged.filled_drawdown, [2; 3]);
                    assert!(staged.filled_stage.is_none());
                }
            }
        }
        // 同轮第二张受理单只能卖余仓。由两次整单回报确认减仓与最终归零。
        let exit = json!({"order":"exit","request":{"side":"SELL","quantity":{"value":"0.9"}}});
        let sale = json!({"payload":{"fill":{"quantity":{"value":"0.9"},"price":{"value":"98"}}}});
        let mut closing = json!({"op":"FILL","payload":{"order":"exit"}});
        if spot {
            closing["broker_record"] = sale;
        } else {
            closing["payload"]["broker"] = json!({"record":sale});
        }
        assert!(protected.long.is_some() && protected.closing_fill.is_none());
        protected.pending = Some(&exit);
        protected.pending_reason = Some("drawdown-exit");
        protected.observe(&closing, spot).unwrap();
        assert!(
            protected.long.is_none()
                && protected.remaining.is_none()
                && protected.filled_stage.is_none()
                && protected.filled_drawdown == [0; 3]
        );
        let closed = protected.closing_fill.unwrap();
        assert_eq!(closed.reason, "drawdown-exit");
        assert_eq!(closed.price, "98".parse().unwrap());
        let mut wrong = CallbackBook {
            pending_stage: None,
            pending_reason: Some("drawdown-exit"),
            ..book()
        };
        assert_eq!(
            wrong.observe(&input, spot).unwrap_err(),
            "MINUTE_PARTIAL_STAGE"
        );
    }
}

// 根据留存的规范数值、预热边界和订单簿核对决策，不重新运行策略或因子。
fn factor_value(
    run: &Run<'_>,
    values: &Value,
    index: usize,
    number: usize,
) -> Result<Option<OnlyDecimal>> {
    let expr = &run.factors[index].expression;
    let name = expr.name();
    if number < expr.expr().minimum_observations() {
        require(values.get(name) == Some(&Value::Null), "MINUTE_WARMUP")?;
        return Ok(None);
    }
    let v = decimal(values, name)?;
    require(
        canonical_decimal(&v).as_deref() == values[name].as_str(),
        "MINUTE_FACTOR_DECIMAL",
    )?;
    Ok(Some(v))
}

fn blend_direction(run: &Run<'_>, row: &Value, number: usize) -> Result<(bool, bool)> {
    let values = &row["factors"];
    require(
        values
            .as_object()
            .is_some_and(|v| v.len() == run.factors.len()),
        "MINUTE_BLEND_FACTORS",
    )?;
    let signals = run
        .factors
        .iter()
        .enumerate()
        .map(|(index, factor)| {
            Ok((
                factor.expression.name().to_owned(),
                factor_value(run, values, index, number)?,
            ))
        })
        .collect::<Result<_>>()?;
    let signal = checked(crate::admission::blend_value(
        run.definition.params(),
        &signals,
    ))?;
    if let Some(direction) = run.model.get("signal_direction") {
        let open = decimal(run.model, "open_threshold")?;
        let close = decimal(run.model, "close_threshold")?;
        return Ok(match signal {
            Some(v) if direction == &json!(-1) => (v < open, v > close),
            Some(v) => (v > open, v < close),
            None => (false, false),
        });
    }
    Ok(match signal {
        Some(v) if !v.is_zero() => (!v.is_negative(), v.is_negative()),
        _ => (false, false),
    })
}

// 订单复核只使用已逐项比对的账户快照和原始冻结规则，不从意图回填数量。
fn opening_atr(
    row: &Value,
    policy: onlyalpha_strategy::management::Management,
) -> Result<Option<OnlyDecimal>> {
    if policy.uses_atr() && !row["factors"]["atr"].is_null() {
        Ok(Some(decimal(&row["factors"], "atr")?))
    } else {
        Ok(None)
    }
}
fn expected_quantity(run: &Run<'_>, row: &Value) -> Result<OnlyDecimal> {
    if let Some(position) = array(&row["account"], "positions")?.first() {
        return decimal(position, "quantity");
    }
    if run.model["quantity"].is_string() {
        return decimal(run.model, "quantity");
    }
    let size = super::order_size(run.model)?;
    let policy = checked(onlyalpha_strategy::management::Management::validate_plan(
        run.definition.params(),
    ))?;
    checked(size.managed_size(
        &decimal(&row["account"], "total_equity")?,
        &expected_limit(run, row, true)?,
        &decimal(&run.model["policy"], "quantity_step")?,
        run.instrument.specification().contract_multiplier().value(),
        policy,
        opening_atr(row, policy)?.as_ref(),
    ))
}
fn mean_target(
    run: &Run<'_>,
    row: &Value,
    number: usize,
    management: onlyalpha_strategy::management::Management,
) -> Result<(&'static str, Option<String>)> {
    let values = &row["factors"];
    checked(exact_fields(values, &["fast", "slow"]))?;
    let read = |index| factor_value(run, values, index, number);
    Ok(match (read(0)?, read(1)?) {
        (Some(fast), Some(slow)) if fast > slow => {
            if array(&row["account"], "positions")?.is_empty()
                && !array(row, "open_orders")?.is_empty()
            {
                // 动态数量和分档策略在回调内主动等待。固定量 R 和日内清仓策略由订单时钟拦截增仓。
                if run.model["quantity"].is_object()
                    || management.partial.is_some()
                    || management.controls_size()
                    || management.has_daily_reduction()
                {
                    return Ok(("买单在途", None));
                }
                if management.uses_r()
                    || management.exit_on_daily_loss
                    || management.exit_on_daily_drawdown
                {
                    return Ok(("risk-no-increase", None));
                }
            }
            let qty = expected_quantity(run, row)?;
            if let Some(reason) = onlyalpha_strategy::sizing::opening_hold_reason(&qty) {
                (reason, None)
            } else {
                (
                    "快线高于慢线",
                    Some(canonical_decimal(&qty).ok_or("MINUTE_TARGET_QUANTITY")?),
                )
            }
        }
        (Some(fast), Some(slow)) if fast < slow => ("快线低于慢线", Some("0".to_owned())),
        (Some(_), Some(_)) => ("均线持平", None),
        _ => ("均线缺值", None),
    })
}

const FUNDING_UNRESOLVED: &str = "MEMORY_PERPETUAL_FUNDING_UNRESOLVED";

fn verify_funding_block(
    row: &Value,
    eligible_open: bool,
    at: i64,
    next_posting: Option<i64>,
) -> Result<bool> {
    let due =
        eligible_open && next_posting.is_some_and(|t| t.checked_sub(at) == Some(super::MINUTE));
    require(
        (row["decision"]["blocked"] == FUNDING_UNRESOLVED) == due
            && (!due || row["intent"]["side"] == "BUY"),
        "MINUTE_FUNDING_BLOCK",
    )?;
    Ok(due)
}

#[test]
fn pending_funding_requires_an_open_at_the_verified_slot() {
    let at = 1440 * super::MINUTE;
    let next = Some(at + super::MINUTE);
    let mut row = json!({"decision":{"blocked":FUNDING_UNRESOLVED},"intent":{"side":"BUY"}});
    assert!(verify_funding_block(&row, true, at, next).unwrap());
    assert!(verify_funding_block(&row, true, at - super::MINUTE, next).is_err());
    assert!(verify_funding_block(&row, true, at, None).is_err());
    assert!(verify_funding_block(&row, false, at, next).is_err());
    row["intent"]["side"] = json!("SELL");
    assert!(verify_funding_block(&row, true, at, next).is_err());
    row["decision"] = json!({});
    assert!(!verify_funding_block(&row, false, at, next).unwrap());
    row["intent"]["side"] = json!("BUY");
    assert!(verify_funding_block(&row, true, at, next).is_err());
    row["decision"]["blocked"] = json!("EXECUTION_RISK_DENIED");
    assert!(verify_funding_block(&row, true, at, next).is_err());
}

fn check_observations(
    run: &Run<'_>,
    rows: &[Value],
    inputs: &[&Value],
    points: &[Value],
    timeline: &Value,
) -> Result<()> {
    let mut bars = run.replay.cursor();
    let mut observed: Box<dyn Iterator<Item = Result<Value>> + '_> = if run.probe {
        require(rows.len() == run.replay.len(), "MINUTE_RETAINED_COUNT")?;
        Box::new(rows.iter().cloned().map(Ok))
    } else {
        Box::new(super::super::pages::rows(rows, run.replay.len(), None)?)
    };
    use std::borrow::Cow;
    let invalid = || "MINUTE_RETAINED_TIMELINE".to_owned();
    require(!points.is_empty(), "MINUTE_RETAINED_TIMELINE")?;
    let mut snapshots: Box<dyn Iterator<Item = Result<Cow<'_, Value>>> + '_> =
        if run.policy.is_some() {
            let rows =
                onlyalpha_domain::execution_history::economic_page_rows(timeline, points.len())
                    .map_err(|_| invalid())?;
            Box::new(rows.map(|row| row.map(Cow::Owned).map_err(|_| invalid())))
        } else {
            let rows = timeline
                .as_array()
                .filter(|rows| rows.len() == points.len())
                .ok_or_else(invalid)?;
            Box::new(rows.iter().map(|row| Ok(Cow::Borrowed(row))))
        };
    let mut snapshot = snapshots.next().ok_or_else(invalid)??;
    let mut book = CallbackBook::default();
    let mut reentry = onlyalpha_strategy::reentry::ReentryClock::default();
    let management = checked(onlyalpha_strategy::management::Management::validate_plan(
        run.definition.params(),
    ))?;
    let (mut prefix, mut point) = (0, 0);
    let instrument = text(&run.model["policy"], "instrument_id")?;
    let spot = run.policy.is_some();
    // check_funding 和曲线已逐槽核对官方原件、入账命令和时刻。该分钟模型在槽后
    // 第一根收盘入账。零仓也有结算记录，不能从有无资金费金额推断开仓资格。
    let mut settlements = inputs
        .iter()
        .filter(|input| input.get("op").is_some_and(|op| op == "FUNDING"))
        .peekable();
    let relative_rules = if !spot
        || management.has_daily_reduction()
        || management.controls_size()
        || management.partial.is_some()
        || run.model.get("offsets_bps").is_some()
        || run.model["quantity"].is_object()
    {
        Some(checked(
            onlyalpha_domain::market_rules::OnlyStaticLimitRules::from_record(
                &run.model["limit_rules"],
            ),
        )?)
    } else {
        None
    };
    let mean = run.model["entry_point"] == crate::admission::MOVING_AVERAGE_ENTRY;
    let contract_mean = run.model["entry_point"] == crate::admission::USDM_MEAN_ENTRY;
    let blend = run.model.get("weights_q18").is_some();
    let mut entry_atr = None;
    let mut holding = onlyalpha_strategy::timing::HoldingClock::default();
    let mut deferred_exit = None;
    let mut cooldown = 0;
    let mut previous = None;
    let mut clock = onlyalpha_strategy::conditions::ConditionClock::default();
    let mut entries = onlyalpha_strategy::entry::EntryClock::default();
    let protection = management.protects_position();
    let mut guard = onlyalpha_strategy::partial::DrawdownPosition::default();
    let conditions = if crate::admission::is_conditional(text(run.model, "entry_point")?) {
        Some(checked(
            onlyalpha_strategy::conditions::Conditions::from_record(&run.model["conditions"]),
        )?)
    } else {
        None
    };
    let dual = crate::admission::is_dual(text(run.model, "entry_point")?);
    let threshold = crate::admission::is_threshold(text(run.model, "entry_point")?);
    for index in 0..run.replay.len() {
        let (bar, identity) = checked(bars.get_with_identity(index))?;
        let row = &observed.next().ok_or("MINUTE_RETAINED_COUNT")??;
        let at = number(row, "timestamp_ns")?;
        let mut fields = vec![
            "timestamp_ns",
            "close",
            "account",
            "open_orders",
            "decision",
            "intent",
            "input_identity",
        ];
        if conditions.is_some() || dual || mean || blend || threshold || contract_mean {
            fields.push("factors");
        }
        checked(exact_fields(row, &fields))?;
        require(
            row["input_identity"] == identity.as_ref()
                && row["close"]
                    == canonical_decimal(bar.bar().close().value()).ok_or("MINUTE_FACTOR")?
                && timestamp(at)
                    == onlyalpha_domain::time::OnlyTimestamp::from_datetime(*bar.bar().ts_init()),
            "MINUTE_RETAINED_OBSERVATION",
        )?;
        // 同刻先观察回报、参考价及估值，当前决策的 ADMIT 和资金冻结发生在回调之后。
        while let Some(input) = inputs.get(prefix) {
            if let Some(time) = input.as_i64() {
                require(!spot, "MINUTE_RETAINED_TIMELINE")?;
                if time > at {
                    break;
                }
                prefix += 1;
                continue;
            }
            let time = number(input, "time")?;
            if time > at || (time == at && matches!(input["op"].as_str(), Some("ADMIT" | "CANCEL")))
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
            snapshot = snapshots.next().ok_or_else(invalid)??;
        }
        // 现货时间线仅收估值点，账户序号并不等于时间线下标。
        require(
            points[point]["account_sequence"] == snapshot["account_sequence"],
            "MINUTE_RETAINED_TIMELINE",
        )?;
        book.check(row, &snapshot["snapshot"], instrument)?;
        require(!book.cancelling, "MINUTE_CANCEL_UNCONFIRMED")?;
        if management.reentry.tracks_exit() {
            let cost = book
                .long
                .map(|b| decimal(&b["price"], "value"))
                .transpose()?;
            checked(reentry.advance(
                management,
                at,
                bar.bar().close().value(),
                cost.as_ref(),
                entry_atr.as_ref(),
                book.closing_fill.take(),
            ))?;
        }
        // 重新按执行原件的成交簿和同刻账户快照推进，不采信回调自报的次数或盈亏。
        let (entry_block, size_bps, daily_exit) = if management.manages_entries() {
            let status = checked(entries.advance(
                management,
                at,
                &decimal(&snapshot["snapshot"], "equity")?,
                book.long.is_some(),
                book.pending.is_some_and(|p| p["request"]["side"] == "BUY"),
            ))?;
            if protection {
                let held = book
                    .long
                    .map(|f| decimal(&f["quantity"], "value"))
                    .transpose()?;
                checked(guard.observe(
                    management,
                    status,
                    book.remaining.as_ref().or(held.as_ref()),
                    book.pending.is_some_and(|p| p["request"]["side"] == "BUY"),
                    relative_rules.as_ref(),
                ))?;
            }
            (
                status.block(),
                status.size_control(management, &reentry).effective_bps(),
                status.daily_exit.as_ref().map(|exit| exit.reason),
            )
        } else {
            (None, 10000, None)
        };
        let reverse;
        let (mut open, mut close, mut reason, mut target, mut blocked) = if mean {
            let (reason, target) = mean_target(run, row, index + 1, management)?;
            let want_long = target.as_ref().map(|q| q != "0");
            reverse = want_long == Some(false);
            let blocked = book.pending.is_some() && want_long == Some(book.long.is_some());
            (
                book.pending.is_none() && book.long.is_none() && want_long == Some(true),
                book.pending.is_none() && book.long.is_some() && want_long == Some(false),
                reason,
                target,
                blocked,
            )
        } else {
            let (want_open, want_close) = if contract_mean {
                checked(exact_fields(&row["factors"], &["fast", "slow"]))?;
                let fast = factor_value(run, &row["factors"], 0, index + 1)?;
                let slow = factor_value(run, &row["factors"], 1, index + 1)?;
                fast.zip(slow)
                    .map_or((false, false), |(a, b)| (a > b, a < b))
            } else if let Some(plan) = &conditions {
                use onlyalpha_strategy::callback::{
                    MissingFactor, StrategyFactor, StrategyFactors,
                };
                checked(exact_fields(
                    &row["factors"],
                    &checked(plan.required_aliases(management.uses_atr()))?,
                ))?;
                let mut map = std::collections::BTreeMap::new();
                for (i, f) in run.factors.iter().enumerate() {
                    let v = factor_value(run, &row["factors"], i, index + 1)?;
                    map.insert(
                        f.expression.name().to_owned(),
                        v.map_or(
                            StrategyFactor::Missing(MissingFactor::Warmup),
                            StrategyFactor::Value,
                        ),
                    );
                }
                let factors = StrategyFactors::new(map);
                let triggers = checked(clock.advance_for_entry(
                    plan,
                    &factors,
                    previous.as_ref(),
                    book.long.is_some(),
                    false,
                    reentry.state(),
                ))?
                .triggers;
                previous = Some(factors);
                triggers
            } else if dual {
                checked(exact_fields(
                    &row["factors"],
                    &["entry_signal", "exit_signal"],
                ))?;
                let entry = factor_value(run, &row["factors"], 0, index + 1)?;
                let exit = factor_value(run, &row["factors"], 1, index + 1)?;
                let hit =
                    |value: Option<&OnlyDecimal>, threshold: &str, dir: &str| -> Result<bool> {
                        let bound = decimal(run.model, threshold)?;
                        let direction = number(run.model, dir)?;
                        Ok(value.is_some_and(|v| {
                            if direction == 1 {
                                v > &bound
                            } else {
                                v < &bound
                            }
                        }))
                    };
                (
                    exit.is_some() && hit(entry.as_ref(), "open_threshold", "entry_direction")?,
                    hit(exit.as_ref(), "close_threshold", "exit_direction")?,
                )
            } else if threshold {
                checked(exact_fields(&row["factors"], &["signal"]))?;
                let value = factor_value(run, &row["factors"], 0, index + 1)?;
                let open = decimal(run.model, "open_threshold")?;
                let close = decimal(run.model, "close_threshold")?;
                match value.as_ref() {
                    Some(v) if run.model["signal_direction"] == -1 => (*v < open, *v > close),
                    Some(v) => (*v > open, *v < close),
                    None => (false, false),
                }
            } else if blend {
                blend_direction(run, row, index + 1)?
            } else {
                (
                    run.model["open_at_ns"] == at,
                    run.model["close_at_ns"] == at,
                )
            };
            reverse = want_close;
            let open = book.pending.is_none() && book.long.is_none() && want_open;
            let close = book.pending.is_none() && book.long.is_some() && want_close;
            let reason = match (spot, open, close) {
                (_, true, _) if contract_mean => "average-open",
                (_, _, true) if contract_mean => "average-close",
                (_, _, _) if contract_mean => "average-hold",
                (_, true, _) if conditions.is_some() => "condition-open",
                (_, _, true) if conditions.is_some() => "condition-close",
                (_, _, _) if conditions.is_some() => "condition-hold",
                (_, true, _) if dual => "dual-open",
                (_, _, true) if dual => "dual-close",
                (_, _, _) if dual => "dual-hold",
                (_, true, _) if threshold => "threshold-open",
                (_, _, true) if threshold => "threshold-close",
                (_, _, _) if threshold => "threshold-hold",
                (_, true, _) if blend => "blend-open",
                (_, _, true) if blend => "blend-close",
                (_, _, _) if blend => "blend-hold",
                (true, true, _) => "open-spot",
                (true, _, true) => "close-spot",
                (true, _, _) => "hold-spot",
                (false, true, _) => "open on day signal",
                (false, _, true) => "reduce on day signal",
                (false, _, _) => "hold-perpetual",
            };
            let target = if spot && close {
                Some("0".to_owned())
            } else {
                None
            };
            (open, close, reason, target, false)
        };
        let mut partial_quantity = None;
        let mut pending_partial = false;
        if let Some(fill) = book.long {
            let visible = bar.bar().close().value();
            let cost = decimal(&fill["price"], "value")?;
            checked(holding.advance(
                management,
                at,
                Some(visible),
                Some(&cost),
                entry_atr.as_ref(),
                book.filled_stage,
            ))?;
            let original = decimal(&fill["quantity"], "value")?;
            let held_quantity = book.remaining.as_ref().unwrap_or(&original);
            if let Some(pending) = book.pending {
                pending_partial = (management.partial.is_some()
                    || protection
                    || management.exit_on_daily_loss
                    || management.exit_on_daily_drawdown)
                    && pending["request"]["side"] == "SELL"
                    && decimal(&pending["request"]["quantity"], "value")? < *held_quantity;
            }
            let exit = checked(management.for_position(book.filled_stage).exit_reason(
                &holding,
                Some((&cost, visible)),
                entry_atr.as_ref(),
            ))?
            .or(guard.exit_ns.map(|_| "drawdown-exit"))
            .or(daily_exit);
            if pending_partial {
                deferred_exit = deferred_exit.or(exit).or(reverse.then_some("signal-exit"));
                reason = "partial-pending";
                target = None;
                blocked = false;
            } else if book.pending.is_none()
                && let Some(exit) = deferred_exit.take().or(exit)
            {
                reason = exit;
                close = true;
                target = spot.then(|| "0".to_string());
            } else if book.pending.is_none()
                && !close
                && (guard.needs_reduction() || management.partial.is_some())
            {
                let rules = relative_rules.as_ref().ok_or("MINUTE_LIMIT_RULES")?;
                let mut reduction = None;
                let mut minimum = None;
                if let Some(stage) = guard.selected() {
                    reduction = checked(guard.split(
                        held_quantity,
                        &expected_limit(run, row, false)?,
                        rules,
                    ))?
                    .map(|s| (s, stage.reason()));
                    minimum = Some(stage.minimum_reason());
                }
                if reduction.is_none()
                    && let Some((stage, partial)) = checked(management.partial_target(
                        &cost,
                        visible,
                        entry_atr.as_ref(),
                        book.filled_stage,
                    ))?
                {
                    reduction = checked(partial.split(
                        &original,
                        held_quantity,
                        &expected_limit(run, row, false)?,
                        rules,
                    ))?
                    .map(|s| (s, stage.reason()));
                    minimum.get_or_insert("partial-below-minimum");
                }
                if let Some((split, why)) = reduction {
                    target = if spot {
                        Some(canonical_decimal(&split.remaining).ok_or("MINUTE_TARGET_QUANTITY")?)
                    } else {
                        None
                    };
                    close = true;
                    reason = why;
                    partial_quantity = Some(split.sell);
                } else if let Some(why) = minimum {
                    target = None;
                    reason = why;
                }
            }
        } else {
            deferred_exit = None;
            if holding.held.is_some() {
                holding = Default::default();
                if !management.reentry.enabled() {
                    cooldown = management.cooldown_bars.unwrap_or_default();
                }
            }
            let wait = if cooldown > 0 {
                Some("cooldown")
            } else {
                reentry.state().and_then(|s| s.block())
            };
            if let Some(why) = wait
                && book.pending.is_none()
            {
                cooldown = (cooldown - 1).max(0);
                reason = why;
                open = false;
                target = None;
                blocked = false;
            }
        }
        if let Some(pending) = book.pending {
            let waited = checked(i64::try_from(index - book.pending_at))?;
            let cancel = if management.max_pending_bars.is_some_and(|n| waited >= n) {
                Some("pending-timeout")
            } else if pending_partial && deferred_exit.is_some() {
                Some("partial-exit-cancel")
            } else if (entry_block.is_some() || guard.needs_reduction() || guard.exit_ns.is_some())
                && pending["request"]["side"] == "BUY"
            {
                Some("risk-entry-cancel")
            } else if management.cancel_on_reverse && reverse && pending["request"]["side"] == "BUY"
            {
                Some("reverse-entry")
            } else {
                None
            };
            if let Some(cause) = cancel {
                let original = inputs.get(prefix).ok_or("MINUTE_CANCEL_MISSING")?;
                let cancel_id = onlyalpha_domain::execution_history::record_digest(&json!([
                    pending["request"]["request_id"]["value"],
                    cause,
                    at.to_string()
                ]));
                require(
                    original["op"] == "CANCEL"
                        && original["time"] == at
                        && original["payload"]
                            == json!({"schema_version":1,"order":pending["order"],
                    "request_id":format!("CANCEL-{cancel_id}"),"reason":cause}),
                    "MINUTE_CANCEL_BINDING",
                )?;
                prefix += 1;
                book.cancelling = true;
                reason = cause;
                target = None;
                blocked = false;
            }
        }
        if open && management.uses_atr() {
            let atr = opening_atr(row, management)?;
            if let Some(why) =
                checked(management.entry_block(&expected_limit(run, row, true)?, atr.as_ref()))?
            {
                reason = why;
                open = false;
                target = None;
            } else {
                entry_atr = atr;
            }
        }
        if open && !mean {
            let quantity = expected_quantity(run, row)?;
            if let Some(hold) = onlyalpha_strategy::sizing::opening_hold_reason(&quantity) {
                reason = hold;
                open = false;
                target = None;
            } else if spot {
                target = Some(canonical_decimal(&quantity).ok_or("MINUTE_TARGET_QUANTITY")?);
            }
        }
        if open && let Some(why) = entry_block {
            reason = why;
            open = false;
            target = None;
            entry_atr = None;
        }
        let mut opening_quantity = None;
        if open && size_bps < 10000 {
            let adjusted = checked(super::order_size(run.model)?.adjusted_size(
                size_bps,
                &decimal(&row["account"], "total_equity")?,
                &expected_limit(run, row, true)?,
                relative_rules.as_ref().ok_or("MINUTE_LIMIT_RULES")?,
                management,
                entry_atr.as_ref(),
            ))?;
            if let Some(hold) = adjusted.hold_reason() {
                reason = hold;
                open = false;
                target = None;
                entry_atr = None;
            } else {
                if spot {
                    target = Some(
                        canonical_decimal(&adjusted.quantity).ok_or("MINUTE_TARGET_QUANTITY")?,
                    );
                }
                opening_quantity = Some(adjusted.quantity);
            }
        }
        let mut decision = json!({"reason":reason,"target_quantity":target});
        let mut block = blocked.then_some("CALLBACK_OPEN_ORDER_CONFLICT");
        let intended_quantity = || {
            opening_quantity
                .as_ref()
                .or(partial_quantity.as_ref())
                .cloned()
                .map(Ok)
                .unwrap_or_else(|| expected_quantity(run, row))
        };
        if let Some(rules) = &relative_rules
            && (open || close)
        {
            let spec = run.instrument.specification();
            let price = checked(onlyalpha_domain::value::OnlyPrice::new(
                expected_limit(run, row, open)?,
                *spec.price_precision(),
            ))?;
            let quantity = checked(onlyalpha_domain::value::OnlyQuantity::new(
                intended_quantity()?,
                *spec.quantity_precision(),
            ))?;
            let time = checked(timestamp(at).to_datetime_exact())?;
            require(
                *rules.tradable()
                    && time >= *rules.effective_from()
                    && rules.effective_to().is_none_or(|end| time < end),
                "MINUTE_LIMIT_RULES",
            )?;
            if !checked(rules.validates_at(&price, &quantity, time))? {
                block = Some(if spot {
                    "SPOT_LIMIT_RULES"
                } else {
                    "EXECUTION_MARKET_LIMIT_RULES"
                });
            }
        }
        if !spot && (open || row["decision"]["blocked"] == FUNDING_UNRESOLVED) {
            while let Some(next) = settlements.peek() {
                if number(next, "time")? > at {
                    break;
                }
                settlements.next();
            }
            let next = settlements.peek().map(|v| number(v, "time")).transpose()?;
            if verify_funding_block(row, open && block.is_none(), at, next)? {
                block = Some(FUNDING_UNRESOLVED);
            }
        }
        if block.is_none() && open && !row["decision"]["blocked"].is_null() {
            block = Some(verify_open_rejection(run, row, &intended_quantity()?)?);
        }
        if mean || block.is_some() {
            decision["blocked"] = json!(block);
        }
        if spot {
            decision["identity"] = json!(digest(&json!([
                "SPOT_LIMIT_TARGET_V1",
                run.binding.fingerprint(),
                identity.as_ref(),
                target,
                reason
            ])));
        }
        require(row["decision"] == decision, "MINUTE_RETAINED_DECISION")?;
        if (open || close) && block.is_none() {
            let original = inputs.get(prefix).ok_or("MINUTE_MISSING_ADMISSION")?;
            require(
                original["op"] == "ADMIT" && original["time"] == at,
                "MINUTE_MISSING_ADMISSION",
            )?;
            check_intent(
                run,
                row,
                &original["payload"]["request"],
                open,
                &intended_quantity()?,
            )?;
            book.pending_at = index;
            book.pending_reason = Some(reason);
            book.pending_stage = PartialStage::from_reason(reason);
            book.pending = Some(&original["payload"]);
            prefix += 1;
        } else if matches!(
            block,
            Some(
                "EXECUTION_MARKET_LIMIT_RULES"
                    | FUNDING_UNRESOLVED
                    | "EXECUTION_RISK_DENIED"
                    | "EXECUTION_MARGIN_NOTIONAL_DOMAIN"
            )
        ) {
            // 准入拒绝只留策略原意图，不得补造受理单或从后续委托归因。
            let side = if open {
                OnlyOrderSide::Buy
            } else {
                OnlyOrderSide::Sell
            };
            let price = expected_limit(run, row, open)?;
            use onlyalpha_domain::{
                enums::{OnlyOrderType, OnlyTimeInForce},
                strategy::OrderIntent,
            };
            let quantity = intended_quantity()?;
            let id = run.instrument.specification().instrument_id().clone();
            // 合约意图按领域构造器规范化量价，现货意图保留价格网格精度及目标差额。
            let intent = if spot {
                checked(OrderIntent::new(
                    id,
                    side,
                    OnlyOrderType::Limit,
                    checked(
                        canonical_decimal(&quantity)
                            .ok_or("MINUTE_TARGET_QUANTITY")?
                            .parse(),
                    )?,
                    Some(price),
                    OnlyTimeInForce::Gtc,
                    text(&decision, "identity")?,
                ))?
            } else {
                checked(OrderIntent::contract_limit(
                    id,
                    expected_execution(false, open, side)?,
                    quantity,
                    price,
                    OnlyTimeInForce::Gtc,
                    reason,
                ))?
            };
            require(
                row["intent"] == execution::intent_record(&intent),
                "MINUTE_REJECTED_INTENT",
            )?;
        } else {
            require(row["intent"].is_null(), "MINUTE_HOLD_INTENT")?;
        }
    }
    if !run.probe {
        for input in &inputs[prefix..] {
            if !spot && input.is_number() {
                continue;
            }
            if input["op"] == "TERMINAL" {
                // 永续保留券商原报文，现货的执行输入另带规范化 outcome。
                let outcome = if spot {
                    &input["payload"]["outcome"]
                } else {
                    &input["payload"]["broker"]["record"]["kind"]
                };
                require(
                    ((book.cancelling && outcome == "CANCELLED")
                        || (!book.cancelling
                            && input["time"] == run.terminal_at
                            && outcome == "EXPIRED"))
                        && book
                            .pending
                            .is_some_and(|p| p["order"] == input["payload"]["order"]),
                    "MINUTE_EXPIRY",
                )?;
            }
            book.observe(input, spot)?;
        }
        require(book.pending.is_none(), "MINUTE_UNSETTLED_ORDER")?;
    }
    require(
        !inputs[prefix..]
            .iter()
            .any(|e| matches!(e["op"].as_str(), Some("ADMIT" | "CANCEL"))),
        "MINUTE_EXTRA_ADMISSION",
    )
}

// 只证明空仓且无挂单时当前模型的资金不足。不能据此推断其他风控拒绝。
fn verify_open_rejection(
    run: &Run<'_>,
    row: &Value,
    quantity: &OnlyDecimal,
) -> Result<&'static str> {
    use bigdecimal::{BigDecimal, RoundingMode};
    let price = expected_limit(run, row, true)?;
    let notional = price.as_big_decimal() * quantity.as_big_decimal();
    let available = decimal(&row["account"], "cash_available")?;
    let needed = if run.policy.is_some() {
        notional
    } else {
        // 模型由 Run::assemble 用冻结输入重建，当前线性永续仅一个保证金档位，乘数为一。
        let [tier] = array(&run.model["policy"], "margin_segments")? else {
            return Err("MINUTE_MARGIN_SEGMENT".into());
        };
        let upper = decimal(tier, "upper_bound")?;
        if &notional > upper.as_big_decimal() {
            return Ok("EXECUTION_MARGIN_NOTIONAL_DOMAIN");
        }
        let margin = &notional * decimal(tier, "initial_slope")?.as_big_decimal()
            + decimal(tier, "initial_intercept")?.as_big_decimal();
        // 与执行层的开仓预留口径一致。冻结目录只有一档，券商零佣金，
        // TAKER 费率高于 MAKER。先对整单费用取整，再乘最大可能成交笔数。
        let precision = i64::from(*run.instrument.specification().quantity_precision());
        let quanta = quantity.as_big_decimal() * BigDecimal::new(1.into(), -precision);
        let count = quanta
            .normalized()
            .to_plain_string()
            .parse::<u64>()
            .ok()
            .filter(|n| (1..=4096).contains(n))
            .ok_or("MINUTE_FEE_BOUND")?;
        let fee = &notional * decimal(run.model, "fee_rate")?.as_big_decimal();
        margin.with_scale_round(8, RoundingMode::HalfEven)
            + fee.with_scale_round(8, RoundingMode::HalfEven) * BigDecimal::from(count)
    };
    require(
        &needed > available.as_big_decimal(),
        "MINUTE_UNPROVEN_REJECTION",
    )?;
    Ok("EXECUTION_RISK_DENIED")
}

fn expected_limit(run: &Run<'_>, row: &Value, open: bool) -> Result<OnlyDecimal> {
    let side = if open {
        OnlyOrderSide::Buy
    } else {
        OnlyOrderSide::Sell
    };
    let expected_price = match checked(onlyalpha_strategy::limits::CloseOffsets::from_params(
        run.definition.params(),
    ))? {
        None => decimal(run.model, if open { "buy_limit" } else { "sell_limit" })?,
        Some(offsets) => checked(offsets.price(
            side,
            onlyalpha_strategy::limits::LimitBasis {
                close: &decimal(row, "close")?,
                tick: &decimal(&run.model["policy"], "price_tick")?,
                rules: None,
            },
        ))?,
    };
    Ok(expected_price)
}

fn expected_execution(spot: bool, open: bool, side: OnlyOrderSide) -> Result<OnlyExecutionIntent> {
    checked(OnlyExecutionIntent::new(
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
    ))
}

fn check_intent(
    run: &Run<'_>,
    row: &Value,
    request: &Value,
    open: bool,
    intended_quantity: &OnlyDecimal,
) -> Result<()> {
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
    let execution = expected_execution(spot, open, side)?.to_record();
    let reason = if spot {
        let id = text(&row["decision"], "identity")?;
        require(order.request_id().value() == id, "MINUTE_TARGET_IDENTITY")?;
        id
    } else {
        let reason = text(&row["decision"], "reason")?;
        require(
            request["metadata"]["reason_code"] == reason,
            "MINUTE_CONTRACT_INTENT",
        )?;
        reason
    };
    let instrument = text(&run.model["policy"], "instrument_id")?;
    let price = order.price().as_ref().ok_or("MINUTE_LIMIT")?.value();
    let expected_price = expected_limit(run, row, open)?;
    let quantity = order.quantity().as_ref().ok_or("MINUTE_QUANTITY")?.value();
    require(
        *order.side() == side
            && *order.offset() == offset
            && request["execution_intent"] == execution
            && order.instrument_id().to_string() == instrument
            && order.order_type().as_str() == "LIMIT"
            && order.time_in_force().as_str() == "GTC"
            && *price == expected_price
            && quantity == intended_quantity
            && row["intent"]
                == json!({"instrument":instrument,"side":side.as_str(),"type":"LIMIT",
                "time_in_force":"GTC","price":price.to_string(),"quantity":quantity.to_string(),
                "execution":(!spot).then_some(execution),"reason":reason}),
        "MINUTE_RETAINED_INTENT",
    )
}
