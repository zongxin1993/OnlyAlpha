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
    exit: Value,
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
    Ok(Some(amounts))
}

impl Round {
    fn fill(&mut self, row: &Value, fill: &Value) -> Result<()> {
        let leg = match text(&fill["side"])? {
            "BUY" => &mut self.entry,
            "SELL" => &mut self.exit,
            _ => return Err(Error::Integrity),
        };
        ensure(leg.is_null())?;
        let value = decimal(&fill["price"])? * decimal(&fill["quantity"])?;
        *leg = json!({"signal":source(row),"trade":fill,"amount":amount(&value)});
        Ok(())
    }

    fn finish(self, item: &Value, flows: Option<&[(i128, Decimal)]>) -> Result<Value> {
        let buy = &self.entry["trade"];
        let sell = &self.exit["trade"];
        ensure(
            buy["applied_ns"] == item["opened_ns"]
                && sell["applied_ns"] == item["closed_ns"]
                && decimal(&buy["quantity"])? == decimal(&item["quantity"])?
                && decimal(&sell["quantity"])? == decimal(&item["quantity"])?,
        )?;
        let open = timestamp(&buy["event_ns"])?;
        let close = timestamp(&sell["event_ns"])?;
        let cash: Decimal = flows
            .unwrap_or_default()
            .iter()
            .filter(|(at, _)| open < *at && *at < close)
            .map(|(_, n)| n.clone())
            .sum();
        let pnl = decimal(&item["net_pnl"])? + &cash;
        let rate =
            (&pnl / decimal(&self.entry["amount"])?).with_scale_round(12, RoundingMode::HalfEven);
        Ok(
            json!({"entry":self.entry,"exit":self.exit,"max_float_pnl":amount(&self.high),
            "min_float_pnl":amount(&self.low),"funding":flows.map(|_|amount(&cash)),
            "pnl_after_funding":amount(&pnl),"return_rate":rate.to_plain_string()}),
        )
    }
}

#[cfg(test)]
#[test]
fn attribution_uses_the_event_cutoff_before_account_posting() {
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
    if n == 0 || stats.get("profile").is_none() {
        return Ok(());
    }
    let mut rounds = BTreeMap::new();
    for item in array(&report["items"])? {
        rounds.insert(text(&item["cycle"])?.to_owned(), Round::default());
    }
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
                let pnl = (decimal(&state["close"])? - decimal(&state["average_cost"])?)
                    * quantity.clone();
                round.high = round.high.clone().max(pnl.clone());
                round.low = round.low.clone().min(pnl);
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
