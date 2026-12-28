//! 回测冷读仅核对已保存的经济轨迹和事实顺序，不重新撮合。
use super::*;

/// 六柱模拟向量只检查持久化正文的可读性，不构造 Joined 或发布许可。
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) fn check_probe(payload: &[u8], start: i64, trace: &str) -> Result<()> {
    let raw = fields(
        std::str::from_utf8(payload).map_err(|_| Error::Integrity)?,
        5,
    )?;
    let mut members = BACKTEST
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
    // 直接篡改内层原件，逐项重编码，不能仅凭外层摘要一致通过冷读。
    let mut altered = parse(body)?;
    if array(&altered["protocol_records"])?.is_empty() {
        altered["run"]["callback_execution"] = json!("0".repeat(64));
        return ensure(inspect(&binding, &members, &compact_text(&altered)).is_err());
    }
    for (path, replacement) in [
        ("/subject/runtime", json!("another-run")),
        ("/basis/notional", json!("2")),
        ("/components", json!([])),
    ] {
        let mut changed = altered.clone();
        let quote = &mut changed["baseline"]["entry_fee_quote"];
        let fee = &mut quote["fee_quote"];
        *fee.pointer_mut(path).ok_or(Error::Integrity)? = replacement;
        quote["fee_quote_fingerprint"] = json!(hash(fee));
        ensure(inspect(&binding, &members, &compact_text(&changed)).is_err())?;
    }
    for (path, replacement) in [
        ("/source/application_order", json!("999.00")),
        ("/source/steps/0/previous", Value::Null),
        ("/source/steps/0/born", Value::Null),
        ("/source/steps/7/dispatch/outcome", json!("REJECTED")),
        ("/source/steps/7/born/0/stream_at", json!(0)),
        ("/source/steps/8/protocol", json!("0".repeat(64))),
        ("/account_checkpoint", json!({"schema_version":6})),
        ("/baseline/final_equity", json!(true)),
        (
            "/baseline/entry_fee_quote/fee_quote/charges",
            json!("100.00"),
        ),
        ("/baseline/entry_price/value", json!("1.00")),
        ("/run/input_pin", json!("0".repeat(64))),
        ("/run/kernel_artifact", json!("0".repeat(64))),
        ("/run/callback_execution", json!("0".repeat(64))),
        ("/protocol/bytes", json!(0)),
    ] {
        let original = std::mem::replace(
            altered.pointer_mut(path).ok_or(Error::Integrity)?,
            replacement,
        );
        ensure(inspect(&binding, &members, &compact_text(&altered)).is_err())?;
        *altered.pointer_mut(path).ok_or(Error::Integrity)? = original;
    }
    // 六柱向量在第 4 根买入、第 6 根卖出。每次只替换一项，复核其余原件。
    let mut facts = parse(content(&members, "execution_facts")?)?;
    for (path, replacement) in [
        ("/0/schema_version", json!(2)),
        ("/0/body", json!({"status":"NO_PENDING","extra":true})),
        ("/10/body/admission/accepted", json!(false)),
        (
            "/10/body/admission/market_provenance/venue_acceptance_proven",
            json!(true),
        ),
        ("/10/body/admission/market_provenance/kind", json!("VENUE")),
        (
            "/10/body/admission/market_provenance/reference_policy",
            json!("OTHER"),
        ),
        (
            "/10/body/admission/market_provenance/rules_snapshot",
            json!({}),
        ),
        ("/10/body/venue_facts", json!([])),
        ("/20/body/execution_price/value", json!("99.990000")),
        (
            "/20/body/economic_evidence/gross_notional/amount",
            json!("1.00"),
        ),
    ] {
        let original = std::mem::replace(
            facts.pointer_mut(path).ok_or(Error::Integrity)?,
            replacement,
        );
        members[3].content = compact_text(&facts);
        ensure(inspect(&binding, &members, body).is_err())?;
        *facts.pointer_mut(path).ok_or(Error::Integrity)? = original;
    }
    members[3].content = compact_text(&facts);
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
    use onlyalpha_domain::{base::OnlyDomainModel, value::OnlyMoney};
    let rows = array(records)?;
    let binding = &source["binding"];
    let scope = &binding["scope"];
    let config = &execution["configuration"];
    let venue = &execution["venue"];
    let cash = &binding["initial_cash"];
    let matching = &venue["settings"]["matching"];
    decimal(&cash["amount"])?;
    let broker = onlyalpha_broker_virtual::NextOpenBroker::new(
        onlyalpha_broker::Scope::decode(scope).map_err(|_| Error::Integrity)?,
        text(&venue["artifact"])?,
        OnlyMoney::from_record(cash).map_err(|_| Error::Integrity)?,
        decimal(&matching["buy_multiplier"])?,
        decimal(&matching["sell_multiplier"])?,
    )
    .map_err(|_| Error::Integrity)?;
    ensure(
        broker.source_fingerprint() == text(&venue["source"])?
            && cash["amount"] == config["initial_cash"]
            && cash["currency"] == config["currency"]
            && scope
                .as_object()
                .is_some_and(|s| s.iter().all(|(key, value)| &config[key] == value)),
    )?;
    onlyalpha_broker::source_recovery::verify_next_open_source(
        source,
        broker.source_fingerprint(),
        summary,
        rows,
    )
    .map_err(|_| Error::Integrity)
}

