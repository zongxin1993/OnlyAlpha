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
    let rows = usize::try_from(
        binding["result_plan"]["members"][1]["rows"]
            .as_u64()
            .ok_or(Error::Integrity)?,
    )
    .map_err(|_| Error::Integrity)?;
    let mut stats = spot::statistics(result, rows)?;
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
            .filter(|v| rows % 480 == 0 && v.len() == rows / 480)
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

fn axis_digest(rows: impl Iterator<Item = Result<Value>>) -> Result<String> {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    hash.update(b"[");
    for (i, row) in rows.enumerate() {
        if i > 0 {
            hash.update(b",");
        }
        hash.update(onlyalpha_json::compact_bytes(&row?));
    }
    hash.update(b"]");
    Ok(hash.finalize().iter().map(|v| format!("{v:02x}")).collect())
}

// 仅使用本次 inspect 从成员原文重新计算并核对过的摘要。
// parse 仍逐件确认规范编码，复演仍核对完整经济内容。
fn determinism(links: &Value) -> Result<String> {
    Ok(hash(&json!([
        "ONLYALPHA_MINUTE_DETERMINISM_V1",
        text(&links["execution_facts"])?,
        text(&links["close_curve"])?,
        text(&links["economic_result"])?,
    ])))
}

pub(super) fn inspect(
    binding: &Value,
    members: &[Member],
    body: &str,
    links: &Value,
) -> Result<Checked> {
    let mut cause = parse(body)?;
    let input = cause["input"].take();
    ensure(cause["contract"] == "ONLYALPHA_MINUTE_CAUSAL_V2")?;
    let (calc, replay) = retained(&input).map_err(|_| Error::Integrity)?;
    let strategy_definition = hash(&input["definition"]);
    ensure(
        cause.as_object().is_some_and(|v| v.len() == 3)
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
    drop(input);
    let mut payload = json!({});
    payload["causal_evidence"] = cause["evidence"].take();
    for key in ["execution_facts", "economic_result", "close_curve"] {
        payload[key] = parse(content(members, key)?)?;
    }
    // 确定性身份绑定实际发布原文。仅展开执行输入一次，权益原件按页消费。
    let (event_count, event_axis) =
        calculation::validate_verified(&calc, &payload, replay, |events| {
            (
                events.len(),
                axis_digest(
                    events
                        .iter()
                        .enumerate()
                        .map(|(i, event)| Ok(json!([i + 1, text(&event["op"])?, hash(event)]))),
                ),
            )
        })
        .map_err(|_| Error::Mismatch)?;
    let plan = &binding["result_plan"]["members"];
    let curve = &payload["close_curve"];
    let rows = array(&curve["rows"])?;
    ensure(!rows.is_empty() && plan[1]["rows"] == rows.len())?;
    let mut start = calc["start_ns"].as_i64().ok_or(Error::Integrity)?;
    let axis = axis_digest(rows.iter().map(|point| {
        let end = start.checked_add(60_000_000_000).ok_or(Error::Integrity)?;
        ensure(point["timestamp_ns"] == end)?;
        let row = json!([start.to_string(), end.to_string()]);
        start = end;
        Ok(row)
    }))?;
    ensure(plan[1]["axis"] == axis && calc["end_ns"] == start)?;
    let facts = &payload["execution_facts"];
    ensure(event_count > 0)?;
    let mut desc = plan[3].clone();
    desc["rows"] = json!(event_count);
    desc["axis"] = Value::String(event_axis?);
    let evidence = sha256_hex(content(members, "causal_evidence")?.as_bytes());
    let determinism = determinism(links)?;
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

#[cfg(test)]
#[test]
fn member_bytes_preserve_the_original_minute_determinism_digest() {
    let bodies = [
        ("execution_facts", json!({"op":"入账","cash":"100.00"})),
        (
            "close_curve",
            json!({"rows":[{"timestamp_ns":60_000_000_000_i64}]}),
        ),
        ("economic_result", json!({"events":[true,null,"\\\""]})),
    ];
    let members = bodies
        .iter()
        .map(|(key, body)| Member {
            key: key.to_string(),
            content: compact_text(body),
            descriptor: String::new(),
        })
        .collect::<Vec<_>>();
    let expected = hash(&json!([
        "ONLYALPHA_MINUTE_DETERMINISM_V1",
        hash(&bodies[0].1),
        hash(&bodies[1].1),
        hash(&bodies[2].1)
    ]));
    assert_eq!(determinism(&member_links(&members)).unwrap(), expected);
    assert!(determinism(&member_links(&members[1..])).is_err());
    assert!(parse(&format!(" {}", members[0].content)).is_err());
}
