//! 冷读只复核留存的事实、账户和独立基准。原件身份来自获胜 Run 的冻结绑定。
use super::*;
use crate::worker::minute::{binding as execution_binding, calculation, retained};
use bigdecimal::{BigDecimal, RoundingMode};

fn amount(raw: &Value) -> Result<BigDecimal> {
    let s = text(raw)?;
    ensure(s.len() <= 128 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'-' | b'.')))?;
    let n = s.parse::<BigDecimal>().map_err(|_| Error::Integrity)?;
    ensure(n.with_scale_round(8, RoundingMode::HalfEven) == n)?;
    Ok(n)
}
fn fixed(value: BigDecimal) -> String {
    value.with_scale(8).to_plain_string()
}

fn statistics(result: &Value, facts: &Value, benchmark: &Value, binding: &Value) -> Result<Value> {
    let mut stats = spot::statistics(result, 1440)?;
    let mut cycles = 0_u64;
    for allocation in array(&result["final_allocations"])? {
        // 与 Execution 的已核验净仓簿相同，尚未平仓的末轮不计入闭仓周期。
        let book = &allocation["snapshot"];
        let closed = book["cycle"]
            .as_u64()
            .and_then(|n| n.checked_sub(u64::from(book["status"] == "OPEN")))
            .ok_or(Error::Integrity)?;
        cycles = cycles.checked_add(closed).ok_or(Error::Integrity)?;
    }
    stats["closed_cycles"] = json!(cycles.to_string());
    stats["profile"] = binding["profile"].clone();
    stats["market"] = binding["market"].clone();
    let perpetual = binding["market"] == "BINANCE_USDM";
    if perpetual {
        let flows = facts["funding"]
            .as_object()
            .filter(|v| v.len() == 3)
            .ok_or(Error::Integrity)?;
        let mut net = BigDecimal::from(0);
        for (id, flow) in flows {
            ensure(flow["cashflow"]["source_fact"] == id.as_str())?;
            net += amount(&flow["cashflow"]["amount"])?;
        }
        let mut peak = None;
        for row in array(&result["account_equity_timeline"])? {
            let n = amount(&row["snapshot"]["occupied_margin"])?;
            peak = Some(peak.map_or_else(|| n.clone(), |prev: BigDecimal| prev.max(n.clone())));
        }
        stats["funding"] = json!(fixed(net));
        stats["margin"] = json!(fixed(amount(&result["final_account"]["occupied_margin"])?));
        stats["maintenance_required"] = json!(fixed(amount(
            &result["final_account"]["maintenance_required"]
        )?));
        stats["peak_margin"] = json!(fixed(peak.ok_or(Error::Integrity)?));
    } else {
        stats["funding"] = json!("NOT_APPLICABLE");
        stats["margin"] = json!("NOT_APPLICABLE");
    }
    ensure(
        benchmark["kind"] == "ANALYTICAL_ESTIMATE" && benchmark["currency"] == stats["currency"],
    )?;
    let mut summary = json!({});
    for key in [
        "kind",
        "quantity",
        "entry_price",
        "initial_cash",
        "opening_fee",
        "final_cash",
        "final_equity",
        "valuation_kind",
        "valuation_price",
    ] {
        summary[key] = json!(text(&benchmark[key])?);
    }
    summary["funding"] = if perpetual {
        json!(fixed(amount(&benchmark["funding"]["net"])?))
    } else {
        json!("NOT_APPLICABLE")
    };
    stats["benchmark"] = summary;
    Ok(stats)
}

pub(super) fn inspect(binding: &Value, members: &[Member], body: &str) -> Result<Checked> {
    let mut cause = parse(body)?;
    let input = cause["input"].take();
    let calc = retained(&input).map_err(|_| Error::Integrity)?;
    let strategy_definition = hash(&input["definition"]);
    ensure(
        cause["contract"] == "ONLYALPHA_MINUTE_CAUSAL_V1"
            && cause.as_object().is_some_and(|v| v.len() == 3)
            && binding["input_fingerprint"] == hash(&input)
            && input["binding"] == execution_binding(&calc, &input)
            && binding["scope"]["run_id"] == calc["run_id"]
            && binding["runtime_generation"] == calc["generation"]
            && binding["profile"] == calc["profile"]
            && binding["market"] == calc["model"]["market"]
            && binding["strategy_fingerprint"] == strategy_definition
            && binding["release_manifest_fingerprint"]
                == input["release"]["release_manifest_fingerprint"],
    )?;
    let mut payload = json!({});
    payload["causal_evidence"] = cause["evidence"].take();
    for key in ["execution_facts", "economic_result", "close_curve"] {
        payload[key] = parse(content(members, key)?)?;
    }
    calculation::validate_result(&calc, &payload).map_err(|_| Error::Mismatch)?;
    let plan = &binding["result_plan"]["members"];
    let curve = &payload["close_curve"];
    let rows = array(&curve["rows"])?;
    ensure(rows.len() == 1440 && plan[1]["rows"] == rows.len())?;
    let mut start = calc["start_ns"].as_i64().ok_or(Error::Integrity)?;
    let mut axis = Vec::with_capacity(rows.len());
    for point in rows {
        let end = start.checked_add(60_000_000_000).ok_or(Error::Integrity)?;
        ensure(point["timestamp_ns"] == end)?;
        axis.push(json!([start.to_string(), end.to_string()]));
        start = end;
    }
    ensure(plan[1]["axis"] == hash(&Value::Array(axis)) && calc["end_ns"] == start)?;
    let facts = &payload["execution_facts"];
    let events = array(&facts["inputs"])?;
    ensure(!events.is_empty())?;
    let mut axis = Vec::with_capacity(events.len());
    for (i, event) in events.iter().enumerate() {
        axis.push(json!([i + 1, text(&event["op"])?, hash(event)]));
    }
    let mut desc = plan[3].clone();
    desc["rows"] = json!(events.len());
    desc["axis"] = json!(hash(&Value::Array(axis)));
    let evidence = sha256_hex(content(members, "causal_evidence")?.as_bytes());
    let determinism = hash(&json!([
        "ONLYALPHA_MINUTE_DETERMINISM_V1",
        hash(facts),
        hash(curve),
        hash(&payload["economic_result"])
    ]));
    let statistics = statistics(
        &payload["economic_result"],
        facts,
        &curve["benchmark"],
        binding,
    )?;
    Ok(Checked {
        ids: References::Backtest {
            evidence,
            determinism,
            strategy_definition,
        },
        facts: Some(desc),
        statistics: Some(statistics),
    })
}
