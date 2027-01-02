//! 从已经复核的分钟回调和资金费原件关联成交。成交身份由原订单给出，持仓按账户可见时刻推进。
use super::{
    Error, Member, Result, amount, array, content, decimal, ensure, pages, parse, text, timestamp,
};
use crate::publication::signals;
use bigdecimal::{BigDecimal as Decimal, RoundingMode, Zero};
use onlyalpha_domain::{
    base::OnlyDomainModel, funding::funding_time_ns, market::OnlyFundingRateFact,
};
use onlyalpha_json::{Value, json};
use onlyalpha_strategy::partial::{DrawdownStage, PartialStage};
use std::collections::BTreeMap;

fn source(row: &Value) -> Value {
    json!({"signal_ns":row["timestamp_ns"],"reason":row["reason"],"conditions":row["conditions"]})
}

fn observe(
    members: &[Member],
    stats: &Value,
    visit: impl FnMut(Value) -> Result<()>,
) -> Result<()> {
    let bars = text(&stats["bar_count"])?
        .parse()
        .map_err(|_| Error::Integrity)?;
    signals::visit(members, stats, 0..bars, visit)
}

pub(super) fn positions(
    mut budget: crate::memory::MemoryReservation,
    members: &[Member],
    stats: &Value,
    report: &mut Value,
) -> Result<()> {
    let mut pending = BTreeMap::new();
    for (i, item) in array(&report["items"])?.iter().enumerate() {
        pending.insert(text(&item["trade"]["trade_id"])?.to_owned(), i);
    }
    if pending.is_empty() || stats.get("profile").is_none() {
        return Ok(());
    }
    observe(members, stats, |row| {
        for fill in array(&row["trades"])? {
            if let Some(i) = pending.remove(text(&fill["trade_id"])?) {
                let item = &mut report["items"][i];
                ensure(item["trade"] == *fill && item["cycle"] == row["lifecycle"]["cycle"])?;
                signals::retain_signal(&mut budget, &row)?;
                item["source_signal"] = source(&row);
            }
        }
        Ok(())
    })?;
    ensure(pending.is_empty())
}

#[derive(Default)]
struct Round {
    entry: Value,
    partial_exits: Vec<Value>,
    exit: Value,
    plan: Value,
    initial_stop: Value,
    latest: Value,
    breakeven_ns: Value,
    trailing_ns: Value,
    partial_cancel_ns: Value,
    deferred_stop: Value,
    deferred_time: Option<(String, String)>,
    high: Decimal,
    low: Decimal,
}

fn funding(members: &[Member], stats: &Value) -> Result<Option<Vec<(i128, Decimal)>>> {
    if stats["profile"] != crate::runtime_generation::MINUTE_USDM_PROFILE {
        return Ok(None);
    }
    let flows = parse(pages::field(
        content(members, "execution_facts")?,
        "funding",
    )?)?;
    let mut amounts = Vec::new();
    for (id, flow) in flows.as_object().ok_or(Error::Integrity)? {
        let fact = OnlyFundingRateFact::from_record(&flow["fact"]).map_err(|_| Error::Integrity)?;
        ensure(flow["cashflow"]["source_fact"] == id.as_str())?;
        let cutoff = funding_time_ns(*fact.funding_time()).map_err(|_| Error::Integrity)?;
        amounts.push((i128::from(cutoff), decimal(&flow["cashflow"]["amount"])?));
    }
    // 资金费原件按事实 ID 存储。按结算时刻排序一次，各轮仅累加自己的开区间。
    amounts.sort_unstable_by_key(|(at, _)| *at);
    Ok(Some(amounts))
}

fn net_with_funding(
    net: &Value,
    open: i128,
    close: i128,
    flows: Option<&[(i128, Decimal)]>,
) -> Result<(Decimal, Decimal)> {
    ensure(open <= close)?;
    let flows = flows.unwrap_or_default();
    let begin = flows.partition_point(|(at, _)| *at <= open);
    let cash: Decimal = flows[begin..]
        .iter()
        .take_while(|(at, _)| *at < close)
        .map(|(_, n)| n.clone())
        .sum();
    Ok((decimal(net)? + &cash, cash))
}

