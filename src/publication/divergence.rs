//! 只在已复核的固定发布上提取业务时序。不同作业的订单、成交和账户序号不参与比较。
use super::{Error, Member, Result, analysis, array, content, ensure, pages, signals, text};
use crate::memory::{MemoryCharge, MemoryManager, MemoryReservation};
use onlyalpha_json::{Value, json};
use onlyalpha_strategy::partial::DrawdownStage;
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

#[derive(Clone, Copy)]
enum ManagedSale {
    DrawdownReduce,
    DailyReduce,
    DrawdownExit,
    DailyExit,
    PartialProfit,
}

impl ManagedSale {
    fn from_reason(reason: &str) -> Option<Self> {
        match reason {
            r if DrawdownStage::from_reason(r).is_some_and(|s| {
                s.source() != onlyalpha_strategy::partial::ReductionSource::Account
            }) =>
            {
                Some(Self::DailyReduce)
            }
            r if DrawdownStage::from_reason(r).is_some() => Some(Self::DrawdownReduce),
            "drawdown-exit" => Some(Self::DrawdownExit),
            "daily-loss-exit" | "daily-drawdown-exit" => Some(Self::DailyExit),
            r if onlyalpha_strategy::partial::PartialStage::from_reason(r).is_some() => {
                Some(Self::PartialProfit)
            }
            _ => None,
        }
    }