pub(super) fn decimal(value: &Value) -> Result<onlyalpha_domain::numeric::OnlyDecimal> {
    let text = text(value)?;
    ensure(text.len() <= 128)?;
    text.parse::<onlyalpha_domain::numeric::OnlyDecimal>()
        .ok()
        .filter(|n| n.to_bounded_plain_string(128, 36).is_some())
        .ok_or(Error::Integrity)
}

fn baseline_quote(execution: &Value, baseline: &Value) -> Result<()> {
    let resolver = &execution["resolver"];
    let quote = &baseline["entry_fee_quote"];
    let fee = &quote["fee_quote"];
    onlyalpha_wasm_host::spot_market::SpotPolicy::verify_retained_entry_fee(execution, quote)
        .map_err(|_| Error::Integrity)?;
    ensure(
        quote.as_object().is_some_and(|o| o.len() == 14)
            && quote["rules_fingerprint"] == resolver["rules_fingerprint"]
            && decimal(&fee["charges"])? == decimal(&quote["charges"]["amount"])?
            && decimal(&fee["rebates"])? == decimal(&quote["rebates"]["amount"])?,
    )
}

pub(super) fn fact_axis(value: &Value, bars: usize) -> Result<(usize, String)> {
    let rows = array(value)?;
    ensure(bars > 0 && rows.len() <= bars.saturating_mul(7).saturating_add(1))?;
    let mut axis = Vec::with_capacity(rows.len());
    let (mut opened, mut closed, mut finished) = (0, 0, false);
    for (index, row) in rows.iter().enumerate() {
        ensure(
            !finished
                && row.as_object().is_some_and(|fields| fields.len() == 4)
                && row["schema_version"] == 1
                && row["sequence"] == index + 1
                && row["body"].is_object(),
        )?;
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
    use onlyalpha_domain::{base::OnlyDomainModel, identifiers::OnlyInstrumentId};
    let proof = fields(body, 8)?;
    let execution = parse(required(&proof, "execution_binding")?)?;
    ownership(binding, &execution["configuration"])?;
    let run = parse(required(&proof, "run")?)?;
    let strategy_definition = text(&run["strategy_definition"])?;
    let callback = onlyalpha_strategy::callback::NativeInstrumentRegistry::execution_fingerprint(
        strategy_definition,
    )
    .map_err(|_| Error::Integrity)?;
    let result = parse(content(members, "economic_result")?)?;
    let checkpoint = required(&proof, "account_checkpoint")?;
    ensure(
        run["callback_execution"] == callback
            && run["kernel_artifact"] == execution["venue"]["artifact"]
            && run["input_pin"] == result["manifest"]["input_pin"]
            && result["runtime_performance"]["account_checkpoint"]
                == sha256_hex(checkpoint.as_bytes()),
    )?;
    let baseline = parse(required(&proof, "baseline")?)?;
    let mut source = parse(required(&proof, "source")?)?;
    let records = parse(required(&proof, "protocol_records")?)?;
    protocol(
        &execution,
        &source,
        &parse(required(&proof, "protocol")?)?,
        &records,
    )?;
    let Value::Array(steps) = source["steps"].take() else {
        return Err(Error::Integrity);
    };
    drop(source);
    let points = parse(required(&proof, "equity_points")?)?;
    let first = &steps.first().ok_or(Error::Integrity)?["action"];
    let instrument = &execution["configuration"]["instruments"][0];
    let id = OnlyInstrumentId::from_record(&first["instrument"]).map_err(|_| Error::Integrity)?;
    ensure(
        instrument["id"] == id.to_string()
            && steps
                .iter()
                .map(|step| &step["action"])
                .filter(|action| action["kind"] == "OPEN")
                .all(|action| {
                    action["instrument"] == first["instrument"]
                        && action["open"]["precision"] == instrument["price_precision"]
                })
            && first["bar_start"] == result["run"]["initial_time"]["unix_nanos"]
            && steps.last().ok_or(Error::Integrity)?["action"]["at"]
                == result["run"]["final_time"]["unix_nanos"]
            && execution["initial_ns"] == execution["policy_settings"]["policy"]["start_ns"],
    )?;
    onlyalpha_runtime::OnlyAlphaRuntime::verify_retained_next_open(
        &run,
        &execution,
        &result,
        &parse(checkpoint)?,
        array(&points)?,
        &baseline,
        &first["open"],
        array(&records)?,
    )
    .map_err(|_| Error::Mismatch)?;
    baseline_quote(&execution, &baseline)?;
    drop(records);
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
            strategy_definition: strategy_definition.to_owned(),
        },
        facts: Some(desc),
        statistics: Some(statistics(&result, close.len())?),
    })
}

