//! 只在已复核的固定发布上提取业务时序。不同作业的订单、成交和账户序号不参与比较。
use super::{Error, Member, Result, analysis, array, content, ensure, pages, signals, text};
use crate::memory::{MemoryCharge, MemoryManager, MemoryReservation};
use onlyalpha_json::{Value, json};
use sha2::{Digest, Sha256};

type Point = (i64, [u8; 32]);
fn point(at: i64, value: &Value) -> Point {
    (
        at,
        Sha256::digest(onlyalpha_json::compact_bytes(value)).into(),
    )
}

fn first(a: &[Point], b: &[Point]) -> Option<String> {
    let i = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    a.get(i)
        .into_iter()
        .chain(b.get(i))
        .map(|p| p.0)
        .min()
        .map(|n| n.to_string())
}

fn time(v: &Value) -> Result<i64> {
    text(v)?.parse().map_err(|_| Error::Integrity)
}

// 只比较条件的实际判定。输入值、阈值或公式改变时，未改变的判断不会提前报差异。
fn judgement(state: &Value) -> Value {
    fn item(v: &Value) -> Value {
        let children = v["items"]
            .as_array()
            .map(|items| items.iter().map(item).collect::<Vec<_>>());
        json!([v["matched"], v["triggered"], children])
    }
    if state.is_null() {
        return Value::Null;
    }
    json!([
        item(&state["entry"]),
        item(&state["exit"]),
        state["waiting_for_reset"]
    ])
}

fn cycle_difference(a: &[Box<str>], b: &[Box<str>]) -> Result<Value> {
    let i = a.iter().zip(b).take_while(|(l, r)| l == r).count();
    if i == a.len() && i == b.len() {
        return Ok(Value::Null);
    }
    Ok(
        json!({"cycle":(i+1).to_string(),"left":a.get(i).map(|v|super::parse(v)).transpose()?,
        "right":b.get(i).map(|v|super::parse(v)).transpose()?}),
    )
}

fn position_difference(a: &[(i64, Box<str>)], b: &[(i64, Box<str>)]) -> Value {
    let i = a.iter().zip(b).take_while(|(l, r)| l == r).count();
    let Some(at) = a.get(i).iter().chain(b.get(i).iter()).map(|v| v.0).min() else {
        return Value::Null;
    };
    fn value(rows: &[(i64, Box<str>)], i: usize, at: i64) -> &str {
        rows.get(i)
            .filter(|p| p.0 == at)
            .or_else(|| i.checked_sub(1).and_then(|j| rows.get(j)))
            .map_or("0", |p| p.1.as_ref())
    }
    json!({"applied_ns":at.to_string(),"left":value(a,i,at),"right":value(b,i,at)})
}

