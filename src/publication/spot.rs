//! 回测冷读仅核对已保存的经济轨迹和事实顺序，不重新撮合。
use super::*;

/// 六柱模拟向量只检查持久化正文的可读性，不构造 Joined 或发布许可。
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) fn check_probe(payload: &[u8], start: i64, trace: &str) -> Result<()> {
    let raw = fields(
        std::str::from_utf8(payload).map_err(|_| Error::Integrity)?,
        5,
    )?;
    let members = BACKTEST
        .into_iter()
        .map(|key| {
            Ok(Member {
                key: key.to_owned(),
                descriptor: String::new(),
                content: required(&raw, key)?.to_owned(),
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let axis = Value::Array(
        (0..6_i64)
            .map(|n| {
                let open = start + n * 60_000_000_000;
                json!([open.to_string(), (open + 60_000_000_000).to_string()])
            })
            .collect(),
    );
    let mut binding = json!({"scope":{"run_id":"spot-execution-probe"},"runtime_generation":sha256_hex(b"spot-probe-scope"),
        "result_plan":{"members":[{},{"rows":6,"axis":hash(&axis)},{},{}]}});
    let body = required(&raw, "causal_evidence")?;
    let checked = inspect(&binding, &members, body)?;
    let References::Backtest { determinism, .. } = checked.ids else {
        return Err(Error::Mismatch);
    };
    ensure(determinism == hash(&json!(["ONLYALPHA_SPOT_DETERMINISM_V1", trace])))?;
    binding["scope"]["run_id"] = json!("another-run");
    ensure(inspect(&binding, &members, body).is_err())
}

pub(super) fn ownership(binding: &Value, configuration: &Value) -> Result<()> {
    ensure(
        configuration["runtime_kind"] == "BACKTEST"
            && text(&configuration["runtime"])? == text(&binding["scope"]["run_id"])?
            && text(&configuration["generation"])? == text(&binding["runtime_generation"])?,
    )
}

fn protocol(execution: &Value, source: &Value, summary: &Value, records: &Value) -> Result<()> {
    let rows = array(records)?;
    let scope = &source["binding"]["scope"];
    onlyalpha_broker::Scope::decode(scope).map_err(|_| Error::Integrity)?;
    ensure(
        execution["venue"]["source"] == hash(&source["binding"])
            && [
                "engine",
                "runtime",
                "gateway",
                "account",
                "generation",
                "runtime_kind",
            ]
            .iter()
            .all(|key| scope[*key] == execution["configuration"][*key])
            && summary["scope"] == *scope
            && summary["events"] == rows.len()
            && summary["bytes"].is_u64()
            && source["protocol_head"] == summary["head"],
    )?;
    let mut previous = "0".repeat(64);
    for (i, row) in rows.iter().enumerate() {
        onlyalpha_broker::Record::decode(row).map_err(|_| Error::Integrity)?;
        let bytes = onlyalpha_json::compact_without_root_member(row, "hash")
            .map_err(|_| Error::Integrity)?;
        ensure(
            row["sequence"] == i + 1
                && row["previous"] == previous
                && row["scope"] == *scope
                && row["hash"] == sha256_hex(&bytes),
        )?;
        previous = text(&row["hash"])?.to_owned();
    }
    ensure(summary["head"] == previous)
}

pub(super) fn fact_axis(value: &Value, bars: usize) -> Result<(usize, String)> {
    let rows = array(value)?;
    ensure(bars > 0 && rows.len() <= bars.saturating_mul(7).saturating_add(1))?;
    let mut axis = Vec::with_capacity(rows.len());
    let (mut opened, mut closed, mut finished) = (0, 0, false);
    for (index, row) in rows.iter().enumerate() {
        ensure(!finished && row["sequence"] == index + 1 && row["body"].is_object())?;
        match text(&row["family"])? {
            "EXECUTION" => {}
            "OPEN" if opened == closed && opened < bars => opened += 1,
            "BAR" if opened == closed + 1 && row["body"]["source_sequence"] == opened => {
                closed += 1
            }
            "END" if opened == bars && closed == bars => finished = true,
            _ => return Err(Error::Mismatch),
        }
        axis.push(json!([index + 1, row["family"], hash(&row["body"])]));
    }
    ensure(finished)?;
    Ok((rows.len(), hash(&Value::Array(axis))))
}

pub(super) fn inspect(binding: &Value, members: &[Member], body: &str) -> Result<Checked> {
    let proof = fields(body, 8)?;
    let execution = parse(required(&proof, "execution_binding")?)?;
    ownership(binding, &execution["configuration"])?;
    let run = parse(required(&proof, "run")?)?;
    ensure(
        run["execution"] == hash(&execution)
            && run["configuration"] == hash(&execution["configuration"])
            && execution["kind"] == "FINITE_BACKTEST",
    )?;
    ensure(parse(required(&proof, "account_checkpoint")?)?["schema_version"] == 6)?;
    let baseline = parse(required(&proof, "baseline")?)?;
    ensure(
        baseline.as_object().is_some_and(|o| o.len() == 8)
            && [
                "kind",
                "entry_at_ns",
                "valuation_at_ns",
                "entry_price",
                "quantity",
                "entry_fee_quote",
                "initial_equity",
                "final_equity",
            ]
            .iter()
            .all(|k| !baseline[*k].is_null()),
    )?;
    let mut source = parse(required(&proof, "source")?)?;
    ensure(
        source["schema_version"] == 3
            && source.as_object().is_some_and(|s| s.len() == 6)
            && pin(text(&source["head"])?)
            && source.get("application_order").is_some(),
    )?;
    protocol(
        &execution,
        &source,
        &parse(required(&proof, "protocol")?)?,
        &parse(required(&proof, "protocol_records")?)?,
    )?;
    let Value::Array(steps) = source["steps"].take() else {
        return Err(Error::Integrity);
    };
    ensure(
        steps
            .last()
            .is_some_and(|last| last["hash"] == source["head"]),
    )?;
    drop(source);
    let points = parse(required(&proof, "equity_points")?)?;
    let curve = parse(content(members, "close_curve")?)?;
    let close = array(&curve)?;
    let plan = &binding["result_plan"]["members"];
    ensure(plan[1]["rows"] == close.len() && !close.is_empty())?;
    let axis = close
        .iter()
        .map(|v| json!([v["bar_start_ns"], v["bar_end_ns"]]))
        .collect();
    ensure(plan[1]["axis"] == hash(&Value::Array(axis)))?;
    let events = parse(content(members, "execution_facts")?)?;
    let (rows, axis) = fact_axis(&events, close.len())?;
    let mut desc = plan[3].clone();
    desc["rows"] = json!(rows);
    desc["axis"] = json!(axis);
    let result = parse(content(members, "economic_result")?)?;
    ensure(
        result["run"]["status"] == "COMPLETED" && result["reconciliation"]["status"] == "MATCHED",
    )?;
    let trace = crate::worker::spot::verify_economic_trace(
        &execution,
        &result,
        array(&events)?,
        array(&points)?,
        close,
        steps.into_iter(),
    )
    .map_err(|_| Error::Mismatch)?;
    let evidence = sha256_hex(content(members, "causal_evidence")?.as_bytes());
    let determinism = hash(&json!(["ONLYALPHA_SPOT_DETERMINISM_V1", trace]));
    Ok(Checked {
        ids: References::Backtest {
            evidence,
            determinism,
        },
        facts: Some(desc),
    })
}
