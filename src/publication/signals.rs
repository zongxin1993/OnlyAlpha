//! 从已完成冷读的固定发布提取回调原值。收盘序号只用于分页，成交只沿原订单身份归属。
use super::{
    Error, Member, Result, array, content, ensure, fields, pages, parse, required, spot::decimal,
    text,
};
use crate::runtime_generation::{MINUTE_SPOT_PROFILE, MINUTE_USDM_PROFILE};
use onlyalpha_domain::numeric::OnlyDecimal;
use onlyalpha_json::{Value, json, record_fields};
use std::{collections::BTreeMap, ops::Range};

pub(super) fn rows(members: &[Member], stats: &Value, range: Range<usize>) -> Result<Vec<Value>> {
    let count = |key: &str| {
        text(&stats[key])?
            .parse::<usize>()
            .map_err(|_| Error::Integrity)
    };
    let bars = count("bar_count")?;
    ensure(range.start <= range.end && range.end <= bars)?;
    if range.is_empty() {
        return Ok(Vec::new());
    }
    let mut signals = match stats.get("profile").map(text).transpose()? {
        Some(profile @ (MINUTE_SPOT_PROFILE | MINUTE_USDM_PROFILE)) => {
            minute(members, bars, range.clone(), profile == MINUTE_SPOT_PROFILE)?
        }
        None => next_open(content(members, "execution_facts")?, bars, range.clone())?,
        _ => return Err(Error::Integrity),
    };
    ensure(signals.len() == range.len())?;
    let mut orders = BTreeMap::new();
    for (index, (signal, close)) in signals
        .iter()
        .zip(pages::rows(members, stats, false, range)?)
        .enumerate()
    {
        ensure(signal.row["timestamp_ns"] == close["timestamp_ns"])?;
        if !signal.row["order_id"].is_null() {
            let order = text(&signal.row["order_id"])?;
            ensure(orders.insert(order.to_owned(), index).is_none())?;
        }
    }
    // 现有三种执行模型均为整单，成交可能跨越页尾甚至日界。一次批量打开原件，
    // 逐项核对订单、成交身份、方向和数量，绝不用相邻的回报时间推断关联。
    if !orders.is_empty() {
        for trade in pages::rows(members, stats, true, 0..count("trade_count")?)? {
            if let Some(&index) = orders.get(text(&trade["order_id"])?) {
                signals[index].attach(trade)?;
            }
        }
    }
    signals.into_iter().map(Signal::finish).collect()
}

struct Signal {
    row: Value,
    expected_fill: Option<(String, OnlyDecimal)>,
}

impl Signal {
    fn new(at: i64, factors: Value, decision: &Value) -> Result<Self> {
        let target = decision
            .get("target_quantity")
            .ok_or(Error::MissingEvidence)?;
        if !target.is_null() {
            decimal(target)?;
        }
        let row = json!({
            "timestamp_ns": at.to_string(), "factors": factors,
            "reason": text(&decision["reason"])?, "target_quantity": target,
            "action": null, "order_id": null, "order_status": null, "trades": [],
        });
        Ok(Self {
            row,
            expected_fill: None,
        })
    }

    fn action(&mut self, side: &Value, status: &Value) -> Result<()> {
        ensure(
            matches!(text(side)?, "BUY" | "SELL")
                && matches!(
                    text(status)?,
                    "FILLED" | "REJECTED" | "CANCELLED" | "EXPIRED" | "FAILED"
                ),
        )?;
        self.row["action"] = side.clone();
        self.row["order_status"] = status.clone();
        Ok(())
    }

    fn fill(&mut self, order: &Value, trade: &Value, quantity: &Value) -> Result<()> {
        self.row["order_id"] = json!(text(order)?);
        self.expected_fill = Some((text(trade)?.to_owned(), decimal(quantity)?));
        Ok(())
    }