pub(crate) struct Trace {
    reservation: MemoryReservation,
    bytes: usize,
    decisions: Vec<Box<str>>,
    signals: Vec<Point>,
    orders: Vec<Point>,
    terminals: Vec<Point>,
    trades: Vec<Point>,
    positions: Vec<(i64, Box<str>)>,
    cycles: Vec<Box<str>>,
    conditions: Vec<Point>,
    sizing: Vec<Point>,
    protection: Vec<Point>,
    risk_progress: Vec<Point>,
    time_exit: Vec<Point>,
    reentry: Vec<Point>,
    entry_control: Vec<Point>,
    partial_exit: Vec<Point>,
    pub(crate) risk: Value,
    fees: Vec<Point>,
    nav: Vec<Point>,
}
impl Trace {
    pub(super) fn reserve(manager: &MemoryManager, bars: usize, fills: usize) -> Result<Self> {
        let size = bars
            .checked_mul(12)
            .and_then(|n| n.checked_add(fills.checked_mul(4)?))
            .and_then(|n| n.checked_mul(std::mem::size_of::<Point>()))
            .ok_or(Error::BudgetExceeded)?;
        let size = size
            .checked_add(
                bars.checked_mul(std::mem::size_of::<Box<str>>())
                    .ok_or(Error::BudgetExceeded)?,
            )
            .ok_or(Error::BudgetExceeded)?;
        let reservation = manager
            .try_reserve(MemoryCharge::workspace(size))
            .map_err(|_| Error::BudgetExceeded)?;
        Ok(Self {
            reservation,
            bytes: size,
            decisions: Vec::with_capacity(bars),
            signals: Vec::with_capacity(bars),
            orders: Vec::with_capacity(bars),
            terminals: Vec::with_capacity(bars),
            nav: Vec::with_capacity(bars),
            trades: Vec::with_capacity(fills),
            positions: Vec::with_capacity(fills),
            cycles: Vec::with_capacity(fills / 2),
            conditions: Vec::with_capacity(bars),
            sizing: Vec::with_capacity(bars),
            protection: Vec::with_capacity(bars),
            risk_progress: Vec::with_capacity(bars),
            time_exit: Vec::with_capacity(bars),
            reentry: Vec::with_capacity(bars),
            entry_control: Vec::with_capacity(bars),
            partial_exit: Vec::with_capacity(bars),
            risk: Value::Null,
            fees: Vec::with_capacity(fills),
        })
    }
    #[cfg(test)]
    pub(crate) fn sample() -> Self {
        Self::reserve(&super::report_manager(), 1, 0).unwrap()
    }