// 复用本次完整复核中的账户结果。避免为统计查询另读一份经济正文。
pub(super) fn statistics(result: &Value, bars: usize) -> Result<Value> {
    let account = &result["runtime_performance"]["summary"];
    let currency = text(&result["scope"]["currency"]["code"])?;
    let amount = |value: &Value| -> Result<String> {
        let plain = decimal(value)?
            .to_bounded_plain_string(1024, 512)
            .ok_or(Error::Integrity)?;
        let (whole, fraction) = plain.split_once('.').unwrap_or((&plain, ""));
        Ok(format!("{whole}.{fraction:0<8}"))
    };
    let timeline = &result["account_equity_timeline"];
    let initial = if result["runtime_performance"]["schema_version"] == 2 {
        let count = bars.checked_add(1).ok_or(Error::Integrity)?;
        let genesis = onlyalpha_domain::execution_history::economic_page_rows(timeline, count)
            .map_err(|_| Error::Integrity)?
            .next()
            .ok_or(Error::MissingEvidence)?
            .map_err(|_| Error::Integrity)?;
        amount(&genesis["snapshot"]["cash"])?
    } else {
        amount(&timeline[0]["snapshot"]["cash"])?
    };
    Ok(json!({
        "bar_count":bars.to_string(),"currency":currency,
        "trade_count":result["execution"]["trade_count"].as_u64().ok_or(Error::Integrity)?.to_string(),
        "initial_cash":initial,
        "final_cash":amount(&result["final_account"]["cash"])?,
        "initial_equity":amount(&account["initial_equity"])?,
        "final_equity":amount(&account["final_equity"])?,
        "net_pnl":amount(&account["net_pnl"])?,
        "maximum_drawdown":amount(&account["maximum_drawdown"])?,
        "fees":{(currency):amount(&account["fees"])?},
    }))
}