    fn attach(&mut self, trade: Value) -> Result<()> {
        let (expected, quantity) = self.expected_fill.take().ok_or(Error::Mismatch)?;
        ensure(
            trade["trade_id"] == expected
                && trade["side"] == self.row["action"]
                && decimal(&trade["quantity"])? == quantity,
        )?;
        self.row["trades"] = Value::Array(vec![trade]);
        Ok(())
    }

    fn finish(self) -> Result<Value> {
        ensure(self.expected_fill.is_none())?;
        Ok(self.row)
    }
}

fn minute(members: &[Member], bars: usize, range: Range<usize>, spot: bool) -> Result<Vec<Signal>> {
    let envelope = fields(content(members, "causal_evidence")?, 5)?;
    let cause = fields(required(&envelope, "body")?, 3)?;
    // 原件已经独立复演。这里仅读取原冻结绑定，不能从待投影行反推别名。
    let original = record_fields(required(&cause, "input")?, 13).map_err(|_| Error::Integrity)?;
    let frozen = parse(required(&original, "factors")?)?;
    let aliases = frozen.as_object().ok_or(Error::Integrity)?;
    ensure((1..=8).contains(&aliases.len()))?;
    let proof = record_fields(required(&cause, "evidence")?, 32).map_err(|_| Error::Integrity)?;
    let observations = parse(required(&proof, "observations")?)?;
    let result =
        record_fields(content(members, "economic_result")?, 64).map_err(|_| Error::Integrity)?;
    let orders = parse(required(&result, "orders")?)?;
    // 同一收盘最多一个意图，ADMIT 必须同刻。下方还要核对本次意图的身份及委托内容。
    let mut by_time = BTreeMap::new();
    for order in array(&orders)? {
        let snapshot = &order["snapshot"];
        let time = snapshot["created_at"]["unix_nanos"]
            .as_i64()
            .ok_or(Error::Integrity)?;
        ensure(by_time.insert(time, snapshot).is_none())?;
    }
    crate::worker::minute::pages::range(array(&observations)?, bars, range)
        .map_err(|_| Error::Integrity)?
        .map(|item| {
            let row = item.map_err(|_| Error::Integrity)?;
            let at = row["timestamp_ns"].as_i64().ok_or(Error::Integrity)?;
            let factors = if let Some(values) = row.get("factors") {
                ensure(
                    (aliases.len() >= 2 || aliases.contains_key("signal"))
                        && values.as_object().is_some_and(|v| v.len() == aliases.len()),
                )?;
                for alias in aliases.keys() {
                    let value = values.get(alias).ok_or(Error::MissingEvidence)?;
                    if !value.is_null() {
                        decimal(value)?;
                    }
                }
                values.clone()
            } else {
                // 只有定时策略直接记录单一收盘价。
                ensure(aliases.len() == 1 && aliases.contains_key("close"))?;
                json!({"close":text(&row["close"])?})
            };
            let mut signal = Signal::new(at, factors, &row["decision"])?;
            let intent = row.get("intent").ok_or(Error::MissingEvidence)?;
            let order = by_time.remove(&at);
            if intent.is_null() {
                ensure(order.is_none())?;
                if !row["decision"]["blocked"].is_null() {
                    ensure(spot && row["decision"]["blocked"] == "CALLBACK_OPEN_ORDER_CONFLICT")?;
                    signal.row["unfilled_reason"] = row["decision"]["blocked"].clone();
                }
                return Ok(signal);
            }
            let order = order.ok_or(Error::MissingEvidence)?;
            let (reason, recorded) = if spot {
                (&row["decision"]["identity"], &order["request_id"]["value"])
            } else {
                (
                    &row["decision"]["reason"],
                    &order["metadata"]["reason_code"],
                )
            };
            ensure(
                text(reason)? == text(recorded)?
                    && intent["reason"] == *reason
                    && intent["side"] == order["side"]
                    && decimal(&intent["quantity"])? == decimal(&order["quantity"]["value"])?
                    && decimal(&intent["price"])? == decimal(&order["price"]["value"])?,
            )?;
            signal.action(&intent["side"], &order["status"])?;
            let id = &order["order_id"]["value"];
            if order["status"] == "FILLED" {
                signal.fill(id, &order["last_trade_id"]["value"], &intent["quantity"])?;
            } else {
                ensure(order.get("last_trade_id") == Some(&Value::Null))?;
                signal.row["order_id"] = json!(text(id)?);
            }
            Ok(signal)
        })
        .collect()
}