fn risk_outcome(plan: &Value, pnl: &Decimal) -> Result<Option<(Decimal, Decimal)>> {
    if plan.is_null() {
        return Ok(None);
    }
    let risk = decimal(plan)?;
    ensure(risk > 0)?;
    let multiple = (pnl / &risk).with_scale_round(12, RoundingMode::HalfEven);
    Ok(Some((multiple, (-pnl - risk).max(Decimal::zero()))))
}

impl Round {
    fn observe(&mut self, row: &Value, quantity: &Decimal) -> Result<()> {
        let state = &row["management"];
        let close = decimal(&state["close"])?;
        let pnl = (&close - decimal(&state["average_cost"])?) * quantity;
        self.high = self.high.clone().max(pnl.clone());
        self.low = self.low.clone().min(pnl);
        if self.latest.is_null() {
            self.initial_stop = state["stop_loss"].clone();
        }
        if self.breakeven_ns.is_null() && !state["breakeven_stop"].is_null() {
            self.breakeven_ns = row["timestamp_ns"].clone();
        }
        if self.trailing_ns.is_null() && !state["trailing_stop"].is_null() {
            self.trailing_ns = row["timestamp_ns"].clone();
        }
        // 按原减仓单的撤单时刻取线。超时和保护可同柱发生，确认时峰值可能已上移。
        if row["reason"]
            .as_str()
            .and_then(DrawdownStage::from_reason)
            .is_some()
            || row["reason"]
                .as_str()
                .and_then(PartialStage::from_reason)
                .is_some()
        {
            self.partial_cancel_ns = row["lifecycle"]["cancel_requested_ns"].clone();
        }
        let cancelling =
            !self.partial_cancel_ns.is_null() && self.partial_cancel_ns == row["timestamp_ns"];
        if cancelling || row["reason"] == "cancel-pending" {
            if let Some(reason) = state["time_exit"]["due_reason"].as_str()
                && self.deferred_time.is_none()
            {
                self.deferred_time =
                    Some((reason.to_owned(), text(&row["timestamp_ns"])?.to_owned()));
            }
        } else if row["order_status"] != "FILLED"
            || !self
                .deferred_time
                .as_ref()
                .is_some_and(|(reason, _)| row["reason"] == reason.as_str())
        {
            self.deferred_time = None;
        }
        if cancelling {
            self.partial_cancel_ns = Value::Null;
            for line in [&state["profit_lock"]["stop"], &state["trailing_stop"]] {
                if !line.is_null() && close <= decimal(line)? {
                    self.deferred_stop = line.clone();
                    break;
                }
            }
        } else if row["reason"] != "cancel-pending"
            && !(matches!(
                row["reason"].as_str(),
                Some("trailing-stop" | "profit-lock" | "profit-giveback")
            ) && row["order_status"] == "FILLED")
        {
            // 延续的全平单若被拒绝或未成交，之后的新单使用自己的触发线。
            self.deferred_stop = Value::Null;
        }
        self.latest = state.clone();
        Ok(())
    }
    fn risk(&self, pnl: Option<&Decimal>) -> Result<Value> {
        let outcome = pnl
            .map(|p| risk_outcome(&self.plan["planned_risk"], p))
            .transpose()?
            .flatten();
        Ok(
            json!({"time_exit":self.latest["time_exit"],"risk_progress":self.latest["risk_progress"],"entry_atr":self.plan["entry_atr"],"risk_budget":self.plan["risk_budget"],
        "planned_stop":self.plan["planned_stop"],"planned_risk":self.plan["planned_risk"],
        "initial_stop":self.initial_stop,"effective_stop":self.latest["effective_stop"],"profit_lock":self.latest["profit_lock"],
        "breakeven_stop":self.latest["breakeven_stop"],"trailing_stop":self.latest["trailing_stop"],
        "breakeven_activated_ns":self.breakeven_ns,"trailing_activated_ns":self.trailing_ns,
        "risk_multiple":outcome.as_ref().map(|v|v.0.to_plain_string()),"excess_loss":outcome.as_ref().map(|v|amount(&v.1))}),
        )
    }
    fn remaining(&self) -> Result<Decimal> {
        let mut held = decimal(&self.entry["trade"]["quantity"])?;
        for leg in &self.partial_exits {
            let sold = decimal(&leg["trade"]["quantity"])?;
            ensure(sold > 0 && held > sold)?;
            held -= sold;
        }
        Ok(held)
    }
    fn open(&self, position: &mut Value) -> Result<()> {
        let buy = &self.entry["trade"];
        ensure(
            buy["applied_ns"] == position["opened_ns"]
                && self.remaining()? == decimal(&position["quantity"])?
                && self.exit.is_null(),
        )?;
        let close = &self.latest["close"];
        let floating = if close.is_null() {
            None
        } else {
            Some(amount(
                &((decimal(close)? - decimal(&buy["price"])?) * decimal(&position["quantity"])?),
            ))
        };
        position["detail"] = json!({"entry":self.entry,"partial_exits":self.partial_exits,"average_cost":buy["price"],"last_close":close,
        "floating_pnl":floating,"held_bars":self.latest["held_bars"],"risk":self.risk(None)?});
        Ok(())
    }