    fn partial(self) -> bool {
        matches!(
            self,
            Self::DrawdownReduce | Self::DailyReduce | Self::PartialProfit
        )
    }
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
    size_control: Vec<Point>,
    drawdown_control: Vec<Point>,
    drawdown_pause: Vec<Point>,
    drawdown_probe: Vec<Point>,
    drawdown_position: Vec<Point>,
    managed_sale: Option<(ManagedSale, i64)>,
    entry_control: Vec<Point>,
    daily_exit: Vec<Point>,
    daily_size: Vec<Point>,
    daily_reduction: Vec<Point>,
    partial_exit: Vec<Point>,
    pub(crate) risk: Value,
    fees: Vec<Point>,
    nav: Vec<Point>,
}
impl Trace {
    pub(super) fn reserve(manager: &MemoryManager, bars: usize, fills: usize) -> Result<Self> {
        let size = bars
            .checked_mul(20)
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
            size_control: Vec::with_capacity(bars),
            drawdown_control: Vec::with_capacity(bars),
            drawdown_pause: Vec::with_capacity(bars),
            drawdown_probe: Vec::with_capacity(bars),
            drawdown_position: Vec::with_capacity(bars),
            managed_sale: None,
            entry_control: Vec::with_capacity(bars),
            daily_exit: Vec::with_capacity(bars),
            daily_size: Vec::with_capacity(bars),
            daily_reduction: Vec::with_capacity(bars),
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
        let size = &state["size_control"];
        let drawdown = &state["drawdown_control"];
        let pause = &drawdown["pause"];
        let position = &drawdown["position"];
        let control = &state["entry_control"];
        let reduction = &control["daily_reduction"];
        let reason = row["reason"].as_str();
        let sale = reason.and_then(ManagedSale::from_reason);
        // 单挂单模型只按原受理单及其终态时刻归属等待和撤单。
        let waiting = self
            .managed_sale
            .filter(|(_, end)| {
                at <= *end
                    && matches!(
                        reason,
                        Some(
                            "partial-pending"
                                | "partial-exit-cancel"
                                | "cancel-pending"
                                | "pending-timeout"
                                | "order-unconfirmed"
                        )
                    )
            })
            .map(|(sale, _)| sale);
        // 永续直接返回合约卖量，余仓目标由已复核的回撤保护状态提供。
        let target = match (perpetual, sale) {
            (true, Some(ManagedSale::DrawdownReduce)) => &position["target_quantity"],
            (true, Some(ManagedSale::DailyReduce)) => {
                // 同柱可触发多个来源。按原单原因定位本次目标，不能用最后列出的档位。
                let mut matches = array(&reduction["stages"])?
                    .iter()
                    .filter(|step| step["reason"] == row["reason"]);
                let target = &matches.next().ok_or(Error::Integrity)?["target_quantity"];
                ensure(target.is_string() && matches.next().is_none())?;
                target
            }
            _ => &row["target_quantity"],
        };
        let terms = [target, &row["order_quantity"], &row["limit_price"]];
        if !position.is_null() {
            // 只有回撤清仓已触线时，原分批止盈单的撤回才与回撤有关。
            let pending = waiting.is_some_and(|s| {
                matches!(s, ManagedSale::DrawdownReduce | ManagedSale::DrawdownExit)
                    || (matches!(s, ManagedSale::PartialProfit | ManagedSale::DailyReduce)
                        && !position["exit_trigger_ns"].is_null())
            });
            let action = reason.filter(|r| {
                pending
                    || matches!(sale, Some(ManagedSale::DrawdownReduce))
                    || matches!(*r, "drawdown-exit" | "drawdown-below-minimum")
            });
            self.drawdown_position
                .push(point(at, &json!([position, action, action.map(|_| terms)])));
        }
        if !pause.is_null() {
            if pause["phase"] == "PAUSED" || pause["resumed_ns"] == row["timestamp_ns"] {
                self.drawdown_pause.push(point(
                    at,
                    &json!([
                        pause["phase"],
                        pause["paused_ns"],
                        pause["remaining_bars"],
                        pause["repaused_ns"]
                    ]),
                ));
            }
            if !pause["probe_size_bps"].is_null() || pause["probe_closed_ns"] == row["timestamp_ns"]
            {
                self.drawdown_probe.push(point(
                    at,
                    &json!([
                        pause["phase"],
                        pause["probe_size_bps"],
                        pause["probe_binding"],
                        pause["probe_count"],
                        pause["probe_opened_ns"],
                        pause["probe_closed_ns"],
                        pause["probe_pnl"]
                    ]),
                ));
            }
        }
        // 高点和权益由曲线比较。只对实际生效的回撤档位、确认进度及恢复事件报首差。
        if drawdown["stage"].as_u64().is_some_and(|v| v > 0) || drawdown["restored"] == true {
            self.drawdown_control.push(point(
                at,
                &json!([
                    drawdown["stage"],
                    drawdown["size_bps"],
                    drawdown["confirmed_bars"],
                    drawdown["reduced"],
                    drawdown["restored"]
                ]),
            ));
        }
        let daily_size = &size["daily"];
        if !daily_size["loss"].is_null()
            || !daily_size["drawdown"].is_null()
            || daily_size["loss_recovery"].is_object()
            || daily_size["drawdown_recovery"].is_object()
            || daily_size["restored"] == true
        {
            // 配置差异单独列出。到实际确认进度或退档发生分歧时再计为行为首差。
            let mut evidence = daily_size.clone();
            for key in ["loss", "drawdown", "loss_recovery", "drawdown_recovery"] {
                if let Some(hit) = evidence.get_mut(key).and_then(Value::as_object_mut) {
                    hit.remove("restore_bps");
                    hit.remove("required_bars");
                }
            }
            self.daily_size.push(point(at, &evidence));
        }
        // 尚未命中任何缩放限制时，参数差异不应提前成为交易行为首差。
        if size["effective_bps"]
            .as_i64()
            .is_some_and(|bps| bps < 10000)
            || size["restored"] == true
        {
            // 开仓时点、取整手数和预算由 signal_ns、sizing_ns 比较。
            self.size_control.push(point(
                at,
                &json!([
                    size["loss_stage"],
                    size["consecutive_losses"],
                    size["exit_reason"],
                    size["exit_bps"].as_i64().unwrap_or(10000),
                    size["loss_bps"],
                    size["effective_bps"],
                    size["source"],
                    size["restored"],
                    size["restored_ns"]
                ]),
            ));
        }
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
        // 未配置止盈档位时也比较实际回撤减仓。整仓委托及其超时不属减仓动作。
        let reducing = sale.is_some_and(ManagedSale::partial);
        let partial_action = reason.filter(|r| {
            reducing
                || waiting.is_some_and(ManagedSale::partial)
                || matches!(
                    *r,
                    "partial-no-increase"
                        | "partial-below-minimum"
                        | "drawdown-below-minimum"
                        | "daily-reduce-below-minimum"
                )
        });
        if !partial.is_null() || partial_action.is_some() {
            self.partial_exit.push(point(
                at,
                &json!([partial, partial_action, reducing.then_some(terms)]),
            ));
        }
        let daily_reduce = matches!(sale, Some(ManagedSale::DailyReduce));
        let pending_reduce = matches!(waiting, Some(ManagedSale::DailyReduce));
        if !reduction.is_null() || daily_reduce || pending_reduce {
            let action = reason.filter(|r| {
                daily_reduce
                    || pending_reduce
                    || *r == "daily-reduce-below-minimum"
                    || (reduction["pending_buy"] == true
                        && matches!(
                            *r,
                            "risk-entry-cancel"
                                | "cancel-pending"
                                | "pending-timeout"
                                | "order-unconfirmed"
                        ))
            });
            self.daily_reduction.push(point(
                at,
                &json!([reduction, action, daily_reduce.then_some(terms)]),
            ));
        }
        let daily = &control["daily_exit"];
        let daily_sale = matches!(sale, Some(ManagedSale::DailyExit));
        if !daily.is_null() || daily_sale || matches!(waiting, Some(ManagedSale::DailyExit)) {
            // 已有整仓卖单时，各策略自己的维持原因只参与信号对比。
            let action = reason.filter(|r| {
                daily_sale
                    || matches!(
                        *r,
                        "daily-exit-pending"
                            | "risk-entry-cancel"
                            | "partial-exit-cancel"
                            | "partial-pending"
                            | "pending-timeout"
                            | "cancel-pending"
                            | "order-unconfirmed"
                    )
            });
            self.daily_exit.push(point(
                at,
                &json!([daily, action, daily_sale.then_some(terms)]),
            ));
        }
        // 比较实际生效的开仓限制，未触发的配置只出现在参数差异中。
        if !control["paused_since_ns"].is_null() || control["cancel_requested"] == true {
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
        } else if size["below_minimum"] == true || row["reason"] == "size-out-of-range" {
            // 数量计算已完成，但没有可提交的委托。
            Value::String(text(&size["adjusted_quantity"])?.to_owned())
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
        // 不同原计划可能缩到同一手数或预算。只在发生变化时补入原值，
        // 避免因一侧显式设置 100% 而将相同的开仓计划判为不同。
        let changed_from = |original: &str, adjusted: &str| {
            (size[original] != size[adjusted]).then_some(&size[original])
        };
        self.sizing.push(point(
            at,
            &json!([
                opening,
                changed_from("original_quantity", "adjusted_quantity"),
                changed_from("original_budget", "adjusted_budget"),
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
            self.managed_sale = sale.map(|sale| (sale, terminal));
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
        signals::project(
            members,
            stats,
            0..bars,
            signals::Projection::Comparison,
            |row| {
                if let Some(summary) = summary.as_mut() {
                    summary.observe(&row, items)?;
                }
                trace.decision(row, perpetual)
            },
        )?;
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
            "daily_exit_ns":first(&self.daily_exit,&other.daily_exit),
            "daily_size_ns":first(&self.daily_size,&other.daily_size),
            "daily_reduction_ns":first(&self.daily_reduction,&other.daily_reduction),
            "partial_exit_ns":first(&self.partial_exit,&other.partial_exit),
            "risk_progress_ns":first(&self.risk_progress,&other.risk_progress),
            "time_exit_ns":first(&self.time_exit,&other.time_exit),
            "reentry_ns":first(&self.reentry,&other.reentry),
            "size_control_ns":first(&self.size_control,&other.size_control),
            "drawdown_control_ns":first(&self.drawdown_control,&other.drawdown_control),
            "drawdown_pause_ns":first(&self.drawdown_pause,&other.drawdown_pause),
            "drawdown_probe_ns":first(&self.drawdown_probe,&other.drawdown_probe),
            "drawdown_position_ns":first(&self.drawdown_position,&other.drawdown_position),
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
fn partial_exit_includes_drawdown_sales_without_a_profit_ladder() {
    let trace =
        |basis: &str, target: &str, sell: Option<&str>, price: Option<&str>, perpetual: bool| {
            let mut t = Trace::sample();
            t.decision(
                json!({"timestamp_ns":"7","reason":"drawdown-reduce",
                "management":{"drawdown_control":{"position":{"reduce_trigger_ns":"7",
                    "basis_quantity":basis,"target_quantity":target}}},
                "target_quantity":(!perpetual).then_some(target),
                "order_quantity":sell,"limit_price":price,
                "unfilled_reason":sell.is_none().then_some("SPOT_LIMIT_RULES")}),
                perpetual,
            )
            .unwrap();
            t
        };
    for (a, b) in [
        (
            trace("10", "7", Some("3"), Some("100"), true),
            trace("10", "5", Some("5"), Some("100"), true),
        ),
        // 同价、同卖量，模拟步长为 1。减半时 10 和 11 均卖 5 手，余仓不同。
        (
            trace("10", "5", Some("5"), Some("100"), true),
            trace("11", "6", Some("5"), Some("100"), true),
        ),
        (
            trace("10", "7", Some("3"), Some("100"), false),
            trace("10", "7", Some("3"), Some("99"), false),
        ),
        (
            trace("10", "7", None, None, false),
            trace("10", "5", None, None, false),
        ),
    ] {
        let d = a.compare(&b).unwrap();
        assert_eq!(d["partial_exit_ns"], "7");
        assert_eq!(d["drawdown_position_ns"], "7");
        assert!(a.compare(&a).unwrap()["partial_exit_ns"].is_null());
    }
}

#[cfg(test)]
#[test]
fn partial_exit_compares_the_selected_daily_target_on_perpetual_orders() {
    // 模拟合约步长一手。持仓 10 或 11 手，二档累计减半都卖 5 手，但目标余仓不同。
    let trace = |held: &str, target: &str| {
        let mut t = Trace::sample();
        t.decision(json!({"timestamp_ns":"7","reason":"daily-loss-reduce-2","action":"SELL",
            "order_quantity":"5","limit_price":"100","target_quantity":null,
            "management":{"position_quantity":held,"entry_control":{"daily_reduction":{"basis_quantity":held,"stages":[
                {"reason":"daily-loss-reduce","target_quantity":"8"},
                {"reason":"daily-loss-reduce-2","target_quantity":target},
                {"reason":"daily-drawdown-reduce","target_quantity":"9"}
            ]}}}}),true).unwrap();
        t
    };
    let a = trace("10", "5");
    let d = a.compare(&trace("11", "6")).unwrap();
    assert_eq!(d["daily_reduction_ns"], "7");
    assert_eq!(d["partial_exit_ns"], "7");
    assert!(d["drawdown_position_ns"].is_null());
    assert!(a.compare(&a).unwrap()["partial_exit_ns"].is_null());
    let stage = json!({"reason":"daily-loss-reduce-2","target_quantity":"5"});
    for (stages, expected) in [
        (json!([]), Error::Integrity),
        (
            json!([{"reason":"daily-loss-reduce","target_quantity":"5"}]),
            Error::Integrity,
        ),
        (json!([stage, stage]), Error::Mismatch),
    ] {
        let mut t = Trace::sample();
        let row = json!({"timestamp_ns":"7","reason":"daily-loss-reduce-2","action":"SELL",
            "order_quantity":"5","limit_price":"100","management":{"entry_control":{"daily_reduction":{"stages":stages}}}});
        assert_eq!(t.decision(row, true), Err(expected));
    }
}

#[cfg(test)]
#[test]
fn drawdown_first_difference_waits_for_the_second_trigger() {
    let trace = |target: &str, sell: &str| {
        let mut t = Trace::reserve(&super::report_manager(), 2, 0).unwrap();
        let first = json!({"stage":1,"trigger_ns":"5","target_quantity":"7"});
        t.decision(json!({"timestamp_ns":"5","reason":"drawdown-reduce","order_quantity":"3",
            "management":{"drawdown_control":{"position":{"stage":1,"stages":[first],"target_quantity":"7"}}}}),true).unwrap();
        t.decision(json!({"timestamp_ns":"8","reason":"drawdown-reduce-2","order_quantity":sell,
            "management":{"drawdown_control":{"position":{"stage":2,"stages":[first,{"stage":2,"trigger_ns":"8","target_quantity":target}],"target_quantity":target}}}}),true).unwrap();
        t
    };
    let d = trace("4", "3").compare(&trace("3", "4")).unwrap();
    assert_eq!(d["drawdown_position_ns"], "8");
    assert_eq!(d["partial_exit_ns"], "8");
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
fn drawdown_wait_follows_the_accepted_sale_when_profit_taking_is_also_enabled() {
    let trace = |sale: &str, wait: &str, exit: bool| {
        let mut t = Trace::reserve(&super::report_manager(), 2, 0).unwrap();
        let position = json!({"reduce_trigger_ns":"6",
            "target_quantity":DrawdownStage::from_reason(sale).is_some().then_some("0.005"),"reached_ns":null,
            "exit_trigger_ns":(sale=="drawdown-exit").then_some("7")});
        t.decision(
            json!({"timestamp_ns":"7","reason":sale,"action":"SELL","order_id":"original",
            "order_quantity":if matches!(sale,"condition-close"|"drawdown-exit"|"daily-loss-exit") {"0.010"} else {"0.005"},
            "lifecycle":{"terminal_ns":"10"},
            "management":{"drawdown_control":{"position":position},
            "entry_control":{"daily_reduction":sale.starts_with("daily-").then_some(json!({"stages":[{"reason":sale,"target_quantity":"0.005"}]}))}}}),
            true,
        )
        .unwrap();
        let mut position = position;
        if exit {
            position["exit_trigger_ns"] = json!("8");
        }
        t.decision(
            json!({"timestamp_ns":"8","reason":wait,
            "management":{"drawdown_control":{"position":position}}}),
            true,
        )
        .unwrap();
        t
    };
    for (sale, exit, wait, expected) in [
        ("partial-take-profit", false, "partial-pending", Value::Null),
        (
            "partial-take-profit",
            true,
            "partial-exit-cancel",
            json!("8"),
        ),
        ("condition-close", true, "condition-hold", Value::Null),
        ("daily-loss-exit", true, "condition-hold", Value::Null),
        ("drawdown-reduce", false, "partial-pending", json!("8")),
        ("drawdown-reduce-2", false, "partial-pending", json!("8")),
        ("daily-loss-reduce", false, "partial-pending", Value::Null),
        (
            "daily-drawdown-reduce-2",
            true,
            "partial-exit-cancel",
            json!("8"),
        ),
        ("drawdown-exit", false, "condition-hold", json!("8")),
    ] {
        let a = trace(sale, wait, exit);
        let b = trace(sale, "pending-timeout", exit);
        let diff = a.compare(&b).unwrap();
        assert_eq!(diff["drawdown_position_ns"], expected);
        if matches!(sale, "daily-loss-reduce" | "daily-drawdown-reduce-2") {
            assert_eq!(diff["daily_reduction_ns"], "8");
        } else {
            assert!(diff["daily_reduction_ns"].is_null());
        }
        if matches!(
            sale,
            "condition-close" | "drawdown-exit" | "daily-loss-exit"
        ) {
            assert!(diff["partial_exit_ns"].is_null());
        } else {
            assert_eq!(diff["partial_exit_ns"], "8");
        }
    }
}

#[cfg(test)]
#[test]
fn drawdown_position_ignores_later_profit_order_waits() {
    let trace = |reason: &str, target: &str| {
        let mut t = Trace::sample();
        t.decision(json!({"timestamp_ns":"9","reason":reason,"management":{
            "partial_exit":{"initial_quantity":"10"},
            "drawdown_control":{"position":{"reduce_trigger_ns":"6","target_quantity":target,"reached_ns":"7"}}
        }}),true).unwrap();
        t
    };
    let a = trace("hold", "8");
    for reason in ["partial-pending", "partial-exit-cancel", "cancel-pending"] {
        let diff = a.compare(&trace(reason, "8")).unwrap();
        assert!(diff["drawdown_position_ns"].is_null());
    }
    assert_eq!(
        a.compare(&trace("hold", "7")).unwrap()["drawdown_position_ns"],
        "9"
    );
    assert_eq!(
        a.compare(&trace("drawdown-exit", "8")).unwrap()["drawdown_position_ns"],
        "9"
    );
}

#[cfg(test)]
#[test]
fn drawdown_pause_and_probe_compare_only_observed_transitions() {
    let trace = |phase: &str, remaining: &str, size: Option<i64>, binding: bool| {
        let mut t = Trace::sample();
        t.decision(
            json!({"timestamp_ns":"9","reason":"cooldown","management":{
                "drawdown_control":{"stage":2,"pause":{"phase":phase,
                    "remaining_bars":remaining,"probe_size_bps":size,"probe_binding":binding}}
            }}),
            true,
        )
        .unwrap();
        t
    };
    let d = trace("PAUSED", "2", None, false)
        .compare(&trace("PAUSED", "1", None, false))
        .unwrap();
    assert_eq!(d["drawdown_pause_ns"], "9");
    assert!(d["drawdown_probe_ns"].is_null());
    let tied = trace("PROBE", "0", Some(2500), true);
    let covered = trace("PROBE", "0", Some(2500), false);
    assert_eq!(tied.compare(&covered).unwrap()["drawdown_probe_ns"], "9");
    let d = tied
        .compare(&trace("PROBE", "0", Some(2000), true))
        .unwrap();
    assert_eq!(d["drawdown_probe_ns"], "9");
    for key in [
        "drawdown_pause_ns",
        "drawdown_control_ns",
        "sizing_ns",
        "order_ns",
    ] {
        assert!(d[key].is_null());
    }
}

#[cfg(test)]
#[test]
fn drawdown_confirmation_can_differ_before_an_order_or_a_size_change() {
    let trace = |stage, confirmed| {
        let mut t = Trace::sample();
        t.decision(
            json!({"timestamp_ns":"9","reason":"cooldown","management":{
                "drawdown_control":{"stage":stage,"confirmed_bars":confirmed,"restored":false},
                "size_control":{"effective_bps":3500,"source":"LOSS"}
            }}),
            true,
        )
        .unwrap();
        t
    };
    let d = trace(2, "1").compare(&trace(2, "0")).unwrap();
    assert_eq!(d["drawdown_control_ns"], "9");
    for key in ["size_control_ns", "sizing_ns", "order_ns", "signal_ns"] {
        assert!(d[key].is_null());
    }
    assert!(trace(0, "0").compare(&trace(0, "0")).unwrap()["drawdown_control_ns"].is_null());
}

#[cfg(test)]
#[test]
fn below_minimum_compares_quantities_without_inventing_orders() {
    let trace = |quantity: &str| {
        let mut t = Trace::sample();
        t.decision(json!({"timestamp_ns":"13","reason":"size-reduced-below-minimum",
            "management":{"size_control":{"effective_bps":100,"below_minimum":true,"adjusted_quantity":quantity}}}), false).unwrap();
        t
    };
    let d = trace("0.00003").compare(&trace("0.00006")).unwrap();
    assert_eq!(d["sizing_ns"], "13");
    assert!(d["size_control_ns"].is_null());
    let mut idle = Trace::sample();
    idle.decision(
        json!({"timestamp_ns":"13","reason":"condition-hold",
        "management":{"size_control":{"effective_bps":100}}}),
        false,
    )
    .unwrap();
    let early = idle.compare(&trace("0.00006")).unwrap();
    assert_eq!(early["sizing_ns"], "13");
    assert!(early["size_control_ns"].is_null());
    assert!(d["signal_ns"].is_null() && d["order_ns"].is_null());
}

#[cfg(test)]
#[test]
fn precision_holds_compare_scaled_and_unscaled_quantities_without_orders() {
    let trace = |quantity: &str, budget: Option<&str>, perpetual| {
        let mut trace = Trace::sample();
        trace
            .decision(
                json!({"timestamp_ns":"11","reason":"size-out-of-range",
                "management":{"target_notional":budget,"size_control":{
                    "effective_bps":if budget.is_some() { 10000 } else { 5100 },
                    "below_minimum":false,"adjusted_quantity":quantity
                }}}),
                perpetual,
            )
            .unwrap();
        trace
    };
    for (left, right, budget) in [
        (
            "509999999999999999999999999.49",
            "509999999999999999999999998.47",
            None,
        ),
        (
            "166666666666666666666666.66665",
            "163934426229508196721311.47539",
            Some("9999999999999999999999999999"),
        ),
    ] {
        for perpetual in [false, true] {
            let a = trace(left, budget, perpetual);
            let diff = a.compare(&trace(right, budget, perpetual)).unwrap();
            assert_eq!(diff["sizing_ns"], "11");
            assert!(diff["signal_ns"].is_null() && diff["order_ns"].is_null());
            assert!(diff["size_control_ns"].is_null());
            assert!(a.compare(&trace(left, budget, perpetual)).unwrap()["sizing_ns"].is_null());
        }
    }
}

#[cfg(test)]
#[test]
fn equal_adjusted_sizes_still_compare_original_quantities_and_budgets() {
    // 两份原计划按不同的比例缩量后数量相同，并且都超过目标精度。
    let trace =
        |original: &str, bps: i64, budget: Option<&str>| {
            let mut t = Trace::sample();
            let adjusted = budget.map(|_| "255000000000000000000000002.55");
            t.decision(json!({"timestamp_ns":"11","reason":"size-out-of-range",
            "management":{"target_notional":adjusted,"size_control":{
                "effective_bps":bps,"reduced":true,
                "original_quantity":original,"adjusted_quantity":"255000000000000000000000002.55",
                "original_budget":budget,"adjusted_budget":adjusted
            }}}), false).unwrap();
            t
        };
    let (left, right) = ("500000000000000000000000005", "300000000000000000000000003");
    for (a, b) in [(None, None), (Some(left), Some(right))] {
        let diff = trace(left, 5100, a)
            .compare(&trace(right, 8500, b))
            .unwrap();
        assert_eq!(diff["sizing_ns"], "11");
        assert_eq!(diff["size_control_ns"], "11");
        assert!(diff["signal_ns"].is_null() && diff["order_ns"].is_null());
    }
    // 永续限价 50000、步长 0.001。原数量均为 0.002，缩至 44 后均不足一手。
    let budget_only = |amount: &str, bps: i64| {
        let mut t = Trace::sample();
        t.decision(
            json!({"timestamp_ns":"12","reason":"size-reduced-below-minimum",
            "management":{"target_notional":"44","size_control":{
                "effective_bps":bps,"reduced":true,"below_minimum":true,
                "original_quantity":"0.002","adjusted_quantity":"0",
                "original_budget":amount,"adjusted_budget":"44"
            }}}),
            true,
        )
        .unwrap();
        t
    };
    let diff = budget_only("100", 4400)
        .compare(&budget_only("110", 4000))
        .unwrap();
    assert_eq!(diff["sizing_ns"], "12");
    assert!(diff["signal_ns"].is_null() && diff["order_ns"].is_null());
}

#[cfg(test)]
#[test]
fn no_exit_reduction_and_explicit_full_size_have_the_same_behavior() {
    let trace = |exit: Option<i64>| {
        let mut t = Trace::sample();
        t.decision(
            json!({"timestamp_ns":"4","reason":"cooldown","management":{"size_control":{
                "exit_reason":"stop-loss","exit_bps":exit,"loss_bps":7500,"effective_bps":7500,
                "loss_stage":1,"source":"LOSS","restored":false
            }}}),
            false,
        )
        .unwrap();
        t
    };
    let a = trace(None);
    assert!(a.compare(&trace(Some(10000))).unwrap()["size_control_ns"].is_null());
    assert_eq!(
        a.compare(&trace(Some(9000))).unwrap()["size_control_ns"],
        "4"
    );
}

#[cfg(test)]
#[test]
fn daily_size_compares_only_active_evidence_or_rollover() {
    let trace = |daily: Value| {
        let mut t = Trace::sample();
        t.decision(
            json!({"timestamp_ns":"4","reason":"cooldown","management":{
            "size_control":{"effective_bps":2000,"source":"LOSS","daily":daily}}}),
            false,
        )
        .unwrap();
        t
    };
    let off = trace(Value::Null);
    assert!(
        off.compare(&trace(
            json!({"loss":null,"drawdown":null,"restored":false})
        ))
        .unwrap()["daily_size_ns"]
            .is_null()
    );
    let progress = |bars: &str, required: &str| {
        trace(json!({"loss":{
            "stage":1,"confirmed_bars":bars,"required_bars":required
        }}))
    };
    for event in ["loss_recovery", "drawdown_recovery"] {
        let retreat = |line: i64, stage: usize| {
            let mut daily = json!({});
            daily[event] = json!({"from_stage":stage,"to_stage":stage-1,
                "restore_bps":line,"confirmed_bars":"2"});
            trace(daily)
        };
        let a = retreat(30, 1);
        assert!(a.compare(&retreat(50, 1)).unwrap()["daily_size_ns"].is_null());
        assert_eq!(a.compare(&retreat(30, 2)).unwrap()["daily_size_ns"], "4");
    }
    let start = progress("0", "2");
    assert!(start.compare(&progress("0", "3")).unwrap()["daily_size_ns"].is_null());
    assert_eq!(
        start.compare(&progress("1", "2")).unwrap()["daily_size_ns"],
        "4"
    );
    for daily in [
        json!({"loss_recovery":{"from_stage":1,"to_stage":0}}),
        json!({"drawdown_recovery":{"from_stage":1,"to_stage":0}}),
        json!({"loss":{"size_bps":5000,"binding":false}}),
        json!({"drawdown":{"size_bps":4000}}),
        json!({"restored":true}),
    ] {
        let delta = off.compare(&trace(daily)).unwrap();
        assert_eq!(delta["daily_size_ns"], "4");
        for name in [
            "size_control_ns",
            "signal_ns",
            "order_ns",
            "daily_reduction_ns",
        ] {
            assert!(delta[name].is_null(), "{name}");
        }
    }
}

#[cfg(test)]
#[test]
fn size_control_identifies_a_change_while_reentry_is_blocked() {
    let trace = |bps: i64, restored: bool| {
        let mut t = Trace::sample();
        t.decision(
            json!({"timestamp_ns":"4","reason":"cooldown",
            "management":{"size_control":{"effective_bps":bps,"restored":restored}}}),
            false,
        )
        .unwrap();
        t
    };
    let a = trace(5000, false);
    let d = a.compare(&trace(7500, false)).unwrap();
    assert_eq!(d["size_control_ns"], "4");
    assert!(d["signal_ns"].is_null() && d["order_ns"].is_null());
    assert!(a.compare(&a).unwrap()["size_control_ns"].is_null());
    assert_eq!(
        trace(10000, true).compare(&trace(10000, false)).unwrap()["size_control_ns"],
        "4"
    );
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
fn daily_exit_ignores_ordinary_holds_but_tracks_pending_actions() {
    let trace = |reason: &str| {
        let mut t = Trace::reserve(&super::report_manager(), 2, 0).unwrap();
        t.decision(json!({"timestamp_ns":"7","reason":"daily-loss-exit","action":"SELL",
            "order_id":"close","order_quantity":"1","limit_price":"99","lifecycle":{"terminal_ns":"10"},
            "management":{"entry_control":{"daily_exit":{"trigger_ns":"7","reason":"daily-loss-exit"}}}}),false).unwrap();
        t.decision(json!({"timestamp_ns":"8","reason":reason,"action":"HOLD",
            "management":{"entry_control":{"daily_exit":{"trigger_ns":"7","reason":"daily-loss-exit"}}}}),false).unwrap();
        t
    };
    let a = trace("condition-hold");
    let difference = a.compare(&trace("threshold-hold")).unwrap();
    assert!(difference["daily_exit_ns"].is_null());
    assert_eq!(difference["signal_ns"], "8");
    assert_eq!(
        a.compare(&trace("pending-timeout")).unwrap()["daily_exit_ns"],
        "8"
    );
}

#[cfg(test)]
#[test]
fn daily_reduction_can_cancel_an_entry_without_pausing_entries() {
    let (mut a, mut b) = (Trace::sample(), Trace::sample());
    for (trace, cancel) in [(&mut a, true), (&mut b, false)] {
        trace.decision(json!({"timestamp_ns":"11","reason":if cancel {"risk-entry-cancel"} else {"condition-hold"},
          "management":{"entry_control":{"paused_since_ns":null,"active_rules":[],"blocked":false,"cancel_requested":cancel,
            "daily_reduction":cancel.then_some(json!({"pending_buy":true,"basis_quantity":null}))}}}),false).unwrap();
    }
    let d = a.compare(&b).unwrap();
    assert_eq!(d["entry_control_ns"], "11");
    assert_eq!(d["daily_reduction_ns"], "11");
    assert!(d["daily_exit_ns"].is_null());
}

#[cfg(test)]
#[test]
fn daily_reduction_differences_track_trigger_evidence_separately_from_sales() {
    let (mut a, mut b) = (Trace::sample(), Trace::sample());
    for (trace, basis) in [(&mut a, "100"), (&mut b, "105")] {
        trace
            .decision(
                json!({"timestamp_ns":"7","reason":"condition-hold",
           "management":{"entry_control":{"daily_reduction":{"basis_quantity":"10",
             "stages":[{"trigger_ns":"7","basis_equity":basis,"target_quantity":"7"}]}}}}),
                false,
            )
            .unwrap();
    }
    let d = a.compare(&b).unwrap();
    assert_eq!(d["daily_reduction_ns"], "7");
    for key in [
        "daily_exit_ns",
        "entry_control_ns",
        "partial_exit_ns",
        "drawdown_position_ns",
        "signal_ns",
    ] {
        assert!(d[key].is_null(), "{key}");
    }
}

#[cfg(test)]
#[test]
fn daily_trigger_can_diverge_while_the_same_sale_is_being_cancelled() {
    let (mut a, mut b) = (Trace::sample(), Trace::sample());
    for (trace, reason) in [(&mut a, "daily-loss-exit"), (&mut b, "daily-drawdown-exit")] {
        trace
            .decision(
                json!({"timestamp_ns":"9","reason":"cancel-pending",
            "management":{"entry_control":{"daily_exit":{"trigger_ns":"9","reason":reason}}}}),
                false,
            )
            .unwrap();
    }
    let d = a.compare(&b).unwrap();
    assert_eq!(d["daily_exit_ns"], "9");
    for key in [
        "partial_exit_ns",
        "entry_control_ns",
        "drawdown_position_ns",
        "signal_ns",
        "order_ns",
    ] {
        assert!(d[key].is_null(), "{key}");
    }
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