    fn decision(&mut self, row: Value, perpetual: bool) -> Result<()> {
        let at = time(&row["timestamp_ns"])?;
        // 永续回调直接返回合约意图。风控拒绝时仍要比较原意图，不能据此构造订单。
        let decision = if perpetual {
            json!([row["action"], row["order_quantity"], row["limit_price"]])
        } else {
            row["target_quantity"].clone()
        };
        let state = &row["management"];
        if !state["reentry"].is_null() {
            self.reentry.push(point(
                at,
                &json!([
                    state["reentry"],
                    row["conditions"]["waiting_for_reset"],
                    row["conditions"]["entry"]["confirmed_bars"]
                ]),
            ));
        }
        if !state["time_exit"].is_null() {
            self.time_exit.push(point(at, &state["time_exit"]));
        }
        if !state["risk_progress"].is_null() {
            self.risk_progress.push(point(at, &state["risk_progress"]));
        }
        let partial = &state["partial_exit"];
        if !partial.is_null() {
            let reason = row["reason"].as_str();
            let stage = reason.and_then(onlyalpha_strategy::partial::PartialStage::from_reason);
            // 余仓到期触发清仓。仅将减仓指令及其阻断、撤单计入减仓动作。
            let action = reason.filter(|r| {
                stage.is_some()
                    || matches!(
                        *r,
                        "partial-pending"
                            | "partial-exit-cancel"
                            | "partial-no-increase"
                            | "partial-below-minimum"
                    )
            });
            self.partial_exit.push(point(
                at,
                &json!([
                    partial,
                    action,
                    stage.map(|_| {
                        [
                            &row["target_quantity"],
                            &row["order_quantity"],
                            &row["limit_price"],
                        ]
                    })
                ]),
            ));
        }
        let control = &state["entry_control"];
        // 比较实际生效的开仓限制，未触发的配置只出现在参数差异中。
        if !control["paused_since_ns"].is_null() {
            self.entry_control.push(point(
                at,
                &json!([
                    control["active_rules"],
                    control["blocked"],
                    control["cancel_requested"]
                ]),
            ));
        }
        let opening = if row["action"] == "BUY" {
            row["order_quantity"].clone()
        } else if !perpetual
            && row["unfilled_reason"] == "SPOT_LIMIT_RULES"
            && state["position_quantity"] == "0"
            && row["target_quantity"] != "0"
        {
            // 现货在目标量换算之后才核对市场规则。被拦截的目标参与比较，但没有受理订单。
            row["target_quantity"].clone()
        } else {
            Value::Null
        };
        self.sizing.push(point(
            at,
            &json!([
                opening,
                state["target_notional"],
                state["risk_budget"],
                state["max_position_bps"]
            ]),
        ));
        self.protection.push(point(
            at,
            &json!([
                state["planned_stop"],
                state["stop_loss"],
                state["take_profit"],
                state["breakeven_stop"],
                state["profit_lock"],
                state["trailing_stop"]
            ]),
        ));
        self.conditions
            .push(point(at, &judgement(&row["conditions"])));
        self.signals
            .push(point(at, &json!([row["factors"], row["reason"], decision])));
        // 仅保留定位第一处信号差异所需的业务输入和动作，按实际编码长度计入工作区。
        let detail=onlyalpha_json::compact_text(&json!({"factors":row["factors"],"reason":row["reason"],
            "target_quantity":row["target_quantity"],"action":row["action"],"order_quantity":row["order_quantity"],
            "limit_price":row["limit_price"],"conditions":row["conditions"]})).into_boxed_str();
        self.bytes = self
            .bytes
            .checked_add(detail.len())
            .ok_or(Error::BudgetExceeded)?;
        self.reservation
            .resize(MemoryCharge::workspace(self.bytes))
            .map_err(|_| Error::BudgetExceeded)?;
        self.decisions.push(detail);
        if !row["order_id"].is_null() {
            self.orders.push(point(
                at,
                &json!([row["action"], row["order_quantity"], row["limit_price"]]),
            ));
            let life = &row["lifecycle"];
            let terminal = if !life.is_null() {
                time(&life["terminal_ns"])?
            } else if let Some(fill) = row["trades"].get(0) {
                time(&fill["applied_ns"])?
            } else {
                return Err(Error::MissingEvidence);
            };
            self.terminals.push(point(
                terminal,
                &json!([
                    row["action"],
                    row["order_quantity"],
                    row["trades"][0]["quantity"],
                    row["order_status"],
                    row["unfilled_reason"],
                    life["terminal_reason"]
                ]),
            ));
        }
        Ok(())
    }
    pub(super) fn read(members: &[Member], stats: &Value, manager: &MemoryManager) -> Result<Self> {
        let count = |k: &str| {
            text(&stats[k])?
                .parse::<usize>()
                .map_err(|_| Error::Integrity)
        };
        let bars = count("bar_count")?;
        let fills = count("trade_count")?;
        let mut trace = Self::reserve(manager, bars, fills)?;
        let perpetual = stats["profile"] == crate::runtime_generation::MINUTE_USDM_PROFILE;
        let rows = analysis::positions(members, stats, 0, fills, true)?;
        let items = array(&rows["items"])?;
        let mut summary = stats
            .get("profile")
            .map(|_| analysis::attribution::RiskSummary::new(members, stats))
            .transpose()?;
        signals::visit(members, stats, 0..bars, |row| {
            if let Some(summary) = summary.as_mut() {
                summary.observe(&row, items)?;
            }
            trace.decision(row, perpetual)
        })?;
        if let Some(summary) = summary {
            trace.risk = summary.finish(fills)?;
        }
        pages::visit_closes(
            content(members, "close_curve")?,
            stats.get("profile").is_some(),
            bars,
            0..bars,
            |at, row| {
                trace.nav.push(point(at, &row["nav"]));
                Ok(())
            },
        )?;
        for row in items {
            let fill = &row["trade"];
            let at = time(&fill["applied_ns"])?;
            trace.trades.push(point(
                at,
                &json!([
                    fill["side"],
                    fill["price"],
                    fill["quantity"],
                    fill["event_ns"],
                    fill["liquidity_side"]
                ]),
            ));
            let quantity = text(&row["after_quantity"])?;
            let summary = row.get("closed").map(onlyalpha_json::compact_text);
            trace.bytes = trace
                .bytes
                .checked_add(quantity.len())
                .and_then(|n| n.checked_add(summary.as_ref().map_or(0, String::len)))
                .ok_or(Error::BudgetExceeded)?;
            trace
                .reservation
                .resize(MemoryCharge::workspace(trace.bytes))
                .map_err(|_| Error::BudgetExceeded)?;
            trace.positions.push((at, quantity.into()));
            if let Some(summary) = summary {
                trace.cycles.push(summary.into_boxed_str());
            }
            if fill["fees"]
                .as_object()
                .ok_or(Error::MissingEvidence)?
                .values()
                .try_fold(false, |nonzero, v| {
                    Ok::<_, Error>(analysis::decimal(v)? != 0 || nonzero)
                })?
            {
                trace.fees.push(point(at, &fill["fees"]));
            }
        }
        ensure(
            trace.trades.len() == fills && trace.signals.len() == bars && trace.nav.len() == bars,
        )?;
        Ok(trace)
    }