    fn fill(&mut self, row: &Value, fill: &Value) -> Result<()> {
        let value = decimal(&fill["price"])? * decimal(&fill["quantity"])?;
        let stage = row["reason"].as_str().and_then(PartialStage::from_reason);
        let drawdown = row["reason"].as_str().and_then(DrawdownStage::from_reason);
        let state = &row["management"];
        let trigger = match stage {
            Some(PartialStage::First) => &state["partial_exit"]["stages"][0]["trigger_price"],
            Some(PartialStage::Second) => &state["partial_exit"]["stages"][1]["trigger_price"],
            None => match row["reason"].as_str() {
                Some("take-profit") => &state["take_profit"],
                Some("stop-loss") => &state["stop_loss"],
                Some("breakeven-stop") => &state["breakeven_stop"],
                Some("trailing-stop" | "profit-lock" | "profit-giveback")
                    if !self.deferred_stop.is_null() =>
                {
                    &self.deferred_stop
                }
                Some("profit-lock") => &state["profit_lock"]["stop"],
                Some("trailing-stop" | "profit-giveback") => &state["trailing_stop"],
                _ => &Value::Null,
            },
        };
        let distance = &state["risk_progress"]["initial_risk_distance"];
        let multiple = |price: &Value| {
            if distance.is_null() || price.is_null() {
                return Ok(None);
            }
            signals::price_r(
                &decimal(price)?,
                &decimal(&state["average_cost"])?,
                &decimal(distance)?,
            )
            .map(Some)
        };
        // 撤减仓单后延续原时间退出。确认时创新高也不应将触发时刻挪到平仓下单柱。
        let time_trigger_ns = match row["reason"].as_str() {
            Some(reason @ ("progress-timeout" | "profit-stagnation" | "partial-timeout")) => Some(
                match self.deferred_time.as_ref().filter(|(why, _)| why == reason) {
                    Some((_, at)) => at.as_str(),
                    None => text(&row["timestamp_ns"])?,
                },
            ),
            _ => None,
        };
        let leg = json!({"signal":source(row),"trade":fill,"amount":amount(&value),"time_trigger_ns":time_trigger_ns,
            "trigger_price":trigger,"trigger_r":multiple(trigger)?,"fill_r":multiple(&fill["price"])?});
        match text(&fill["side"])? {
            "BUY" => {
                ensure(
                    self.entry.is_null()
                        && self.exit.is_null()
                        && stage.is_none()
                        && drawdown.is_none(),
                )?;
                self.plan = row["management"].clone();
                self.entry = leg;
            }
            "SELL" => {
                ensure(!self.entry.is_null() && self.exit.is_null())?;
                if stage.is_some() || drawdown.is_some() {
                    // 止盈与各风险来源按原受理单独立递增，成交可以交错出现。
                    for prior in &self.partial_exits {
                        let reason = text(&prior["signal"]["reason"])?;
                        if stage.is_some() {
                            ensure(stage > PartialStage::from_reason(reason))?;
                        } else if let (Some(current), Some(previous)) =
                            (drawdown, DrawdownStage::from_reason(reason))
                            && current.source() == previous.source()
                        {
                            ensure(current.number() > previous.number())?;
                        }
                    }
                    let sold = decimal(&fill["quantity"])?;
                    ensure(sold > 0 && sold < self.remaining()?)?;
                    self.partial_exits.push(leg);
                } else {
                    self.exit = leg;
                }
            }
            _ => return Err(Error::Integrity),
        }
        Ok(())
    }