fn next_open(raw: &str, bars: usize, range: Range<usize>) -> Result<Vec<Signal>> {
    let facts = parse(raw)?;
    let mut axis = array(&facts)?
        .iter()
        .filter(|event| event["family"] != "EXECUTION");
    ensure(axis.next().is_some_and(|event| {
        event["family"] == "OPEN" && event["body"]["status"] == "NO_PENDING"
    }))?;
    let mut rows = Vec::with_capacity(range.len());
    for index in 0..range.end {
        let event = axis.next().ok_or(Error::MissingEvidence)?;
        let next = axis.next().ok_or(Error::MissingEvidence)?;
        let bar = &event["body"];
        let last = index + 1 == bars;
        ensure(
            event["family"] == "BAR"
                && bar["source_sequence"] == index + 1
                && next["family"] == if last { "END" } else { "OPEN" },
        )?;
        if index >= range.start {
            rows.push(next_open_signal(bar, &next["body"], last)?);
        }
    }
    Ok(rows)
}

fn next_open_signal(bar: &Value, outcome: &Value, last: bool) -> Result<Signal> {
    let raw = &bar["raw_signal"];
    let input = &raw["input"];
    let at = input["as_of"]["unix_nanos"]
        .as_i64()
        .ok_or(Error::Integrity)?;
    ensure(text(&bar["input_identity"])? == text(&input["identity"])?)?;
    let mut factors = json!({});
    for alias in ["fast", "slow"] {
        let factor = &raw["factors"][alias];
        factors[alias] = if factor["missing"] == "warmup" && factor.get("value").is_none() {
            Value::Null
        } else {
            ensure(factor.get("missing").is_none())?;
            json!(text(&factor["value"])?)
        };
    }
    let mut row = Signal::new(at, factors, &raw["decision"])?;
    let policy = &bar["policy"];
    match text(&policy["status"])? {
        "HOLD" | "AT_TARGET" => {
            ensure(if last {
                outcome.get("signal") == Some(&Value::Null)
            } else {
                outcome["status"] == "NO_PENDING"
            })?;
        }
        "PENDING" => {
            let pending = &policy["signal"];
            let signal_time = at.to_string();
            ensure(
                pending["signal_input"] == input["identity"]
                    && pending["source_sequence"] == bar["source_sequence"]
                    && text(&pending["signal_time"])? == signal_time
                    && text(&pending["decision_identity"])? == text(&input["decision_identity"])?,
            )?;
            // 最后一根没有下一开盘，END 留存的是取消的信号，不生成虚拟订单。
            let result = if last { &outcome["signal"] } else { outcome };
            ensure(result["signal"] == *pending)?;
            row.action(&pending["side"], &result["status"])?;
            match (last, text(&result["status"])?) {
                (false, "FILLED") => row.fill(
                    &result["order"],
                    &result["trade"],
                    &pending["quantity"]["value"],
                )?,
                (false, "REJECTED") => {
                    row.row["unfilled_reason"] = json!(text(&result["reason"])?);
                }
                (true, "CANCELLED") if result["reason"] == "INPUT_EXHAUSTED" => {}
                _ => return Err(Error::Mismatch),
            }
        }
        _ => return Err(Error::Integrity),
    }
    Ok(row)
}