    pub(crate) fn compare(&self, other: &Self) -> Result<Value> {
        ensure(
            self.signals.len() == other.signals.len()
                && self
                    .signals
                    .iter()
                    .zip(&other.signals)
                    .all(|(x, y)| x.0 == y.0),
        )?;
        let signal = if let Some(i) = self
            .signals
            .iter()
            .zip(&other.signals)
            .position(|(a, b)| a != b)
        {
            json!({"left":super::parse(&self.decisions[i])?,"right":super::parse(&other.decisions[i])?})
        } else {
            Value::Null
        };
        let condition = if let Some(i) = self
            .conditions
            .iter()
            .zip(&other.conditions)
            .position(|(a, b)| a != b)
        {
            json!({"left":super::parse(&self.decisions[i])?["conditions"],"right":super::parse(&other.decisions[i])?["conditions"]})
        } else {
            Value::Null
        };
        let position = position_difference(&self.positions, &other.positions);
        Ok(
            json!({"entry_control_ns":first(&self.entry_control,&other.entry_control),
            "partial_exit_ns":first(&self.partial_exit,&other.partial_exit),
            "risk_progress_ns":first(&self.risk_progress,&other.risk_progress),
            "time_exit_ns":first(&self.time_exit,&other.time_exit),
            "reentry_ns":first(&self.reentry,&other.reentry),
            "sizing_ns":first(&self.sizing,&other.sizing),"protection_ns":first(&self.protection,&other.protection),"condition":condition,"condition_ns":first(&self.conditions,&other.conditions),"cycle":cycle_difference(&self.cycles,&other.cycles)?,
            "position":position,"signal":signal,"signal_ns":first(&self.signals,&other.signals),"order_ns":first(&self.orders,&other.orders),
        "terminal_ns":first(&self.terminals,&other.terminals),"trade_ns":first(&self.trades,&other.trades),
        "position_ns":position["applied_ns"],"fee_ns":first(&self.fees,&other.fees),"nav_ns":first(&self.nav,&other.nav)}),
        )
    }
}
#[cfg(test)]
#[test]
fn planned_loss_does_not_conflate_quantity_and_stop_changes() {
    let trace = |qty: &str, stop: &str, loss: &str| {
        let mut trace = Trace::sample();
        trace
            .decision(
                json!({"timestamp_ns":"5","action":"BUY","order_quantity":qty,"limit_price":"100",
        "management":{"planned_stop":stop,"planned_risk":loss}}),
                false,
            )
            .unwrap();
        trace
    };
    let left = trace("2", "90", "20");
    let stop = left.compare(&trace("2", "95", "10")).unwrap();
    assert!(stop["sizing_ns"].is_null());
    assert_eq!(stop["protection_ns"], "5");
    let size = left.compare(&trace("1", "90", "10")).unwrap();
    assert_eq!(size["sizing_ns"], "5");
    assert!(size["protection_ns"].is_null());
}
#[cfg(test)]
#[test]
fn sizing_keeps_spot_targets_rejected_before_the_order() {
    let (mut a, mut b) = (Trace::sample(), Trace::sample());
    for (trace, qty) in [(&mut a, "0.003"), (&mut b, "0.004")] {
        trace.decision(json!({"timestamp_ns":"7","reason":"condition-open","target_quantity":qty,"unfilled_reason":"SPOT_LIMIT_RULES","management":{"position_quantity":"0"}}),false).unwrap();
    }
    let d = a.compare(&b).unwrap();
    assert_eq!(d["sizing_ns"], "7");
    assert!(d["order_ns"].is_null());
}
#[cfg(test)]
#[test]
fn partial_signal_compares_price_and_blocked_spot_target_at_submission() {
    let trace = |limit: Option<&str>, target: &str| {
        let mut t = Trace::sample();
        t.decision(
            json!({"timestamp_ns":"3","reason":"partial-take-profit",
        "management":{"partial_exit":{"initial_quantity":"3","reduced_quantity":"0"}},
        "limit_price":limit,"order_quantity":limit.map(|_|"1"),"target_quantity":target,
        "unfilled_reason":limit.is_none().then_some("SPOT_LIMIT_RULES")}),
            false,
        )
        .unwrap();
        t
    };
    let repriced = trace(Some("99"), "2")
        .compare(&trace(Some("100"), "2"))
        .unwrap();
    assert_eq!(repriced["partial_exit_ns"], "3");
    let rejected = trace(None, "2").compare(&trace(None, "1")).unwrap();
    assert_eq!(rejected["partial_exit_ns"], "3");
}