    fn finish(self, item: &Value, flows: Option<&[(i128, Decimal)]>) -> Result<Value> {
        let buy = &self.entry["trade"];
        let sell = &self.exit["trade"];
        ensure(
            buy["applied_ns"] == item["opened_ns"]
                && sell["applied_ns"] == item["closed_ns"]
                && decimal(&buy["quantity"])? == decimal(&item["quantity"])?
                && decimal(&sell["quantity"])? == self.remaining()?,
        )?;
        let open = timestamp(&buy["event_ns"])?;
        let close = timestamp(&sell["event_ns"])?;
        let (pnl, cash) = net_with_funding(&item["net_pnl"], open, close, flows)?;
        let risk = self.risk(Some(&pnl))?;
        let rate =
            (&pnl / decimal(&self.entry["amount"])?).with_scale_round(12, RoundingMode::HalfEven);
        Ok(
            json!({"risk":risk,"entry":self.entry,"partial_exits":self.partial_exits,"exit":self.exit,"max_float_pnl":amount(&self.high),
            "min_float_pnl":amount(&self.low),"funding":flows.map(|_|amount(&cash)),
            "pnl_after_funding":amount(&pnl),"return_rate":rate.to_plain_string()}),
        )
    }
}

// 对比只读同一份按订单关联的信号和持仓流水，按成交时序累计，未平仓轮次不进入分母。
#[derive(Default)]
struct Outcomes {
    count: usize,
    losses: usize,
    measured: usize,
    net: Decimal,
    total_r: Decimal,
    excess: Decimal,
    worst: Decimal,
}
impl Outcomes {
    fn add(&mut self, pnl: &Decimal, outcome: Option<&(Decimal, Decimal)>) {
        self.count += 1;
        self.net += pnl;
        if pnl < &Decimal::zero() {
            self.losses += 1;
            self.worst = self.worst.clone().max(-pnl);
        }
        if let Some((multiple, excess)) = outcome {
            self.measured += 1;
            self.total_r += multiple;
            self.excess += excess;
        }
    }
    fn record(&self) -> Value {
        let average = (self.measured > 0).then(|| {
            (&self.total_r / Decimal::from(self.measured as u64))
                .with_scale_round(12, RoundingMode::HalfEven)
                .to_plain_string()
        });
        json!({"closed_count":self.count.to_string(),"loss_count":self.losses.to_string(),"risk_count":self.measured.to_string(),
        "pnl_after_funding":amount(&self.net),"average_r":average,"worst_loss":amount(&self.worst),
        "excess_loss":(self.measured>0).then(||amount(&self.excess))})
    }
}