#[cfg(test)]
mod tests {
    use super::*;
    use onlyalpha_domain::execution_history::EconomicPages;
    use onlyalpha_json::compact_text;

    fn member(key: &str, value: &Value) -> Member {
        Member {
            key: key.into(),
            descriptor: String::new(),
            content: compact_text(value),
        }
    }

    // 受控分钟原件，模拟时钟每纳秒一个收盘。仅核对冷读投影，不模拟交易撮合。
    #[test]
    fn minute_reads_original_aliases_across_pages_and_preserves_expiry() {
        let observations = EconomicPages::encode((1..=129).map(|i| {
            let mut row = json!({"timestamp_ns":i,"close":"20","factors":{"fast":"19","slow":null},
                "decision":{"reason":"均线缺值","target_quantity":null,"identity":"hold"},"intent":null});
            if i == 127 {
                row["factors"]["slow"]=json!("20");
                row["decision"]=json!({"reason":"快线低于慢线","target_quantity":"0","identity":"wait","blocked":"CALLBACK_OPEN_ORDER_CONFLICT"});
            }
            if i == 129 {
                row["factors"]["slow"] = json!("18");
                row["decision"] = json!({"reason":"快线高于慢线","target_quantity":"1","identity":"a"});
                row["intent"] = json!({"side":"BUY","reason":"a","quantity":"1","price":"18"});
            }
            row
        }));
        let cause = json!({"contract":"ONLYALPHA_MINUTE_CAUSAL_V2","input":{"factors":{"fast":{},"slow":{}}},"evidence":{"observations":observations["pages"]}});
        let envelope = json!({"body":cause,"v":1,"a":2,"b":3,"c":4});
        let mut order = json!({"created_at":{"unix_nanos":129},"request_id":{"value":"a"},"order_id":{"value":"o"},
            "status":"EXPIRED","last_trade_id":null,"side":"BUY","quantity":{"value":"1.000"},"price":{"value":"18.00"}});
        let curve = json!({"rows":EconomicPages::encode((1..=129).map(|i| json!({
            "timestamp_ns":i,"nav":"10","high_water_mark":"10","drawdown":"0","account_sequence":i,"execution_prefix":i
        })))});
        let stats = json!({"profile":MINUTE_SPOT_PROFILE,"bar_count":"129","trade_count":"0"});
        let read = |order: &Value| {
            rows(
                &[
                    member("causal_evidence", &envelope),
                    member(
                        "economic_result",
                        &json!({"orders":[{"snapshot":order}],"trades":[]}),
                    ),
                    member("close_curve", &curve),
                ],
                &stats,
                126..129,
            )
        };
        let page = read(&order).unwrap();
        assert_eq!(page[0]["factors"], json!({"fast":"19","slow":"20"}));
        assert_eq!(page[1]["factors"], json!({"fast":"19","slow":null}));
        assert_eq!(page[0]["unfilled_reason"], "CALLBACK_OPEN_ORDER_CONFLICT");
        assert_eq!(
            page[2],
            json!({"timestamp_ns":"129","factors":{"fast":"19","slow":"18"},
            "reason":"快线高于慢线","target_quantity":"1","action":"BUY","order_status":"EXPIRED","order_id":"o","trades":[]})
        );
        order["request_id"]["value"] = json!("other");
        assert!(read(&order).is_err());
        order["request_id"]["value"] = json!("a");
        order["created_at"]["unix_nanos"] = json!(128);
        assert!(read(&order).is_err());
    }