#[cfg(test)]
#[test]
fn partial_timeout_closes_the_remainder_without_a_new_partial_action() {
    let (mut left, mut right) = (Trace::sample(), Trace::sample());
    for (trace, reason) in [(&mut left, "partial-timeout"), (&mut right, "max-holding")] {
        trace
            .decision(
                json!({"timestamp_ns":"9","reason":reason,"action":"SELL","target_quantity":"0",
                "management":{"partial_exit":{"initial_quantity":"3","reduced_quantity":"1"},
                "time_exit":{"due_reason":(reason == "partial-timeout").then_some(reason)}}}),
                false,
            )
            .unwrap();
    }
    let difference = left.compare(&right).unwrap();
    assert!(difference["partial_exit_ns"].is_null());
    assert_eq!(difference["signal_ns"], "9");
    assert_eq!(difference["time_exit_ns"], "9");
}

#[cfg(test)]
#[test]
fn reentry_wait_differs_before_any_new_order() {
    let trace = |remaining: &str| {
        let mut t = Trace::sample();
        t.decision(
            json!({"timestamp_ns":"4","reason":"cooldown",
            "management":{"reentry":{"cooldown_remaining":remaining}}}),
            false,
        )
        .unwrap();
        t
    };
    let a = trace("2");
    let d = a.compare(&trace("1")).unwrap();
    assert_eq!(d["reentry_ns"], "4");
    assert!(d["signal_ns"].is_null() && d["order_ns"].is_null());
    assert!(a.compare(&a).unwrap()["reentry_ns"].is_null());
}

#[cfg(test)]
#[test]
fn time_checks_differ_before_orders_or_prices_change() {
    let (mut left, mut right) = (Trace::sample(), Trace::sample());
    for (trace, remaining) in [(&mut left, "1"), (&mut right, "2")] {
        trace
            .decision(
                json!({"timestamp_ns":"3","reason":"hold",
            "management":{"time_exit":{"progress":[{"remaining_bars":remaining}]}}}),
                false,
            )
            .unwrap();
    }
    let difference = left.compare(&right).unwrap();
    assert_eq!(difference["time_exit_ns"], "3");
    assert!(difference["signal_ns"].is_null() && difference["protection_ns"].is_null());
    assert!(left.compare(&left).unwrap()["time_exit_ns"].is_null());
}