#[derive(Default)]
pub(in crate::publication) struct RiskSummary {
    partial_exits: usize,
    pauses: usize,
    paused_bars: usize,
    resumptions: usize,
    blocked_entries: usize,
    cancel_requests: usize,
    flows: Option<Vec<(i128, Decimal)>>,
    entry: Option<(i128, Value)>,
    next: usize,
    streak: usize,
    longest: usize,
    all: Outcomes,
    exits: BTreeMap<String, Outcomes>,
}
impl RiskSummary {
    pub(in crate::publication) fn new(members: &[Member], stats: &Value) -> Result<Self> {
        Ok(Self {
            flows: funding(members, stats)?,
            ..Self::default()
        })
    }
    pub(in crate::publication) fn observe(
        &mut self,
        row: &Value,
        positions: &[Value],
    ) -> Result<()> {
        let control = &row["management"]["entry_control"];
        if !control.is_null() {
            if !control["paused_since_ns"].is_null() {
                self.paused_bars += 1;
                self.pauses += usize::from(control["paused_since_ns"] == row["timestamp_ns"]);
            }
            self.resumptions += usize::from(control["resumed"] == true);
            self.blocked_entries += usize::from(control["blocked"] == true);
            self.cancel_requests += usize::from(control["cancel_requested"] == true);
        }
        for trade in array(&row["trades"])? {
            let position = positions.get(self.next).ok_or(Error::Integrity)?;
            ensure(position["trade"] == *trade)?;
            self.next += 1;
            let at = timestamp(&trade["event_ns"])?;
            match text(&trade["side"])? {
                "BUY" => {
                    ensure(self.entry.is_none())?;
                    self.entry = Some((at, row["management"]["planned_risk"].clone()));
                }
                "SELL" => {
                    if DrawdownStage::from_reason(text(&row["reason"])?).is_some()
                        || PartialStage::from_reason(text(&row["reason"])?).is_some()
                    {
                        ensure(
                            self.entry.is_some()
                                && position.get("closed").is_none()
                                && decimal(&position["after_quantity"])? > 0,
                        )?;
                        self.partial_exits += 1;
                        continue;
                    }
                    let (open, risk) = self.entry.take().ok_or(Error::Integrity)?;
                    let (pnl, _) = net_with_funding(
                        &position["closed"]["net_pnl"],
                        open,
                        at,
                        self.flows.as_deref(),
                    )?;
                    let outcome = risk_outcome(&risk, &pnl)?;
                    self.streak = if pnl < 0 { self.streak + 1 } else { 0 };
                    self.longest = self.longest.max(self.streak);
                    self.all.add(&pnl, outcome.as_ref());
                    self.exits
                        .entry(text(&row["reason"])?.to_owned())
                        .or_default()
                        .add(&pnl, outcome.as_ref());
                }
                _ => return Err(Error::Integrity),
            }
        }
        Ok(())
    }
    pub(in crate::publication) fn finish(self, fills: usize) -> Result<Value> {
        ensure(self.next == fills)?;
        let groups = self
            .exits
            .into_iter()
            .map(|(reason, data)| json!({"reason":reason,"outcomes":data.record()}))
            .collect::<Vec<_>>();
        Ok(
            json!({"overall":self.all.record(),"max_consecutive_losses":self.longest.to_string(),"by_exit":groups,
                "partial_exit_count":self.partial_exits.to_string(),
                "entry_control":{"pauses":self.pauses.to_string(),"paused_bars":self.paused_bars.to_string(),
                    "resumptions":self.resumptions.to_string(),"blocked_entries":self.blocked_entries.to_string(),
                    "cancel_requests":self.cancel_requests.to_string()}}),
        )
    }
}

