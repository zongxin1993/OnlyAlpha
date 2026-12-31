//! 在同一份已完成授权和独立复核的发布中投影明细。分页不产生新的经济事实。
use super::{Error, Member, Result, array, content, ensure, hash, parse, required, spot, text};
use crate::runtime_generation::{MINUTE_SPOT_PROFILE, MINUTE_USDM_PROFILE};
use onlyalpha_domain::execution_history::{ECONOMIC_PAGE_ROWS, economic_page_range};
use onlyalpha_json::{Value, json, record_fields};
use std::{collections::BTreeMap, ops::Range};

pub(super) fn field<'a>(raw: &'a str, key: &str) -> Result<&'a str> {
    let parts = record_fields(raw, 64).map_err(|_| Error::Integrity)?;
    required(&parts, key)
}

fn index(value: &Value) -> Result<usize> {
    value
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .ok_or(Error::Integrity)
}

fn nanos(value: &Value) -> Result<String> {
    Ok(value.as_i64().ok_or(Error::Integrity)?.to_string())
}

pub(super) fn rows(
    members: &[Member],
    statistics: &Value,
    trades: bool,
    range: Range<usize>,
) -> Result<Vec<Value>> {
    let profile = statistics.get("profile").map(text).transpose()?;
    ensure(matches!(
        profile,
        None | Some(MINUTE_SPOT_PROFILE | MINUTE_USDM_PROFILE)
    ))?;
    let key = if trades { "trade_count" } else { "bar_count" };
    let count = text(&statistics[key])?
        .parse()
        .map_err(|_| Error::Integrity)?;
    ensure(range.start <= range.end && range.end <= count)?;
    if range.is_empty() {
        return Ok(Vec::new());
    }
    if trades {
        trade_rows(
            members,
            text(&statistics["currency"])?,
            profile,
            count,
            range,
        )
    } else {
        close_rows(
            content(members, "close_curve")?,
            profile.is_some(),
            count,
            range,
        )
    }
}

fn close_rows(raw: &str, minute: bool, count: usize, range: Range<usize>) -> Result<Vec<Value>> {
    let mut out = Vec::with_capacity(range.len());
    visit_closes(raw, minute, count, range, |time, row| {
        out.push(close_point(time, row)?);
        Ok(())
    })?;
    Ok(out)
}

pub(super) fn close_point(time: i64, row: &Value) -> Result<Value> {
    let drawdown = match row.get("drawdown").ok_or(Error::Integrity)? {
        Value::Null => None,
        value => Some(text(value)?),
    };
    Ok(json!({
        "timestamp_ns": time.to_string(),
        "account_sequence": index(&row["account_sequence"])?.to_string(),
        "execution_prefix": index(&row["execution_prefix"])?.to_string(),
        "nav": text(&row["nav"])?,
        "high_water_mark": text(&row["high_water_mark"])?,
        "drawdown": drawdown,
    }))
}

// 只读各柱收盘点。账户的期初点及柱内点不属于这条时间轴。
pub(super) fn visit_closes(
    raw: &str,
    minute: bool,
    count: usize,
    range: Range<usize>,
    mut visit: impl FnMut(i64, &Value) -> Result<()>,
) -> Result<()> {
    let mut point = |row: &Value| {
        let time = if minute {
            row["timestamp_ns"].as_i64()
        } else {
            text(&row["bar_end_ns"])?.parse::<i64>().ok()
        }
        .ok_or(Error::Integrity)?;
        visit(time, row)
    };
    // 形状由对应模型的独立复核限定。此处仅按已验证的行容器寻址。
    let rows = parse(if minute { field(raw, "rows")? } else { raw })?;
    if let Some(points) = rows.as_array() {
        ensure(points.len() == count)?;
        points[range].iter().try_for_each(point)
    } else {
        economic_page_range(&rows, count, range)
            .map_err(|_| Error::Integrity)?
            .try_for_each(|row| point(&row.map_err(|_| Error::Integrity)?))
    }
}