#[cfg(test)]
#[test]
fn profit_lock_and_peak_giveback_diverge_on_their_own_bars() {
    let (mut left, mut right) = (Trace::sample(), Trace::sample());
    for (trace, stop, lost) in [(&mut left, "101", "0.1"), (&mut right, "102", "0.2")] {
        trace
            .decision(
                json!({"timestamp_ns":"5","reason":"hold",
            "management":{"profit_lock":{"stage":1,"stop":stop}}}),
                false,
            )
            .unwrap();
        trace
            .decision(
                json!({"timestamp_ns":"6","reason":"hold",
            "management":{"risk_progress":{"giveback_r":lost}}}),
                false,
            )
            .unwrap();
    }
    let difference = left.compare(&right).unwrap();
    assert_eq!(difference["protection_ns"], "5");
    assert_eq!(difference["risk_progress_ns"], "6");
    assert!(difference["signal_ns"].is_null());
}

#[cfg(test)]
#[test]
fn risk_progress_distinguishes_the_first_changed_close_without_an_order() {
    let (mut left, mut right) = (Trace::sample(), Trace::sample());
    for (trace, value) in [(&mut left, "0.5"), (&mut right, "1")] {
        trace
            .decision(
                json!({"timestamp_ns":"8","reason":"hold",
            "management":{"risk_progress":{"current_r":value}}}),
                false,
            )
            .unwrap();
    }
    let difference = left.compare(&right).unwrap();
    assert_eq!(difference["risk_progress_ns"], "8");
    assert!(difference["signal_ns"].is_null() && difference["protection_ns"].is_null());
}

#[cfg(test)]
#[test]
fn partial_exit_tracks_visible_state_before_the_next_decision() {
    let (mut left, mut right) = (Trace::sample(), Trace::sample());
    for (trace, qty) in [(&mut left, "0"), (&mut right, "1")] {
        trace.decision(json!({"timestamp_ns":"9","reason":"hold",
            "management":{"partial_exit":{"stages":[{"stage":1,"trigger_price":"105","cumulative_close_bps":"5000","filled_ns":null}],"initial_quantity":"3","reduced_quantity":qty}}}),false).unwrap();
    }
    let difference = left.compare(&right).unwrap();
    assert_eq!(difference["partial_exit_ns"], "9");
    assert!(difference["signal_ns"].is_null() && difference["order_ns"].is_null());
}

#[cfg(test)]
#[test]
fn first_pause_can_precede_a_changed_order_or_signal() {
    let (mut a, mut b) = (Trace::sample(), Trace::sample());
    for (trace, control) in [
        (&mut a, Value::Null),
        (
            &mut b,
            json!({"paused_since_ns":"7","active_rules":["daily-loss-limit"],"blocked":false,"cancel_requested":false}),
        ),
    ] {
        trace
            .decision(
                json!({"timestamp_ns":"7","reason":"hold","management":{"entry_control":control}}),
                false,
            )
            .unwrap();
    }
    let difference = a.compare(&b).unwrap();
    assert_eq!(difference["entry_control_ns"], "7");
    assert!(difference["signal_ns"].is_null() && difference["order_ns"].is_null());
}
#[cfg(test)]
#[test]
fn sizing_and_protection_diverge_before_order_and_exit() {
    let (mut a, mut b) = (Trace::sample(), Trace::sample());
    for (at, left, right) in [
        (1, json!({"risk_budget":"1"}), json!({"risk_budget":"2"})),
        (2, json!({"stop_loss":"80"}), json!({"stop_loss":"82"})),
    ] {
        for (trace, state) in [(&mut a, left), (&mut b, right)] {
            trace
                .decision(
                    json!({"timestamp_ns":at.to_string(),"reason":"hold","management":state}),
                    false,
                )
                .unwrap();
        }
    }
    let difference = a.compare(&b).unwrap();
    assert_eq!(difference["sizing_ns"], "1");
    assert_eq!(difference["protection_ns"], "2");
    assert!(difference["order_ns"].is_null() && difference["signal_ns"].is_null());
}
#[cfg(test)]
#[test]
fn unrelated_ids_do_not_shift_first_business_difference() {
    let mut a = Trace::sample();
    let mut b = Trace::sample();
    let row = json!({"timestamp_ns":"5","reason":"open","action":"BUY","order_quantity":"1","order_id":"a","order_status":"FILLED",
        "lifecycle":{"terminal_ns":"9","terminal_reason":"FILLED"}});
    a.decision(row.clone(), false).unwrap();
    let mut other = row;
    other["order_id"] = json!("another-run");
    b.decision(other, false).unwrap();
    assert!(
        a.compare(&b)
            .unwrap()
            .as_object()
            .unwrap()
            .values()
            .all(Value::is_null)
    );
    a.decision(json!({"timestamp_ns":"11","reason":"open","action":"BUY","order_status":"CANCELLED","order_id":null,"unfilled_reason":"INPUT_EXHAUSTED"}), false).unwrap();
    b.decision(
        json!({"timestamp_ns":"11","reason":"hold","order_id":null}),
        false,
    )
    .unwrap();
    let result = a.compare(&b).unwrap();
    assert_eq!(result["signal_ns"], "11");
    assert_eq!(result["signal"]["left"]["reason"], "open");
    assert_eq!(result["signal"]["right"]["reason"], "hold");
    assert!(result["order_ns"].is_null() && result["terminal_ns"].is_null());
    a.fees.push(point(12, &json!("0.01")));
    b.fees.push(point(11, &json!("0.02")));
    a.trades.push(point(7, &json!("1")));
    assert_eq!(a.compare(&b).unwrap()["fee_ns"], "11");
    assert_eq!(b.compare(&a).unwrap()["trade_ns"], "7");
    b.signals[0].0 += 1;
    assert!(a.compare(&b).is_err());
}