#[cfg(test)]
#[test]
fn funding_risk_groups_and_open_tail_use_different_denominators() {
    let mut summary = RiskSummary {
        flows: Some(vec![(11, Decimal::from(-1))]),
        ..Default::default()
    };
    let mut positions = Vec::new();
    for (i, (sell, reason, net, risk)) in [
        (false, "entry", 0, Some("2")),
        (true, "stop-loss", -2, None),
        (false, "entry", 0, Some("2")),
        (true, "breakeven-stop", -1, None),
        (false, "entry", 0, None),
        (true, "signal", 0, None),
        (false, "entry", 0, Some("5")),
    ]
    .into_iter()
    .enumerate()
    {
        let trade = json!({"side":if sell{"SELL"}else{"BUY"},"event_ns":((i+1)*10).to_string()});
        positions.push(json!({"trade":trade,"closed":{"net_pnl":net.to_string()}}));
        summary
            .observe(
                &json!({"reason":reason,"management":{"planned_risk":risk},"trades":[trade]}),
                &positions,
            )
            .unwrap();
    }
    let result = summary.finish(7).unwrap();
    assert_eq!(
        result["overall"],
        json!({"closed_count":"3","loss_count":"2","risk_count":"2","pnl_after_funding":"-4.00000000",
        "average_r":"-1.000000000000","worst_loss":"3.00000000","excess_loss":"1.00000000"})
    );
    assert_eq!(result["max_consecutive_losses"], "2");
    assert_eq!(result["by_exit"][0]["reason"], "breakeven-stop");
    assert!(result["by_exit"][1]["outcomes"]["average_r"].is_null());
    let mut round = Round::default();
    let mut position = json!({"quantity":"2","opened_ns":"15"});
    round
        .fill(
            &json!({"management":{"planned_risk":"2"}}),
            &json!({"side":"BUY","quantity":"2","price":"50","applied_ns":"15"}),
        )
        .unwrap();
    round.open(&mut position).unwrap();
    assert!(position["detail"]["floating_pnl"].is_null());
    round.observe(&json!({"timestamp_ns":"20","management":{"average_cost":"50","close":"53","held_bars":0,"stop_loss":"49","breakeven_stop":"50","effective_stop":"50"}}),&Decimal::from(2)).unwrap();
    round.open(&mut position).unwrap();
    assert_eq!(position["detail"]["floating_pnl"], "6.00000000");
    assert_eq!(position["detail"]["risk"]["breakeven_activated_ns"], "20");
    assert!(position["detail"]["risk"]["risk_multiple"].is_null());
}
#[cfg(test)]
#[test]
fn partial_exit_preserves_open_tail_and_accounts_for_both_funding_periods() {
    // 受控时钟，减仓前后分别支付 1 和 2，最终清仓同刻的资金费不归本轮。
    let mut round = Round::default();
    let buy = json!({"side":"BUY","price":"50","quantity":"3","event_ns":"10","applied_ns":"11"});
    let sell = json!({"side":"SELL","price":"55","quantity":"1","event_ns":"20","applied_ns":"21"});
    let first = json!({"reason":"partial-take-profit"});
    round
        .fill(&json!({"reason":"condition-open"}), &buy)
        .unwrap();
    round.fill(&first, &sell).unwrap();
    assert!(round.fill(&first, &sell).is_err());
    round
        .observe(
            &json!({"management":{"average_cost":"50","close":"53","held_bars":4}}),
            &Decimal::from(2),
        )
        .unwrap();
    let mut tail = json!({"opened_ns":"11","quantity":"3"});
    assert!(round.open(&mut tail).is_err());
    tail["quantity"] = json!("2");
    round.open(&mut tail).unwrap();
    assert_eq!(tail["detail"]["partial_exits"][0]["trade"], sell);
    assert_eq!(tail["detail"]["floating_pnl"], "6.00000000");
    let second =
        json!({"side":"SELL","price":"52","quantity":"1","event_ns":"24","applied_ns":"25"});
    let step = json!({"reason":"partial-take-profit-2"});
    round.fill(&step, &second).unwrap();
    assert!(round.fill(&first, &sell).is_err());
    assert!(round.fill(&step, &second).is_err());
    assert!(round.open(&mut tail).is_err());
    tail["quantity"] = json!("1");
    round.open(&mut tail).unwrap();
    assert_eq!(tail["detail"]["partial_exits"][1]["trade"], second);
    assert_eq!(tail["detail"]["floating_pnl"], "3.00000000");
    let exit = json!({"side":"SELL","price":"52","quantity":"1","event_ns":"30","applied_ns":"31"});
    round.fill(&json!({"reason":"take-profit"}), &exit).unwrap();
    let detail = round
        .finish(
            &json!({"opened_ns":"11","closed_ns":"31","quantity":"3","net_pnl":"8"}),
            Some(&[
                (15, Decimal::from(-1)),
                (25, Decimal::from(-2)),
                (30, Decimal::from(-5)),
            ]),
        )
        .unwrap();
    assert_eq!(detail["funding"], "-3.00000000");
    assert_eq!(detail["pnl_after_funding"], "5.00000000");
    assert_eq!(detail["partial_exits"], tail["detail"]["partial_exits"]);
    assert_eq!(detail["exit"]["trade"], exit);
}