// 分钟现货的成交只引用原始执行输入。同一页多个成交只开页一次。
fn reopen_spot(trades: &mut [Value], pages: &Value, count: usize) -> Result<()> {
    for group in trades.chunk_by_mut(|a, b| a["input"]["page"] == b["input"]["page"]) {
        let page = index(&group[0]["input"]["page"])?;
        let first = page
            .checked_mul(ECONOMIC_PAGE_ROWS)
            .ok_or(Error::Integrity)?;
        let end = first.saturating_add(ECONOMIC_PAGE_ROWS).min(count);
        let mut inputs = economic_page_range(pages, count, first..end)
            .map_err(|_| Error::Integrity)?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|_| Error::Integrity)?;
        for trade in group {
            let i = index(&trade["sequence"])?
                .checked_sub(1)
                .ok_or(Error::Integrity)?;
            let row = inputs
                .get_mut(i % ECONOMIC_PAGE_ROWS)
                .ok_or(Error::Integrity)?;
            ensure(
                i / ECONOMIC_PAGE_ROWS == page
                    && trade["input"] == json!({"page":page,"row":i,"sha256":hash(row)}),
            )?;
            trade["input"] = row.take();
        }
    }
    Ok(())
}

fn spot_fees(broker: &Value) -> Result<Value> {
    let mut fees = BTreeMap::new();
    for fee in array(&broker["payload"]["spot_fees"])? {
        let amount = &fee["amount"];
        let code = text(&amount["currency"]["code"])?;
        ensure(fees.insert(code, text(&amount["amount"])?).is_none())?;
    }
    Ok(json!(fees))
}

fn trade_rows(
    members: &[Member],
    currency: &str,
    profile: Option<&str>,
    count: usize,
    range: Range<usize>,
) -> Result<Vec<Value>> {
    let result =
        record_fields(content(members, "economic_result")?, 64).map_err(|_| Error::Integrity)?;
    let Value::Array(mut all) = parse(required(&result, "trades")?)? else {
        return Err(Error::Integrity);
    };
    ensure(all.len() == count)?;
    let mut selected = all.drain(range).collect::<Vec<_>>();
    drop(all);
    let spot_minute = profile == Some(MINUTE_SPOT_PROFILE);
    if spot_minute {
        let facts = content(members, "execution_facts")?;
        let execution = parse(required(&result, "execution")?)?;
        reopen_spot(
            &mut selected,
            &parse(field(facts, "inputs")?)?,
            index(&execution["transaction_count"])?,
        )?;
    }
    let mut rows = Vec::with_capacity(selected.len());
    for trade in selected {
        let input = &trade["input"];
        let broker = if profile == Some(MINUTE_USDM_PROFILE) {
            &input["payload"]["broker"]["record"]
        } else {
            &input["broker_record"]
        };
        let fill = &broker["payload"]["fill"];
        let order = text(&fill["order_id"]["value"])?;
        let sequence = index(&trade["sequence"])?;
        ensure(
            sequence > 0
                && input["op"] == "FILL"
                && input["payload"]["order"] == order
                && trade["transaction"] == format!("ETX-{}", hash(input)),
        )?;
        let mut row = json!({
            "sequence": sequence.to_string(), "transaction": trade["transaction"],
            "trade_id": text(&fill["trade_id"]["value"])?, "order_id": order,
            "quantity": text(&fill["quantity"]["value"])?, "price": text(&fill["price"]["value"])?,
            "liquidity_side": text(&fill["liquidity_side"])?,
            "event_ns": nanos(&fill["ts_event"]["unix_nanos"])?, "applied_ns": nanos(&input["time"])?,
        });
        if spot_minute {
            row["fees"] = spot_fees(broker)?;
        }
        rows.push(row);
    }
    // 方向属于订单。成交可能只覆盖部分订单，不能按数组位置配对。
    {
        let orders = parse(required(&result, "orders")?)?;
        let mut sides = BTreeMap::new();
        for order in array(&orders)? {
            let snapshot = &order["snapshot"];
            let id = text(&snapshot["order_id"]["value"])?;
            ensure(sides.insert(id, text(&snapshot["side"])?).is_none())?;
        }
        for row in &mut rows {
            let side = *sides
                .get(text(&row["order_id"])?)
                .ok_or(Error::MissingEvidence)?;
            ensure(matches!(side, "BUY" | "SELL"))?;
            row["side"] = json!(side);
        }
    }
    if !spot_minute {
        let raw = if profile.is_some() {
            content(members, "execution_facts")?
        } else {
            field(content(members, "causal_evidence")?, "body")?
        };
        let checkpoint = field(raw, "account_checkpoint")?;
        bind_charges(&mut rows, &parse(field(checkpoint, "journal")?)?, currency)?;
    }
    Ok(rows)
}