    #[test]
    fn perpetual_intent_with_no_target_still_requires_its_own_fill() {
        let observations = EconomicPages::encode([json!({"timestamp_ns":1,"close":"20",
            "decision":{"reason":"open","target_quantity":null},
            "intent":{"reason":"open","side":"BUY","quantity":"1","price":"21"}})]);
        let cause = json!({"input":{"factors":{"close":{}}},"contract":"ONLYALPHA_MINUTE_CAUSAL_V2","evidence":{"observations":observations["pages"]}});
        let order = json!({"created_at":{"unix_nanos":1},"order_id":{"value":"o"},"side":"BUY","status":"FILLED",
            "quantity":{"value":"1.0"},"price":{"value":"21.00"},"metadata":{"reason_code":"open"},"last_trade_id":{"value":"t"}});
        let members = [
            member(
                "causal_evidence",
                &json!({"body":cause,"v":1,"a":2,"b":3,"c":4}),
            ),
            member("economic_result", &json!({"orders":[{"snapshot":order}]})),
        ];
        let read = || minute(&members, 1, 0..1, false).unwrap().pop().unwrap();
        assert!(read().finish().is_err());
        let mut fill = json!({"order_id":"o","trade_id":"wrong","side":"BUY","quantity":"1.000","applied_ns":"40"});
        assert!(read().attach(fill.clone()).is_err());
        fill["trade_id"] = json!("t");
        let mut signal = read();
        signal.attach(fill.clone()).unwrap();
        assert_eq!(
            signal.finish().unwrap(),
            json!({"timestamp_ns":"1","factors":{"close":"20"},
            "reason":"open","target_quantity":null,"action":"BUY","order_id":"o","order_status":"FILLED","trades":[fill]})
        );
    }

    #[test]
    fn next_open_follows_the_exact_pending_signal_even_beyond_the_page() {
        let pending = json!({"signal_input":"bar","source_sequence":1,"decision_identity":"a","signal_time":"10",
            "quantity":{"value":"1"},"side":"BUY"});
        let bar = json!({"input_identity":"bar","source_sequence":1,"raw_signal":{
            "input":{"identity":"bar","decision_identity":"a","as_of":{"unix_nanos":10}},
            "decision":{"reason":"buy","target_quantity":"1"},"factors":{"fast":{"value":"11"},"slow":{"value":"10"}}},
            "policy":{"status":"PENDING","signal":pending}});
        let mut facts = json!([
            {"family":"OPEN","body":{"status":"NO_PENDING"}},{"family":"BAR","body":bar},
            {"family":"EXECUTION"},{"family":"OPEN","body":{"status":"FILLED","signal":pending,"order":"o","trade":"t"}}
        ]);
        let read = |facts: &Value| next_open(&compact_text(facts), 2, 0..1);
        let mut row = read(&facts).unwrap().pop().unwrap();
        let trade = json!({"order_id":"o","trade_id":"t","quantity":"1","side":"BUY"});
        row.attach(trade.clone()).unwrap();
        assert!(row.attach(trade).is_err());
        assert_eq!(row.finish().unwrap()["order_id"], "o");
        facts[3]["body"]["signal"]["decision_identity"] = json!("b");
        assert!(read(&facts).is_err());
        let mut rejected = json!({"status":"REJECTED","signal":pending});
        assert!(next_open_signal(&bar, &rejected, false).is_err());
        rejected["reason"] = json!("INSUFFICIENT_FUNDS");
        assert_eq!(
            next_open_signal(&bar, &rejected, false)
                .unwrap()
                .finish()
                .unwrap()["unfilled_reason"],
            "INSUFFICIENT_FUNDS"
        );
        let cancelled =
            json!({"signal":{"status":"CANCELLED","reason":"INPUT_EXHAUSTED","signal":pending}});
        for (result, last, status) in [
            (&rejected, false, "REJECTED"),
            (&cancelled, true, "CANCELLED"),
        ] {
            let row = next_open_signal(&bar, result, last)
                .unwrap()
                .finish()
                .unwrap();
            assert_eq!(row["action"], "BUY");
            assert_eq!(row["order_status"], status);
            assert_eq!(row["order_id"], Value::Null);
            assert_eq!(row["trades"], json!([]));
        }
        assert!(next_open_signal(&bar, &rejected, true).is_err());
    }
}