#[cfg(test)]
#[test]
fn time_trigger_survives_partial_cancel_but_not_a_rejected_close() {
    for retry in [false, true] {
        let mut round = Round::default();
        round
            .fill(
                &json!({"reason":"open"}),
                &json!({"side":"BUY","quantity":"2","price":"100"}),
            )
            .unwrap();
        let held = Decimal::from(2);
        let row = |at: &str, why: &str, close: &str| {
            json!({"timestamp_ns":at,"reason":why,
            "management":{"average_cost":"100","close":close}})
        };
        let mut partial = row("1", "partial-take-profit", "102");
        partial["lifecycle"] = json!({"cancel_requested_ns":"2"});
        round.observe(&partial, &held).unwrap();
        let mut cancel = row("2", "partial-exit-cancel", "102");
        cancel["management"]["time_exit"] = json!({"due_reason":"profit-stagnation"});
        round.observe(&cancel, &held).unwrap();
        round
            .observe(&row("3", "cancel-pending", "103"), &held)
            .unwrap();
        let mut exit = row("4", "profit-stagnation", "104");
        if retry {
            exit["order_status"] = json!("REJECTED");
            round.observe(&exit, &held).unwrap();
            exit = row("5", "profit-stagnation", "104");
        }
        exit["order_status"] = json!("FILLED");
        round.observe(&exit, &held).unwrap();
        round
            .fill(&exit, &json!({"side":"SELL","price":"103","quantity":"2"}))
            .unwrap();
        assert_eq!(round.exit["time_trigger_ns"], if retry { "5" } else { "2" });
        assert!(round.exit["trigger_price"].is_null());
    }
}

#[cfg(test)]
#[test]
fn trailing_exit_uses_the_first_breached_line_only_for_the_deferred_order() {
    // 受控分钟回调，初仓成本 100、1R 为 2，挂出部分卖单后触发保护，确认时反弹。
    for (reason, retry, cause) in [
        ("partial-exit-cancel", false, "trailing-stop"),
        ("pending-timeout", false, "trailing-stop"),
        ("partial-exit-cancel", true, "trailing-stop"),
        ("partial-exit-cancel", false, "profit-lock"),
        ("pending-timeout", true, "profit-lock"),
        ("pending-timeout", false, "profit-giveback"),
        ("partial-exit-cancel", true, "profit-giveback"),
    ] {
        let mut round = Round::default();
        round
            .fill(
                &json!({"reason":"open"}),
                &json!({"side":"BUY","price":"100","quantity":"2"}),
            )
            .unwrap();
        let held = Decimal::from(2);
        let row = |at: &str, why: &str, close: &str, line: &str| {
            let mut value = json!({
                "timestamp_ns":at,"reason":why,
                "management":{"average_cost":"100","close":close,"trailing_stop":line,
                    "risk_progress":{"initial_risk_distance":"2"}}
            });
            if cause == "profit-lock" {
                value["management"]["profit_lock"] = json!({"stop":line});
                value["management"]["trailing_stop"] = Value::Null;
            }
            value
        };
        // 峰值从 102 抬升到 104。分别按浮盈回吐 40%、锁住 0.5R/1.5R 或距峰值 1% 取线。
        let (first, first_r, raised, raised_r) = match cause {
            "profit-giveback" => ("101.2", "0.6", "102.4", "1.2"),
            "profit-lock" => ("101", "0.5", "103", "1.5"),
            _ => ("100.98", "0.49", "102.96", "1.48"),
        };
        let mut partial = row("1", "partial-take-profit", "102", first);
        partial["lifecycle"] = json!({"cancel_requested_ns":"2"});
        round.observe(&partial, &held).unwrap();
        round
            .observe(&row("2", reason, "100.5", first), &held)
            .unwrap();
        let mut exit = row("3", cause, "104", raised);
        if retry {
            exit["order_status"] = json!("REJECTED");
            round.observe(&exit, &held).unwrap();
            exit = row("4", cause, "102", raised);
        }
        exit["order_status"] = json!("FILLED");
        round.observe(&exit, &held).unwrap();
        round
            .fill(
                &exit,
                &json!({"side":"SELL","price":"109.2","quantity":"2"}),
            )
            .unwrap();
        assert_eq!(
            round.exit["trigger_price"],
            if retry { raised } else { first }
        );
        assert_eq!(
            round.exit["trigger_r"],
            if retry { raised_r } else { first_r }
        );
        assert_eq!(round.exit["fill_r"], "4.6");
        if cause == "profit-lock" {
            assert_eq!(round.latest["profit_lock"]["stop"], raised);
        } else {
            assert_eq!(round.latest["trailing_stop"], raised);
        }
    }
}