// 两种按结算币收费的模型，取账户实际入账的逐笔命令，排除预留、资金费和估值。
fn bind_charges(rows: &mut [Value], journal: &Value, currency: &str) -> Result<()> {
    let mut charges = BTreeMap::new();
    for command in array(journal)?.iter().filter(|c| c["op"] == "TRADE") {
        let p = &command["payload"];
        ensure(charges.insert(text(&p["execution"])?, p).is_none())?;
    }
    for row in rows {
        let p = charges
            .remove(text(&row["transaction"])?)
            .ok_or(Error::MissingEvidence)?;
        ensure(
            p["trade"] == row["trade_id"]
                && p["order"] == row["order_id"]
                && p["side"] == row["side"]
                && spot::decimal(&p["rebates"])?.is_zero(),
        )?;
        row["fees"] = json!({(currency):text(&p["charges"])?});
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use onlyalpha_domain::execution_history::EconomicPages;
    use onlyalpha_json::compact_text;

    fn member(key: &str, body: &Value) -> Member {
        Member {
            key: key.into(),
            descriptor: String::new(),
            content: compact_text(body),
        }
    }

    #[test]
    fn close_pages_preserve_equity_time_and_nullable_drawdown() {
        let mut stats = json!({"bar_count":"129"});
        let mut points: Vec<_> = (1..=129_i64)
            .map(|i| {
                json!({
                    "bar_end_ns":(i * 60_000_000_000).to_string(),
                    "account_sequence":i+3, "execution_prefix":2*i, "nav":"99.50000000",
                    "high_water_mark":"100.00000000","drawdown":"0.00500000"
                })
            })
            .collect();
        let expected = json!({"timestamp_ns":"7740000000000","account_sequence":"132",
            "execution_prefix":"258","nav":"99.50000000","high_water_mark":"100.00000000",
            "drawdown":"0.00500000"});
        let next_open = member("close_curve", &json!(points));
        assert_eq!(
            rows(&[next_open], &stats, false, 128..129).unwrap(),
            vec![expected.clone()]
        );
        for (i, point) in points.iter_mut().enumerate() {
            point.as_object_mut().unwrap().remove("bar_end_ns");
            point["timestamp_ns"] = json!((i as i64 + 1) * 60_000_000_000);
        }
        points[127]["drawdown"] = Value::Null;
        let mut curve = json!({"rows":EconomicPages::encode(points)});
        for profile in [MINUTE_SPOT_PROFILE, MINUTE_USDM_PROFILE] {
            stats["profile"] = json!(profile);
            let page = rows(&[member("close_curve", &curve)], &stats, false, 127..129).unwrap();
            assert_eq!(page.len(), 2);
            assert_eq!(page[0].get("drawdown"), Some(&Value::Null));
            assert_eq!(page[1], expected);
        }
        curve["rows"]["pages"][1]["first"] = json!(127);
        assert!(rows(&[member("close_curve", &curve)], &stats, false, 128..129).is_err());
    }

    // 受控原件只模拟投影所用字段。模拟成交在 101 ns 发生，103 ns 才应用。
    fn fixture(profile: Option<&str>) -> (Value, Value, Value) {
        let mut stats = json!({"currency":"USDT","trade_count":"1"});
        if let Some(p) = profile {
            stats["profile"] = json!(p);
        }
        let mut broker = json!({"payload":{"fill":{
            "trade_id":{"value":"t"},"order_id":{"value":"o"},"price":{"value":"10.20"},
            "quantity":{"value":"0.00200"},"ts_event":{"unix_nanos":101},"liquidity_side":"TAKER"
        }}});
        if profile == Some(MINUTE_SPOT_PROFILE) {
            broker["payload"]["spot_fees"] = json!([
                {"amount":{"currency":{"code":"BTC"},"amount":"0.00000100"},"from_credit":true},
                {"amount":{"currency":{"code":"USDT"},"amount":"0.00001000"},"from_credit":false}
            ]);
        }
        let mut input = json!({"op":"FILL","time":103,"payload":{"order":"o"}});
        if profile == Some(MINUTE_USDM_PROFILE) {
            input["payload"]["broker"] = json!({"record":broker});
        } else {
            input["broker_record"] = broker;
        }
        let digest = hash(&input);
        let tx = format!("ETX-{digest}");
        let mut result = json!({"execution":{"transaction_count":129},
            "orders":[{"snapshot":{"order_id":{"value":"other"},"side":"SELL"}},
                      {"snapshot":{"order_id":{"value":"o"},"side":"BUY"}}],
            "trades":[{"sequence":129,"transaction":tx,"input":input}]});
        let evidence = if profile == Some(MINUTE_SPOT_PROFILE) {
            result["trades"][0]["input"] = json!({"page":1,"row":128,"sha256":digest});
            let mut inputs = vec![json!({"op":"VALUATION"}); 128];
            inputs.push(input);
            json!({"inputs":EconomicPages::encode(inputs)})
        } else {
            json!({"account_checkpoint":{"journal":[
                {"op":"ECONOMIC","payload":{"kind":"FUNDING"}},
                {"op":"TRADE","payload":{"trade":"t","order":"o","execution":tx,"side":"BUY",
                    "charges":"0.00002040","rebates":"0.00000000"}}
            ]}})
        };
        (stats, result, evidence)
    }

    fn read(stats: &Value, result: &Value, evidence: &Value) -> Result<Vec<Value>> {
        let proof = if stats.get("profile").is_some() {
            member("execution_facts", evidence)
        } else {
            member("causal_evidence", &json!({"body":evidence}))
        };
        rows(
            &[member("economic_result", result), proof],
            stats,
            true,
            0..1,
        )
    }

    #[test]
    fn trade_pages_use_original_fills_and_account_charges_for_each_profile() {
        for profile in [None, Some(MINUTE_SPOT_PROFILE), Some(MINUTE_USDM_PROFILE)] {
            let (stats, result, evidence) = fixture(profile);
            let fees = if profile == Some(MINUTE_SPOT_PROFILE) {
                json!({"BTC":"0.00000100","USDT":"0.00001000"})
            } else {
                json!({"USDT":"0.00002040"})
            };
            assert_eq!(
                read(&stats, &result, &evidence).unwrap(),
                vec![json!({
                    "sequence":"129", "transaction":result["trades"][0]["transaction"],
                    "trade_id":"t","order_id":"o","side":"BUY","quantity":"0.00200",
                    "price":"10.20","liquidity_side":"TAKER","event_ns":"101","applied_ns":"103",
                    "fees":fees,
                })]
            );
        }
        assert_eq!(
            spot_fees(&json!({"payload":{"spot_fees":[]}})).unwrap(),
            json!({})
        );
    }

    #[test]
    fn trade_pages_reject_wrong_original_and_accept_empty_history() {
        let (stats, mut result, proof) = fixture(Some(MINUTE_SPOT_PROFILE));
        for (key, wrong) in [
            ("page", json!(0)),
            ("row", json!(127)),
            ("sha256", json!("wrong")),
        ] {
            let mut bad = result.clone();
            bad["trades"][0]["input"][key] = wrong;
            assert!(read(&stats, &bad, &proof).is_err());
        }
        result["orders"][1]["snapshot"]["order_id"]["value"] = json!("another");
        assert!(read(&stats, &result, &proof).is_err());
        for p in [None, Some(MINUTE_USDM_PROFILE)] {
            let (stats, mut result, mut proof) = fixture(p);
            proof["account_checkpoint"]["journal"][1]["payload"]["trade"] = json!("another");
            assert!(read(&stats, &result, &proof).is_err());
            proof["account_checkpoint"]["journal"][1]["payload"]["trade"] = json!("t");
            result["trades"][0]["transaction"] = json!("other");
            assert!(read(&stats, &result, &proof).is_err());
        }
        let empty = json!({"trade_count":"0"});
        assert!(rows(&[], &empty, true, 0..0).unwrap().is_empty());
        assert!(rows(&[], &empty, true, 0..1).is_err());
    }
}