#[cfg(test)]
#[test]
fn comparison_separates_predicates_position_application_and_cycle_closure() {
    let mut a = Trace::sample();
    let mut b = Trace::sample();
    let mut row = json!({"timestamp_ns":"12","order_id":null,"conditions":{"entry":{"matched":true,"items":[{"matched":true,"left_value":"10"}]}}});
    a.decision(row.clone(), false).unwrap();
    row["conditions"]["entry"]["items"][0]["left_value"] = json!("11");
    b.decision(row.clone(), false).unwrap();
    row["timestamp_ns"] = json!("13");
    a.decision(row.clone(), false).unwrap();
    row["conditions"]["entry"]["items"][0]["matched"] = json!(false);
    b.decision(row, false).unwrap();
    a.positions = vec![(14, "1".into()), (16, "0".into())];
    b.positions = vec![(14, "1".into()), (17, "0".into())];
    a.cycles.push(r#"{"net_pnl":"2"}"#.into());
    let report = a.compare(&b).unwrap();
    assert_eq!(report["condition_ns"], "13");
    assert_eq!(
        report["position"],
        json!({"applied_ns":"16","left":"0","right":"1"})
    );
    assert_eq!(report["cycle"]["cycle"], "1");
    assert_eq!(report["cycle"]["left"]["net_pnl"], "2");
    assert!(report["cycle"]["right"].is_null());
}

#[cfg(test)]
#[test]
fn rejected_perpetual_intents_differ_before_admission() {
    let row = json!({"timestamp_ns":"17","reason":"open","target_quantity":null,
        "order_id":null,"order_status":"REJECTED","action":"BUY","order_quantity":"0.002",
        "limit_price":"60000","unfilled_reason":"EXECUTION_RISK_DENIED"});
    let mut left = Trace::sample();
    left.decision(row.clone(), true).unwrap();
    for (key, value) in [
        ("order_quantity", "0.003"),
        ("limit_price", "60100"),
        ("action", "SELL"),
    ] {
        let mut other = row.clone();
        other[key] = json!(value);
        let mut right = Trace::sample();
        right.decision(other, true).unwrap();
        let d = left.compare(&right).unwrap();
        assert_eq!(d["signal_ns"], "17");
        assert!(d["order_ns"].is_null() && d["terminal_ns"].is_null() && d["trade_ns"].is_null());
    }
}