#[cfg(test)]
#[test]
fn attribution_uses_the_event_cutoff_before_account_posting() {
    let flows = [
        (1, Decimal::from(10)),
        (10, Decimal::from(20)),
        (11, Decimal::from(-1)),
        (30, Decimal::from(30)),
        (31, Decimal::from(40)),
    ];
    assert_eq!(
        net_with_funding(&json!("0"), 10, 30, Some(&flows))
            .unwrap()
            .1,
        Decimal::from(-1)
    );
    assert_eq!(
        net_with_funding(&json!("0"), 30, 30, Some(&flows))
            .unwrap()
            .1,
        Decimal::from(0)
    );
    // 受控时钟，买卖事件和入账各相隔十纳秒。11 的资金费属于本轮，31 的属于下一轮。
    let mut round = Round::default();
    for (side, event, applied) in [("BUY", "10", "20"), ("SELL", "30", "40")] {
        round.fill(&json!({"reason":"test"}),&json!({"side":side,"event_ns":event,"applied_ns":applied,"quantity":"2","price":"50"})).unwrap();
    }
    let item = json!({"opened_ns":"20","closed_ns":"40","quantity":"2","net_pnl":"-2"});
    let detail = round
        .finish(
            &item,
            Some(&[(11, Decimal::from(-1)), (31, Decimal::from(3))]),
        )
        .unwrap();
    assert_eq!(detail["funding"], "-1.00000000");
    assert_eq!(detail["return_rate"], "-0.030000000000");
}

pub(super) fn cycles(
    mut budget: crate::memory::MemoryReservation,
    members: &[Member],
    stats: &Value,
    report: &mut Value,
) -> Result<()> {
    let n = array(&report["items"])?.len();
    let active = !report["open_position"].is_null();
    if (n == 0 && !active) || stats.get("profile").is_none() {
        return Ok(());
    }
    let mut rounds = BTreeMap::new();
    for item in array(&report["items"])? {
        rounds.insert(text(&item["cycle"])?.to_owned(), Round::default());
    }
    let open_id = if active {
        let count = text(&report["closed_count"])?
            .parse::<usize>()
            .map_err(|_| Error::Integrity)?;
        let id = count.checked_add(1).ok_or(Error::Integrity)?.to_string();
        rounds.insert(id.clone(), Round::default());
        Some(id)
    } else {
        None
    };
    let mut held = false;
    let mut cycle = 0usize;
    observe(members, stats, |row| {
        let state = &row["management"];
        let quantity = decimal(&state["position_quantity"])?;
        if !quantity.is_zero() {
            if !held {
                cycle += 1;
            }
            if let Some(round) = rounds.get_mut(&cycle.to_string()) {
                round.observe(&row, &quantity)?;
            }
        }
        held = !quantity.is_zero();
        for fill in array(&row["trades"])? {
            if let Some(round) = rounds.get_mut(text(&row["lifecycle"]["cycle"])?) {
                signals::retain_signal(&mut budget, &row)?;
                round.fill(&row, fill)?;
            }
        }
        Ok(())
    })?;
    if let Some(id) = open_id {
        rounds
            .remove(&id)
            .ok_or(Error::Integrity)?
            .open(&mut report["open_position"])?;
    }
    let flows = funding(members, stats)?;
    for i in 0..n {
        let item = &mut report["items"][i];
        let round = rounds
            .remove(text(&item["cycle"])?)
            .ok_or(Error::Integrity)?;
        item["attribution"] = round.finish(item, flows.as_deref())?;
    }
    Ok(())
}
