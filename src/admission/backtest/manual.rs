//! 手工冻结、资格评估与晋升仍由原策略记录拥有。重用授予时分别核验两次验证。
use super::*;
use onlyalpha_domain::execution_history::record_digest;
use onlyalpha_json::parse_record;
use strategy::ManualStrategy;

use strategy::MANUAL_RECORD_LIMIT as LIMIT;
const REASON: &str = "MANUAL_STRATEGY_TO_BACKTEST";

fn body(record: &Value) -> Result<String> {
    let bytes = canonical(record)?.0;
    if bytes.len() > LIMIT {
        return Err(Error::Invalid);
    }
    Ok(bytes)
}
fn parse(raw: &str) -> Result<Value> {
    let record = parse_record(raw.as_bytes(), LIMIT).map_err(|_| Error::Corrupt)?;
    ensure(body(&record)? == raw)?;
    Ok(record)
}

// 验证记录只固定有序原件的身份。已受理选择和封存表仍是原件的唯一来源。
pub(super) fn retained_material(material: &Value) -> Result<Value> {
    let dataset = &material["dataset"];
    let source = &dataset["selection"];
    if source["kind"] != "RECORDED_RANGE" {
        return Ok(material.clone());
    }
    let count = source["parts"].as_array().ok_or(Error::Corrupt)?.len();
    let mut retained = json!({});
    for (key, value) in material.as_object().ok_or(Error::Corrupt)? {
        if key != "dataset" {
            retained[key] = value.clone();
        }
    }
    let mut summary = json!({});
    for (key, value) in dataset.as_object().ok_or(Error::Corrupt)? {
        if !matches!(
            key.as_str(),
            "selection" | "acquisition_ids" | "reference_seals"
        ) {
            summary[key] = value.clone();
        }
    }
    summary["range"] = json!({"schema_version":1,"count":count,
        "selection_sha256":record_digest(source), "acquisitions_sha256":record_digest(&dataset["acquisition_ids"]),
        "seals_sha256":dataset.get("reference_seals").map(record_digest)});
    retained["dataset"] = summary;
    Ok(retained)
}

fn expand_material(
    stored: &Value,
    source: &Value,
    ids: Vec<Value>,
    seals: Option<Vec<Value>>,
) -> Result<Value> {
    let mut full = stored.clone();
    let dataset = full
        .get_mut("dataset")
        .and_then(Value::as_object_mut)
        .ok_or(Error::Corrupt)?;
    let reference = dataset.remove("range").ok_or(Error::Corrupt)?;
    ensure(
        reference["count"] == ids.len() && reference["selection_sha256"] == record_digest(source),
    )?;
    dataset.insert("selection".into(), source.clone());
    dataset.insert("acquisition_ids".into(), Value::Array(ids));
    if let Some(days) = seals {
        dataset.insert("reference_seals".into(), Value::Array(days));
    }
    ensure(retained_material(&full)? == *stored)?;
    Ok(full)
}

/// 从本次事务内的原封存恢复验证材料，按选择顺序批读。缺失、重名或错序均拒绝。
async fn reopen_material(
    tx: &Transaction<'_>,
    row: &OriginalPreparation,
    stored: &Value,
) -> Result<Value> {
    let source = &row.outputs["source"];
    if source["kind"] != "RECORDED_RANGE" {
        return Ok(stored.clone());
    }
    let reference = &stored["dataset"]["range"];
    let parts = source["parts"].as_array().ok_or(Error::Corrupt)?;
    ensure(
        reference["count"] == parts.len() && reference["selection_sha256"] == record_digest(source),
    )?;
    let namespace = text(&row.accepted["semantic_store_id"])?;
    let mut ids = Vec::with_capacity(parts.len());
    let mut seals = (row.accepted["input"]["market"] == "BINANCE_USDM")
        .then(|| Vec::with_capacity(parts.len()));
    for batch in parts.chunks(128) {
        let raw = onlyalpha_json::compact_text(&Value::Array(batch.to_vec()));
        let rows = tx
            .query(
                "SELECT k.ord, p.acquisition_id
             FROM jsonb_array_elements($1::text::jsonb) WITH ORDINALITY k(part,ord)
             JOIN public.market_acquisition_source_origin p
               ON p.integration_id=(k.part->>'integration_id')::uuid
              AND p.integration_revision=k.part->>'integration_revision_fingerprint'
             JOIN public.market_data_acquisition_attempt a USING(acquisition_id)
             JOIN public.market_data_acquisition_attempt_outcome o USING(attempt_id)
             JOIN public.market_data_revision r USING(revision_id)
             WHERE r.revision_fingerprint=k.part->>'market_data_revision_fingerprint'
               AND o.outcome='COMPLETE' AND o.detail='EXACT_MARKET_DATA_SEALED'
             ORDER BY k.ord LIMIT 129",
                &[&raw],
            )
            .await
            .map_err(db)?;
        ensure(rows.len() == batch.len())?;
        for (i, item) in rows.iter().enumerate() {
            ensure(item.get::<_, i64>(0) == (i + 1) as i64)?;
            ids.push(Value::String(item.get(1)));
        }
        if let Some(days) = seals.as_mut() {
            let rows=tx.query(
                "SELECT k.ord, s.role, s.revision_fingerprint, s.evidence::text
                 FROM jsonb_array_elements($1::text::jsonb) WITH ORDINALITY k(part,ord)
                 JOIN public.market_reference_seal s
                   ON s.semantic_store_id=$2::text::uuid AND s.integration_id=(k.part->>'integration_id')::uuid
                  AND s.integration_revision=k.part->>'integration_revision_fingerprint'
                 ORDER BY k.ord,s.role LIMIT 385",&[&raw,&namespace]).await.map_err(db)?;
            ensure(rows.len() == 3 * batch.len())?;
            for (i, group) in rows.as_chunks::<3>().0.iter().enumerate() {
                let mut day = json!({});
                for item in group {
                    ensure(item.get::<_, i64>(0) == (i + 1) as i64)?;
                    let role: &str = item.get(1);
                    let evidence = parse_record(item.get::<_, &str>(3).as_bytes(), 65536)
                        .map_err(|_| Error::Corrupt)?;
                    day[role] =
                        json!({"revision_fingerprint":item.get::<_,&str>(2),"evidence":evidence});
                }
                days.push(day);
            }
        }
    }
    expand_material(stored, source, ids, seals)
}

// 从冻结回调而非执行结果确定各别名的预热长度和共同首个完整时点。
fn blend_minimum(build: &Value, market: &Value, instrument: &Value, minima: &Value) -> Result<u64> {
    let entry = text(&build["native"]["entry_point"])?;
    let code = match (entry, market.as_str()) {
        (strategy::SPOT_BLEND_ENTRY, Some("BINANCE_SPOT")) => "SPOT",
        (strategy::USDM_BLEND_ENTRY, Some("BINANCE_USDM")) => "USDM",
        _ => return Err(Error::Corrupt),
    };
    let blend = &build["blend"];
    exact_fields(
        blend,
        &[
            "blend_id",
            "blend_revision_fingerprint",
            "configuration_fingerprint",
            "market",
            "instrument_id",
        ],
    )?;
    ensure(blend["market"] == code && blend["instrument_id"] == *instrument)?;
    text(&blend["blend_id"])?;
    pin(&blend["blend_revision_fingerprint"])?;
    pin(&blend["configuration_fingerprint"])?;
    factor_minimum(entry, &build["factors"], minima)
}

fn factor_minimum(entry: &str, factors: &Value, minima: &Value) -> Result<u64> {
    let aliases = strategy::bound_aliases(entry, factors).map_err(|_| Error::Corrupt)?;
    let values = minima.as_array().ok_or(Error::Corrupt)?;
    ensure(aliases.len() == values.len())?;
    let mut longest = 0;
    for (alias, value) in aliases.into_iter().zip(values) {
        let proof = &factors[alias];
        let nodes = proof["nodes"].as_array().ok_or(Error::Corrupt)?;
        let minimum = signal_minimum(nodes)?;
        ensure(minimum > 0 && proof["minimum_observations"] == minimum && *value == minimum)?;
        let extra = if strategy::is_conditional(entry) {
            u64::from(proof["uses_previous"].as_bool().ok_or(Error::Corrupt)?)
        } else {
            0
        };
        longest = longest.max(minimum.checked_add(extra).ok_or(Error::Corrupt)?);
    }
    Ok(longest)
}

fn signal_minimum(nodes: &[Value]) -> Result<u64> {
    use onlyalpha_operators::algebra::Operator;
    if let [volume] = nodes
        && volume["field"] == "volume"
    {
        let reference = onlyalpha_calculation::factor_expr::FactorExpr::compile("$volume")
            .map_err(|_| Error::Corrupt)?;
        ensure(
            strategy::blend_nodes(&reference)?
                .as_array()
                .is_some_and(|v| v.as_slice() == nodes),
        )?;
        return Ok(1);
    }
    // 多列图的预热由参考图决定，再逐项核对输入、比较、常量、算子和窗口。
    if nodes.iter().any(|v| {
        v["field"] == "high"
            || v["field"] == "low"
            || v["field"] == "open"
            || v["field"] == "volume"
    }) {
        let fields = nodes
            .iter()
            .filter_map(|v| v["field"].as_str().map(str::to_owned))
            .collect::<std::collections::BTreeSet<_>>();
        let wilder = nodes
            .iter()
            .find(|node| node["type_id"] == Operator::WilderFilter.type_id());
        let minimum = match fields.len() {
            2 if fields.contains("volume") => 1,
            1 | 2 => usize::try_from(
                nodes
                    .iter()
                    .find_map(|v| v["window"].as_u64())
                    .ok_or(Error::Corrupt)?,
            )
            .map_err(|_| Error::Corrupt)?,
            3 if wilder.is_some() => wilder
                .and_then(|node| node["window"].as_u64())
                .and_then(|n| usize::try_from(n).ok())
                .and_then(|n| n.checked_add(1))
                .ok_or(Error::Corrupt)?,
            3 => 2,
            4 => 1,
            _ => return Err(Error::Corrupt),
        };
        let (_, reference) = crate::factor_build::bar_reference(&fields, minimum, wilder.is_some())
            .ok_or(Error::Corrupt)?;
        let expected = strategy::blend_nodes(reference.expr()).map_err(|_| Error::Corrupt)?;
        ensure(expected.as_array().is_some_and(|v| v.as_slice() == nodes))?;
        return Ok(reference.expr().minimum_observations() as u64);
    }
    let [close, rest @ ..] = nodes else {
        return Err(Error::Corrupt);
    };
    ensure(close["field"] == "close")?;
    let op = |node: &Value| Operator::from_type_id(node["type_id"].as_str()?);
    if let Some(std) = rest
        .iter()
        .find(|v| op(v) == Some(Operator::ExactRollingStd))
    {
        use crate::factor_build::bbands;
        let period = std["window"].as_u64().ok_or(Error::Corrupt)?;
        let scale = rest
            .iter()
            .find(|n| op(n) == Some(Operator::Scale))
            .map(|n| text(&n["factor"])?.parse().map_err(|_| Error::Corrupt))
            .transpose()?;
        let group = bbands::group(&["close".into()].into(), &bbands::parameters(period, scale))
            .map_err(|_| Error::Corrupt)?;
        for member in group.members() {
            if strategy::blend_nodes(member.expr())
                .map_err(|_| Error::Corrupt)?
                .as_array()
                .is_some_and(|v| v.as_slice() == nodes)
            {
                return Ok(member.expr().minimum_observations() as u64);
            }
        }
        return Err(Error::Corrupt);
    }
    // MACD 的三个 EMA 分别以收盘价、自身慢线种子及 DIF 为输入。
    // 周期只用于重建候选组。每个节点和边都必须与某个已认证的单一成员一致。
    if rest.len() > 2 {
        use crate::factor_build::{FactorParameter, macd};
        let mut parameters = std::collections::BTreeMap::new();
        for node in rest
            .iter()
            .filter(|n| op(n) == Some(Operator::ExponentialFilter))
        {
            let inputs = node["inputs"].as_array().ok_or(Error::Corrupt)?;
            let key = if inputs.first() != Some(&json!(0)) {
                "signal_period"
            } else if inputs.get(1) == inputs.first() {
                "slow_period"
            } else {
                "fast_period"
            };
            let period = FactorParameter::Integer(node["window"].as_u64().ok_or(Error::Corrupt)?);
            ensure(parameters.insert(key.to_owned(), period).is_none())?;
        }
        ensure(parameters.len() == 3)?;
        let group = macd::group(
            &std::collections::BTreeSet::from(["close".into()]),
            &parameters,
        )
        .map_err(|_| Error::Corrupt)?;
        for member in group.members() {
            let expr = member.expr();
            if strategy::blend_nodes(expr)
                .map_err(|_| Error::Corrupt)?
                .as_array()
                .is_some_and(|v| v.as_slice() == nodes)
            {
                return Ok(expr.minimum_observations() as u64);
            }
        }
        return Err(Error::Corrupt);
    }
    let window = match rest {
        [] => return Ok(1),
        [filter]
            if matches!(
                op(filter),
                Some(
                    Operator::RollingMean
                        | Operator::ExactRollingMean
                        | Operator::ExponentialFilter
                )
            ) =>
        {
            filter
        }
        [zero, roc]
            if zero["constant"] == "0" && op(roc) == Some(Operator::LaggedPercentChange) =>
        {
            roc
        }
        [input, sub]
            if op(sub) == Some(Operator::Subtract)
                && matches!(
                    op(input),
                    Some(Operator::RollingMean | Operator::ExactRollingMean | Operator::Delay)
                ) =>
        {
            input
        }
        _ => return Err(Error::Corrupt),
    };
    let period = window["window"]
        .as_u64()
        .and_then(|v| usize::try_from(v).ok())
        .filter(|p| *p <= onlyalpha_operators::algebra::MAX_WINDOW)
        .and_then(std::num::NonZeroUsize::new)
        .ok_or(Error::Corrupt)?;
    Ok(op(window)
        .ok_or(Error::Corrupt)?
        .spec()
        .minimum_observations(Some(period))
        .ok_or(Error::Corrupt)? as u64)
}

fn valid_average(nodes: &Value, period: u64, minute: bool) -> bool {
    use onlyalpha_operators::algebra::Operator;
    let Some([field, op]) = nodes.as_array().map(Vec::as_slice) else {
        return false;
    };
    field == &json!({"index":0,"field":"close"})
        && op["index"] == 1
        && op["window"] == period
        && match op["type_id"].as_str().and_then(Operator::from_type_id) {
            Some(Operator::RollingMean | Operator::ExactRollingMean) => op["inputs"] == json!([0]),
            Some(Operator::ExponentialFilter) if minute => op["inputs"] == json!([0, 0]),
            _ => false,
        }
}

fn validation(row: &OriginalPreparation, material: &Value, result: &Value) -> Result<Value> {
    preparation::verify_scope(row)?;
    let a = &row.accepted;
    let o = &row.outputs;
    let input = &a["input"];
    preparation::check_selection(input, &o["source"])?;
    exact_fields(
        material,
        &[
            "contract",
            "schema_version",
            "dataset",
            "input_fingerprint",
            "strategy",
            "release_manifest_fingerprint",
            "rule_validation",
            "execution_binding_fingerprint",
            "simulation_fingerprint",
            "market_fingerprint",
        ],
    )?;
    exact_fields(
        result,
        &[
            "schema_version",
            "contract",
            "observations",
            "minimum_observations",
            "complete_rows",
            "callback_count",
            "panel_sha256",
            "strategy_fingerprint",
            "checkpoint_split",
            "checkpoint_sha256",
            "values_and_callbacks_sha256",
        ],
    )?;
    let n = result["observations"].as_u64().ok_or(Error::Corrupt)?;
    let minima = &result["minimum_observations"];
    let fast = minima[0].as_u64().ok_or(Error::Corrupt)?;
    let minute = input["schema_version"] == 4;
    let entry = text(&material["strategy"]["native"]["entry_point"])?;
    let mean = strategy::is_average(entry);
    let weighted = strategy::is_blend(entry);
    let threshold = strategy::is_threshold(entry);
    let grouped = strategy::is_dual(entry) || strategy::is_conditional(entry);
    let slow = if grouped {
        ensure(
            minute
                && material["strategy"].get("blend").is_none()
                && matches!(
                    (entry, input["market"].as_str()),
                    (
                        strategy::SPOT_DUAL_ENTRY | strategy::SPOT_CONDITIONAL_ENTRY,
                        Some("BINANCE_SPOT")
                    ) | (
                        strategy::USDM_DUAL_ENTRY | strategy::USDM_CONDITIONAL_ENTRY,
                        Some("BINANCE_USDM")
                    )
                ),
        )?;
        factor_minimum(entry, &material["strategy"]["factors"], minima)?
    } else if weighted {
        ensure(minute)?;
        blend_minimum(
            &material["strategy"],
            &input["market"],
            &o["source"]["instrument_id"],
            minima,
        )?
    } else {
        ensure(material["strategy"].get("blend").is_none())?;
        minima[usize::from(mean)].as_u64().ok_or(Error::Corrupt)?
    };
    if threshold {
        ensure(
            minute
                && matches!(
                    (entry, input["market"].as_str()),
                    (strategy::SPOT_THRESHOLD_ENTRY, Some("BINANCE_SPOT"))
                        | (strategy::USDM_THRESHOLD_ENTRY, Some("BINANCE_USDM"))
                ),
        )?;
        let factors = &material["strategy"]["factors"];
        exact_fields(factors, &["signal"])?;
        let signal = &factors["signal"];
        let minimum = signal_minimum(signal["nodes"].as_array().ok_or(Error::Corrupt)?)?;
        ensure(
            minimum > 0 && minima == &json!([minimum]) && signal["minimum_observations"] == minimum,
        )?;
    }
    let dataset = &material["dataset"];
    let source = &o["source"];
    let build = &material["strategy"];
    let mut keys = vec![
        "contract",
        "schema_version",
        "selection",
        if source["kind"] == "RECORDED_RANGE" {
            "acquisition_ids"
        } else {
            "acquisition_id"
        },
        "catalog_fingerprint",
        "axis_fingerprint",
        "bar_count",
        "bars_fingerprint",
    ];
    if minute {
        keys.extend(["market", "profile", "source_rules"]);
        ensure(dataset["market"] == input["market"] && dataset["profile"] == input["profile"])?;
        if input["market"] == "BINANCE_USDM" {
            keys.push("reference_seals");
            crate::market_source::references::check_commitments(
                source,
                &dataset["reference_seals"],
                None,
            )?;
        }
    }
    exact_fields(dataset, &keys)?;
    if source["kind"] == "RECORDED_RANGE" {
        let ids = dataset["acquisition_ids"]
            .as_array()
            .ok_or(Error::Corrupt)?;
        ensure(ids.len() == crate::market_source::recorded_parts(source)?.len())?;
        for id in ids {
            text(id)?;
        }
    } else {
        text(&dataset["acquisition_id"])?;
    }
    for field in [
        "catalog_fingerprint",
        "axis_fingerprint",
        "bars_fingerprint",
    ] {
        pin(&dataset[field])?;
    }
    let rule = &material["rule_validation"];
    let mut expected = json!({
        "schema_version":1,"release_manifest_fingerprint":input["release_manifest_fingerprint"],
        "rule_binding":rule["rule_binding"],"instrument":source["instrument_id"],
        "period_minutes":1,"start_ns":source["start_ns"],"end_ns":source["end_ns"],
        "bar_count":n,"bars_sha256":dataset["bars_fingerprint"],"status":"PASSED","violation":null,
    });
    if minute {
        expected["market"] = input["market"].clone();
        expected["profile"] = input["profile"].clone();
        expected["model_sha256"] = json!(pin(&rule["model_sha256"])?);
    }
    expected["validation_fingerprint"] = digest(&expected)?.into();
    ensure(
        material["schema_version"] == 1
            && material["contract"] == "ONLYALPHA_MANUAL_INPUT_V1"
            && dataset["schema_version"] == 1
            && dataset["contract"]
                == if minute {
                    "ONLYALPHA_MANUAL_MINUTE_DATASET_V1"
                } else {
                    "ONLYALPHA_MANUAL_DATASET_V1"
                }
            && rule == &expected,
    )?;
    ensure(
        result["schema_version"] == 1
            && (if minute {
                result["contract"] == "ONLYALPHA_MINUTE_WINDOW_VALIDATION_V1" && n >= 3
            } else {
                result["contract"] == "ONLYALPHA_BACKTEST_WINDOW_VALIDATION_V1"
            })
            && (weighted
                || grouped
                || threshold
                || if mean {
                    (if entry == strategy::USDM_MEAN_ENTRY {
                        minute && input["market"] == "BINANCE_USDM"
                    } else {
                        !minute || input["market"] == "BINANCE_SPOT"
                    }) && minima == &json!([fast, slow])
                        && fast >= 2
                        && fast < slow
                        && (minute || slow <= 4)
                        && build["factors"].as_object().is_some_and(|v| v.len() == 2)
                        && valid_average(&build["factors"]["fast"]["nodes"], fast, minute)
                        && valid_average(&build["factors"]["slow"]["nodes"], slow, minute)
                } else {
                    minute
                        && minima == &json!([1])
                        && build["factors"]["close"].is_object()
                        && build["factors"].as_object().is_some_and(|m| m.len() == 1)
                })
            && n >= slow
            && (minute || n <= 1440)
            && result["complete_rows"] == n + 1 - slow
            && result["callback_count"] == n
            && result["checkpoint_split"] == n / 2
            && result["strategy_fingerprint"] == build["strategy_fingerprint"]
            && dataset["selection"] == *source
            && dataset["bar_count"] == n
            && source["end_ns"]
                .as_i64()
                .and_then(|end| end.checked_sub(source["start_ns"].as_i64()?))
                == Some(
                    i64::try_from(n)
                        .ok()
                        .and_then(|v| v.checked_mul(60_000_000_000))
                        .ok_or(Error::Corrupt)?,
                )
            && material["release_manifest_fingerprint"] == input["release_manifest_fingerprint"]
            && material["input_fingerprint"] == o["producer"]["input_fingerprint"],
    )?;
    for key in [
        "checkpoint_sha256",
        "values_and_callbacks_sha256",
        "panel_sha256",
        "strategy_fingerprint",
    ] {
        pin(&result[key])?;
    }
    for key in [
        "execution_binding_fingerprint",
        "simulation_fingerprint",
        "market_fingerprint",
    ] {
        pin(&material[key])?;
    }
    Ok(
        json!({"schema_version":1,"contract":"ONLYALPHA_MANUAL_VALIDATION_V1","namespace":a["semantic_store_id"],
        "preparation_command_id":row.id,"accepted_fingerprint":digest(a)?,"run_id":a["runtime_work_id"],
        "owner":a["owner"],"strategy_revision":input["origin"]["strategy_revision_fingerprint"],
        "runtime_work_binding":o["runtime_work_binding"],"generation":input["expected_active_generation"],
        "material":retained_material(material)?,"result":result,"result_fingerprint":digest(result)?}),
    )
}

fn producer(
    row: &OriginalPreparation,
    validation_fp: &str,
    result: &Value,
    exit: &Value,
) -> Result<Value> {
    exact_fields(
        exit,
        &[
            "pid",
            "exit_code",
            "signal",
            "elapsed_ms",
            "reaped",
            "content_sha256",
            "body_bytes",
        ],
    )?;
    let (encoded, sha) = canonical(result)?;
    let source = if row.accepted["input"]["schema_version"] == 4 {
        &row.outputs["source"]
    } else {
        &Value::Null
    };
    let limit = crate::worker::minute_time_limit(source);
    ensure(
        exit["reaped"] == true
            && exit["exit_code"] == 0
            && exit["signal"].is_null()
            && exit["pid"]
                .as_u64()
                .is_some_and(|pid| pid > 1 && pid <= u32::MAX as u64)
            && exit["elapsed_ms"]
                .as_u64()
                .is_some_and(|n| u128::from(n) <= limit.as_millis())
            && exit["content_sha256"] == sha
            && exit["body_bytes"] == encoded.len(),
    )?;
    let mut record = exit.clone();
    record["scope"] = row.outputs["producer"].clone();
    record["preparation_command_id"] = json!(row.id);
    record["validation_fingerprint"] = json!(validation_fp);
    record["contract"] = "ONLYALPHA_MANUAL_PRODUCER_V1".into();
    record["schema_version"] = 1.into();
    Ok(record)
}

fn freeze_record(row: &OriginalPreparation, source: &Value) -> Result<String> {
    digest(
        &json!({"schema_version":5,"contract":"ONLYALPHA_MANUAL_FREEZE_V5","origin_kind":"MANUAL_BACKTEST",
        "preparation_command_id":row.id,"source":source,"actor":row.accepted["owner"],"created_at":row.accepted["accepted_at"]}),
    )
}

fn intent(row: &OriginalPreparation, kind: &str, identity: &str) -> Result<String> {
    digest(
        &json!({"contract":"ONLYALPHA_MANUAL_OPERATION_V1","schema_version":1,"kind":kind,
        "namespace":row.accepted["semantic_store_id"],"owner":row.accepted["owner"],
        "preparation_command_id":row.id,"accepted_fingerprint":digest(&row.accepted)?,"identity":identity}),
    )
}

async fn operation(
    tx: &Transaction<'_>,
    row: &OriginalPreparation,
    key: &str,
    kind: &str,
    outcome: &str,
    identity: &str,
    write: bool,
) -> Result<String> {
    let id = command(&row.outputs["operations"][key])?;
    let at = text(&row.accepted["accepted_at"])?;
    let fp = intent(row, kind, identity)?;
    if write {
        insert_command(tx, &id, kind, &fp).await?;
        insert_receipt(tx, &id, kind, &fp, outcome, identity, at).await?;
    } else {
        tx.query_opt("SELECT 1 FROM public.product_command_admission a JOIN public.product_command_receipt r
            USING(command_id,command_kind,command_fingerprint) WHERE a.command_id=$1::text::uuid
            AND a.schema_version=1 AND r.schema_version=1 AND a.command_kind=$2 AND a.command_fingerprint=$3
            AND r.outcome_kind=$4 AND r.outcome_id=$5 AND r.accepted_at=$6::text::timestamptz",
            &[&id.as_str(),&kind,&fp,&outcome,&identity,&at]).await.map_err(db)?.ok_or(Error::MissingEvidence)?;
    }
    Ok(fp)
}

struct Frozen {
    definition: Value,
    source: Value,
    validation: String,
    relation: String,
    strategy: String,
}

impl Frozen {
    fn derive(
        row: &OriginalPreparation,
        strategy: &ManualStrategy,
        validation: &Value,
    ) -> Result<Self> {
        let definition = strategy.definition();
        let expected = digest(&definition)?;
        ensure(
            validation["material"]["strategy"] == strategy.evidence()
                && validation["result"]["strategy_fingerprint"] == expected,
        )?;
        let validation = digest(validation)?;
        let source = strategy.freeze(&validation)?;
        strategy.verify_freeze(&validation, &source)?;
        ensure(source["strategy_fingerprint"] == expected)?;
        Ok(Self {
            definition,
            relation: freeze_record(row, &source)?,
            source,
            validation,
            strategy: expected,
        })
    }

    async fn write(&self, tx: &Transaction<'_>, row: &OriginalPreparation) -> Result<bool> {
        let actor = text(&row.accepted["owner"])?;
        let ns = text(&row.accepted["semantic_store_id"])?;
        let at = text(&row.accepted["accepted_at"])?;
        let first=tx.execute("INSERT INTO public.strategy_catalog(strategy_fingerprint,semantic_namespace_id,schema_version,
            created_at,definition_payload,source_payload) VALUES ($1,$2::text::uuid,1,$3::text::timestamptz,$4,$5)
            ON CONFLICT(strategy_fingerprint) DO NOTHING",
            &[&self.strategy,&ns,&at,&body(&self.definition)?,&body(&self.source)?]).await.map_err(db)?==1;
        tx.query_opt("SELECT 1 FROM public.strategy_catalog WHERE strategy_fingerprint=$1 AND semantic_namespace_id=$2::text::uuid
            AND schema_version=1 AND definition_payload=$3 AND source_payload IS NOT NULL FOR UPDATE",
            &[&self.strategy,&ns,&body(&self.definition)?]).await.map_err(db)?.ok_or(Error::Conflict)?;
        let fp = operation(
            tx,
            row,
            "freeze_command_id",
            "FREEZE_STRATEGY",
            "STRATEGY",
            &self.strategy,
            true,
        )
        .await?;
        tx.execute("INSERT INTO public.strategy_freeze_record(freeze_record_fingerprint,strategy_fingerprint,actor,
            created_at,schema_version,origin_kind,preparation_command_id,strategy_validation_fingerprint)
            VALUES ($1,$2,$3,$4::text::timestamptz,5,'MANUAL_BACKTEST',$5::text::uuid,$6)",
            &[&self.relation,&self.strategy,&actor,&at,&row.id,&self.validation]).await.map_err(db)?;
        tx.execute("INSERT INTO public.strategy_freeze_command_admission(command_id,command_fingerprint,actor,state,
            strategy_fingerprint,freeze_relation_fingerprint,prepared_at,published_at,completed_at,schema_version,
            origin_kind,preparation_command_id,strategy_validation_fingerprint)
            VALUES ($1::text::uuid,$2,$3,'COMPLETED',$4,$5,$6::text::timestamptz,$6::text::timestamptz,
                $6::text::timestamptz,2,'MANUAL_BACKTEST',$7::text::uuid,$8)",
            &[&text(&row.outputs["operations"]["freeze_command_id"])?,&fp,&actor,&self.strategy,&self.relation,&at,
              &row.id,&self.validation]).await.map_err(db)?;
        Ok(first)
    }
}

/// Only this producer may turn a completed validation and an exact manual
/// freeze into a measured value. Missing evidence never produces a decision.
fn evaluate(row: &OriginalPreparation, frozen: &Frozen, policy: &Value) -> Result<Value> {
    NoveltyAuthority::verify_manual_policy_record(policy)?;
    let mut results = policy["criteria"].clone();
    results[0]["value"] = "1".into();
    results[0]["result"] = "PASS".into();
    Ok(
        json!({"schema_version":1,"contract":"ONLYALPHA_MANUAL_QUALIFICATION_V1","namespace":row.accepted["semantic_store_id"],
        "gate":REASON,"policy_fingerprint":policy["policy_fingerprint"],"strategy_fingerprint":frozen.strategy,
        "evidence":[{"kind":"STRATEGY_VALIDATION","preparation_command_id":row.id,"freeze_record_fingerprint":frozen.relation,
            "validation_fingerprint":frozen.validation}],"criteria":results,"result":"APPROVED"}),
    )
}

fn promotion(row: &OriginalPreparation, frozen: &Frozen, decision: &str) -> Result<String> {
    digest(
        &json!({"schema_version":3,"contract":"ONLYALPHA_MANUAL_PROMOTION_V3","strategy_fingerprint":frozen.strategy,
        "from_stage":"FROZEN","to_stage":"BACKTEST","decision":"APPROVED","reason":REASON,
        "actor":row.accepted["owner"],"recorded_at":row.accepted["accepted_at"],"previous_record_fingerprint":null,
        "evidence_fingerprints":[frozen.validation,decision],"qualification_decision_fingerprint":decision,
        "origin":{"kind":"MANUAL_BACKTEST","strategy_validation_fingerprint":frozen.validation}}),
    )
}

async fn grant(
    tx: &Transaction<'_>,
    row: &OriginalPreparation,
    frozen: &Frozen,
    policy: &Value,
) -> Result<()> {
    let at = text(&row.accepted["accepted_at"])?;
    let decision = evaluate(row, frozen, policy)?;
    let fp = digest(&decision)?;
    let cmd = operation(
        tx,
        row,
        "qualification_command_id",
        "EVALUATE_QUALIFICATION",
        "QUALIFICATION_DECISION",
        &fp,
        true,
    )
    .await?;
    tx.execute("INSERT INTO public.qualification_command_admission(command_id,command_fingerprint,subject_strategy_fingerprint,
        policy_id,policy_version,evidence_payload,state,decision_fingerprint,prepared_at,completed_at,schema_version,
        preparation_command_id,freeze_record_fingerprint,decision_payload,policy_payload,policy_fingerprint)
        VALUES ($1::text::uuid,$2,$3,'manual-backtest','1',$4::text::jsonb,'COMPLETED',$5,
        $6::text::timestamptz,$6::text::timestamptz,2,$7::text::uuid,$8,$9,$10,$11)",
        &[&text(&row.outputs["operations"]["qualification_command_id"])?,&cmd,&frozen.strategy,&body(&decision["evidence"])?,
          &fp,&at,&row.id,&frozen.relation,&body(&decision)?,&body(policy)?,&pin(&policy["policy_fingerprint"])?]).await.map_err(db)?;
    let promoted = promotion(row, frozen, &fp)?;
    operation(
        tx,
        row,
        "promotion_command_id",
        "PROMOTE_STRATEGY",
        "STRATEGY_PROMOTION",
        &promoted,
        true,
    )
    .await?;
    tx.execute("INSERT INTO public.strategy_promotion_record(promotion_record_fingerprint,strategy_fingerprint,from_stage,to_stage,
        evidence_fingerprints,decision,reason,actor,recorded_at,schema_version,qualification_decision_fingerprint,origin)
        VALUES ($1,$2,'FROZEN','BACKTEST',ARRAY[$3::text,$4::text],'APPROVED',$5,$6,$7::text::timestamptz,3,$4,
            jsonb_build_object('kind','MANUAL_BACKTEST','strategy_validation_fingerprint',$3))",
        &[&promoted,&frozen.strategy,&frozen.validation,&fp,&REASON,&text(&row.accepted["owner"])?,&at]).await.map_err(db)?;
    Ok(())
}

fn ready(row: &OriginalPreparation, frozen: &Frozen, grant: &Value) -> Result<Value> {
    let o = &row.outputs;
    let mut outputs = json!({"source":o["source"],"runtime_work_binding":o["runtime_work_binding"],
        "producer":o["producer"],"operations":o["operations"],"strategy_fingerprint":frozen.strategy,
        "validation_fingerprint":frozen.validation,"freeze_record_fingerprint":frozen.relation,
        "grant_preparation_command_id":grant["preparation_command_id"],"qualification_command_id":grant["command_id"],
        "qualification_decision_fingerprint":grant["decision_fingerprint"],"promotion_fingerprint":grant["promotion_fingerprint"]});
    outputs["preparation_fingerprint"]=digest(&json!({"schema_version":1,"contract":"ONLYALPHA_MANUAL_READY_V1",
        "accepted_fingerprint":digest(&row.accepted)?,"preparation_command_id":row.id,"run_id":row.accepted["runtime_work_id"],
        "command_id":row.accepted["input"]["backtest_command_id"],"outputs":outputs}))?.into();
    Ok(outputs)
}

pub(super) async fn publish(
    tx: &Transaction<'_>,
    row: &mut OriginalPreparation,
    strategy: &ManualStrategy,
    material: &Value,
    result: &Value,
    exit: &Value,
    policy: &Value,
) -> Result<()> {
    let record = validation(row, material, result)?;
    let frozen = Frozen::derive(row, strategy, &record)?;
    let producer = producer(row, &frozen.validation, result, exit)?;
    let origin = &row.accepted["input"]["origin"];
    tx.execute("INSERT INTO public.strategy_validation_publication(preparation_command_id,validation_fingerprint,
        accepted_fingerprint,private_strategy_id,private_strategy_revision_fingerprint,recorded_at,
        validation_version,validation_payload,producer_payload)
        VALUES ($1::text::uuid,$2,$3,$4,$5,$6::text::timestamptz,1,$7,$8)",
        &[&row.id,&frozen.validation,&digest(&row.accepted)?,&text(&origin["strategy_id"])?,
          &pin(&origin["strategy_revision_fingerprint"])?,&text(&row.accepted["accepted_at"])?,&body(&record)?,&body(&producer)?])
        .await.map_err(db)?;
    let first = frozen.write(tx, row).await?;
    if first {
        grant(tx, row, &frozen, policy).await?;
    }
    let grant = grant_identity(tx, &frozen.strategy).await?;
    if first != (grant["preparation_command_id"] == row.id) {
        return Err(Error::Conflict);
    }
    let outputs = ready(row, &frozen, &grant)?;
    preparation::transition(tx, row, "READY", "INPUT_READY", outputs).await?;
    verify_ready(tx, row, policy).await?;
    Ok(())
}

async fn grant_identity(tx: &Transaction<'_>, strategy: &str) -> Result<Value> {
    let rows=tx.query("SELECT p.promotion_record_fingerprint,q.command_id::text,q.decision_fingerprint,
        q.preparation_command_id::text,q.freeze_record_fingerprint,q.policy_fingerprint
        FROM public.strategy_promotion_record p LEFT JOIN public.qualification_command_admission q
        ON q.decision_fingerprint=p.qualification_decision_fingerprint AND q.subject_strategy_fingerprint=p.strategy_fingerprint
        AND q.schema_version=2 AND q.state='COMPLETED' WHERE p.strategy_fingerprint=$1 LIMIT 2",&[&strategy]).await.map_err(db)?;
    let [r] = rows.as_slice() else {
        return Err(Error::MissingEvidence);
    };
    let field = |i: usize| r.try_get::<_, &str>(i).map_err(|_| Error::MissingEvidence);
    Ok(
        json!({"promotion_fingerprint":field(0)?,"schema_version":2,"command_id":field(1)?,
        "decision_fingerprint":field(2)?,"preparation_command_id":field(3)?,"freeze_record_fingerprint":field(4)?,
        "policy_fingerprint":field(5)?}),
    )
}

async fn read_frozen(
    tx: &Transaction<'_>,
    row: &OriginalPreparation,
    first: bool,
) -> Result<(Frozen, Value)> {
    let a = &row.accepted;
    let o = &row.outputs;
    let origin = &a["input"]["origin"];
    let subject = AuthenticatedSubject::from_authenticated_identity(text(&a["owner"])?)?;
    let stored=tx.query_opt("SELECT validation_payload,producer_payload FROM public.strategy_validation_publication
        WHERE preparation_command_id=$1::text::uuid AND validation_version=1 AND validation_fingerprint=$2
        AND accepted_fingerprint=$3 AND private_strategy_id=$4 AND private_strategy_revision_fingerprint=$5
        AND recorded_at=$6::text::timestamptz",
        &[&row.id,&pin(&o["validation_fingerprint"])?,&digest(a)?,&text(&origin["strategy_id"])?,
        &pin(&origin["strategy_revision_fingerprint"])?,&text(&a["accepted_at"])?]).await.map_err(db)?.ok_or(Error::MissingEvidence)?;
    let record = parse(stored.try_get(0).map_err(|_| Error::Corrupt)?)?;
    let process = parse(stored.try_get(1).map_err(|_| Error::Corrupt)?)?;
    if o.get("cancel_request").is_some() {
        confirm::verify_cancel(tx, row).await?;
        ensure(o["cancellation"]["exit"] == process)?;
    }
    let mut exit = process.clone();
    for field in [
        "scope",
        "contract",
        "schema_version",
        "preparation_command_id",
        "validation_fingerprint",
    ] {
        exit.as_object_mut().ok_or(Error::Corrupt)?.remove(field);
    }
    let full = reopen_material(tx, row, &record["material"]).await?;
    let valid = validation(row, &full, &record["result"])?;
    ensure(
        record == valid
            && process
                == producer(
                    row,
                    pin(&o["validation_fingerprint"])?,
                    &record["result"],
                    &exit,
                )?,
    )?;
    let (installed, release) =
        RuntimeGenerations::open(&semantic_root()?, text(&a["semantic_store_id"])?)?
            .historical_callback(tx, a, &o["runtime_work_binding"])
            .await?;
    let material = &valid["material"];
    ensure(
        material["simulation_fingerprint"] == release["simulation_sha256"]
            && material["market_fingerprint"] == release["execution_market_sha256"]
            && release["profile"] == a["input"]["profile"],
    )?;
    let strategy =
        strategy::historical_strategy(tx, &subject, origin, &installed, &material["strategy"])
            .await?;
    let rule = &material["rule_validation"];
    if a["input"]["schema_version"] == 4 {
        let (start, end) = preparation::sample_window(&o["source"])?;
        let model = crate::worker::minute::calculation::run_model(
            text(&release["profile"])?,
            &material["dataset"]["source_rules"],
            &strategy.definition(),
            a["input"].get("initial_cash"),
            start,
            end,
        )
        .map_err(|_| Error::Corrupt)?;
        ensure(
            release["market"] == a["input"]["market"]
                && rule["model_sha256"] == digest(&model)?
                && rule["rule_binding"]
                    == crate::runtime_generation::minute_rule_binding(
                        &release["market_rule"],
                        &model,
                        start,
                        end,
                    )?,
        )?;
    } else {
        ensure(rule["rule_binding"] == release["market_rule"])?;
    }
    let frozen = Frozen::derive(row, &strategy, &valid)?;
    ensure(
        frozen.relation == o["freeze_record_fingerprint"]
            && frozen.strategy == o["strategy_fingerprint"]
            && frozen.validation == o["validation_fingerprint"],
    )?;
    let fp = operation(
        tx,
        row,
        "freeze_command_id",
        "FREEZE_STRATEGY",
        "STRATEGY",
        &frozen.strategy,
        false,
    )
    .await?;
    let catalog=tx.query_opt("SELECT s.source_payload FROM public.strategy_freeze_record f
        JOIN public.strategy_catalog s USING(strategy_fingerprint)
        JOIN public.strategy_freeze_command_admission c ON c.freeze_relation_fingerprint=f.freeze_record_fingerprint
        WHERE f.preparation_command_id=$1::text::uuid AND f.strategy_validation_fingerprint=$2
          AND f.strategy_fingerprint=$3 AND f.freeze_record_fingerprint=$4 AND f.actor=$5 AND f.comment IS NULL
          AND f.created_at=$6::text::timestamptz AND f.schema_version=5 AND f.origin_kind='MANUAL_BACKTEST'
          AND c.preparation_command_id=f.preparation_command_id AND c.strategy_validation_fingerprint=f.strategy_validation_fingerprint
          AND c.strategy_fingerprint=f.strategy_fingerprint AND c.actor=f.actor AND c.comment IS NULL AND c.state='COMPLETED'
          AND c.prepared_at=f.created_at AND c.published_at=f.created_at AND c.completed_at=f.created_at
          AND c.schema_version=2 AND c.origin_kind=f.origin_kind AND c.command_id=$7::text::uuid AND c.command_fingerprint=$8
          AND s.semantic_namespace_id=$9::text::uuid AND s.schema_version=1 AND s.definition_payload=$10
          AND (NOT $11::boolean OR s.created_at=f.created_at)",
        &[&row.id,&frozen.validation,&frozen.strategy,&frozen.relation,&subject.id(),&text(&a["accepted_at"])?,
           &text(&o["operations"]["freeze_command_id"])?,&fp,&text(&a["semantic_store_id"])?,&body(&frozen.definition)?,&first])
        .await.map_err(db)?.ok_or(Error::MissingEvidence)?;
    let original = parse(catalog.try_get(0).map_err(|_| Error::MissingEvidence)?)?;
    if first {
        strategy.verify_freeze(&frozen.validation, &original)?;
    }
    Ok((frozen, record))
}

async fn read_grant(
    tx: &Transaction<'_>,
    ns: &str,
    grant: &Value,
    policy: &Value,
) -> Result<(OriginalPreparation, Frozen, Value)> {
    let q=tx.query_opt("SELECT decision_payload,command_fingerprint,subject_strategy_fingerprint,
        to_char(completed_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')
        FROM public.qualification_command_admission WHERE command_id=$1::text::uuid
        AND state='COMPLETED' AND schema_version=2 AND prepared_at=completed_at AND policy_payload=$2
        AND policy_id='manual-backtest' AND policy_version='1' AND policy_fingerprint=$3
        AND preparation_command_id=$4::text::uuid AND decision_fingerprint=$5 AND freeze_record_fingerprint=$6
        AND decision_payload::jsonb->'evidence'=evidence_payload",
        &[&text(&grant["command_id"])?,&body(policy)?,&pin(&grant["policy_fingerprint"])?,
        &text(&grant["preparation_command_id"])?,&pin(&grant["decision_fingerprint"])?,&pin(&grant["freeze_record_fingerprint"])?])
        .await.map_err(db)?.ok_or(Error::MissingEvidence)?;
    let decision = parse(q.try_get(0).map_err(|_| Error::Corrupt)?)?;
    let p=tx.query_opt("SELECT owner,accepted_payload::jsonb->'input'->>'backtest_command_id' FROM public.research_preparation
        WHERE command_id=$1::text::uuid AND preparation_kind='BACKTEST_PREPARATION'",
        &[&text(&grant["preparation_command_id"])?]).await.map_err(db)?.ok_or(Error::MissingEvidence)?;
    let owner = AuthenticatedSubject::from_authenticated_identity(p.get(0))?;
    let future = CommandId::parse(p.try_get(1).map_err(|_| Error::Corrupt)?)?;
    let row = read_preparation_record(tx, &owner, ns, &future, KIND).await?;
    ensure(
        row.id == grant["preparation_command_id"]
            && row.outputs["operations"]["qualification_command_id"] == grant["command_id"]
            && row.outputs["freeze_record_fingerprint"] == grant["freeze_record_fingerprint"],
    )?;
    let (frozen, record) = read_frozen(tx, &row, true).await?;
    let decision_fp = digest(&decision)?;
    let fp = operation(
        tx,
        &row,
        "qualification_command_id",
        "EVALUATE_QUALIFICATION",
        "QUALIFICATION_DECISION",
        &decision_fp,
        false,
    )
    .await?;
    let at = text(&row.accepted["accepted_at"])?;
    ensure(
        decision == evaluate(&row, &frozen, policy)?
            && grant["decision_fingerprint"] == decision_fp
            && fp == q.get::<_, &str>(1)
            && frozen.strategy == q.get::<_, &str>(2)
            && at == q.get::<_, &str>(3),
    )?;
    let promoted = promotion(&row, &frozen, &decision_fp)?;
    ensure(promoted == grant["promotion_fingerprint"])?;
    operation(
        tx,
        &row,
        "promotion_command_id",
        "PROMOTE_STRATEGY",
        "STRATEGY_PROMOTION",
        &promoted,
        false,
    )
    .await?;
    tx.query_opt("SELECT 1 FROM public.strategy_promotion_record WHERE promotion_record_fingerprint=$1
        AND strategy_fingerprint=$2 AND from_stage='FROZEN' AND to_stage='BACKTEST' AND decision='APPROVED'
        AND previous_record_fingerprint IS NULL AND evidence_fingerprints=ARRAY[$3::text,$4::text]
        AND qualification_decision_fingerprint=$4 AND actor=$5 AND recorded_at=$6::text::timestamptz
        AND reason=$7 AND schema_version=3 AND origin=jsonb_build_object('kind','MANUAL_BACKTEST','strategy_validation_fingerprint',$3)",
        &[&promoted,&frozen.strategy,&frozen.validation,&decision_fp,&owner.id(),&at,&REASON]).await.map_err(db)?.ok_or(Error::MissingEvidence)?;
    check_ready(&row, &frozen, grant)?;
    Ok((row, frozen, record))
}

fn check_ready(row: &OriginalPreparation, frozen: &Frozen, grant: &Value) -> Result<()> {
    let mut expected = ready(row, frozen, grant)?;
    let o = &row.outputs;
    let confirmed = o.get("confirmation").is_some();
    let cancelled = o.get("cancel_request").is_some();
    ensure(
        match (row.state.as_str(), row.phase.as_str(), row.revision) {
            ("READY", "INPUT_READY", 4) => !confirmed && !cancelled,
            ("READY", "CONFIRMED", 6) => confirmed && !cancelled,
            ("CANCELLED", "CANCELLATION", 5) => cancelled && !confirmed,
            _ => false,
        },
    )?;
    if confirmed {
        expected["confirmation"] = confirm::expected_confirmation(row)?;
    }
    if cancelled {
        expected["cancel_request"] = o["cancel_request"].clone();
        expected["cancellation"] = o["cancellation"].clone();
    }
    ensure(*o == expected)
}

pub(super) async fn verify_ready(
    tx: &Transaction<'_>,
    row: &OriginalPreparation,
    policy: &Value,
) -> Result<Value> {
    let ns = text(&row.accepted["semantic_store_id"])?;
    let grant = grant_identity(tx, pin(&row.outputs["strategy_fingerprint"])?).await?;
    let (first, original, record) = read_grant(tx, ns, &grant, policy).await?;
    if first.id == row.id {
        ensure(row.outputs == first.outputs && row.accepted == first.accepted)?;
        check_ready(row, &original, &grant)?;
        return Ok(record);
    }
    let (current, record) = read_frozen(tx, row, false).await?;
    ensure(
        first.accepted["owner"] == row.accepted["owner"]
            && current.definition == original.definition,
    )?;
    check_ready(row, &current, &grant)?;
    Ok(record)
}

pub(crate) async fn verify_manual_decision(
    tx: &Transaction<'_>,
    namespace: &str,
    source: &Value,
    policy: &Value,
) -> Result<()> {
    let row=tx.query_opt("SELECT subject_strategy_fingerprint FROM public.qualification_command_admission WHERE command_id=$1::text::uuid
        AND schema_version=2 AND state='COMPLETED'",&[&command(&source["command_id"])?.as_str()])
        .await.map_err(db)?.ok_or(Error::MissingEvidence)?;
    let grant = grant_identity(tx, row.get(0)).await?;
    let mut expected = grant.clone();
    expected
        .as_object_mut()
        .ok_or(Error::Corrupt)?
        .remove("promotion_fingerprint");
    ensure(expected == *source)?;
    read_grant(tx, namespace, &grant, policy).await?;
    Ok(())
}

#[cfg(test)]
mod range_tests {
    use super::*;
    #[test]
    fn condition_minimum_requires_each_original_offset_and_length() {
        let mut proofs = json!({
            "price":{"nodes":[{"index":0,"field":"close"}],"minimum_observations":1,"uses_previous":true},
            "slow":{"nodes":[{"index":0,"field":"close"},{"index":1,"inputs":[0],"type_id":onlyalpha_operators::algebra::Operator::RollingMean.type_id(),"window":20}],"minimum_observations":20,"uses_previous":false}
        });
        let read = |p: &Value| factor_minimum(strategy::SPOT_CONDITIONAL_ENTRY, p, &json!([1, 20]));
        assert_eq!(read(&proofs).unwrap(), 20);
        proofs["slow"]["uses_previous"] = json!(true);
        assert_eq!(read(&proofs).unwrap(), 21);
        proofs["price"]
            .as_object_mut()
            .unwrap()
            .remove("uses_previous");
        assert!(read(&proofs).is_err());
    }
    #[test]
    fn channel_graphs_reopen_high_low_and_reject_changed_columns() {
        use crate::factor_build::DeclaredAsset;
        for (file, source) in crate::factor_build::donchian::MEMBERS {
            let (asset, _) =
                DeclaredAsset::read(file.strip_suffix(".json").unwrap(), source).unwrap();
            let bound = asset
                .bound(&["high".into(), "low".into()].into(), &Default::default())
                .unwrap();
            let mut graph = strategy::blend_nodes(bound.expr()).unwrap();
            assert_eq!(signal_minimum(graph.as_array().unwrap()).unwrap(), 20);
            graph[0]["field"] = json!("open");
            assert!(signal_minimum(graph.as_array().unwrap()).is_err());
        }
    }
    #[test]
    fn bands_graphs_keep_period_multiplier_and_edges() {
        use crate::factor_build::bbands;
        let nodes = |factor: &str| {
            let group = bbands::group(
                &["close".into()].into(),
                &bbands::parameters(7, Some(factor.parse().unwrap())),
            )
            .unwrap();
            let upper = group
                .members()
                .iter()
                .find(|v| v.name() == "bbands_upper")
                .unwrap();
            strategy::blend_nodes(upper.expr()).unwrap()
        };
        let mut record = nodes("2.25");
        assert_ne!(record, nodes("2.5"));
        let graph = record.as_array_mut().unwrap();
        assert_eq!(signal_minimum(graph).unwrap(), 7);
        let scale = graph
            .iter_mut()
            .find(|n| n.get("factor").is_some())
            .unwrap();
        scale.as_object_mut().unwrap().remove("factor");
        assert!(signal_minimum(graph).is_err());
    }

    #[test]
    fn macd_graphs_reopen_original_periods_and_reject_changed_inputs() {
        use crate::factor_build::{FactorParameter, macd};
        for (fast, slow, signal) in [(12, 26, 9), (3, 7, 4)] {
            let params = [
                ("fast_period", fast),
                ("slow_period", slow),
                ("signal_period", signal),
            ]
            .map(|(k, n)| (k.to_owned(), FactorParameter::Integer(n)))
            .into();
            let group = macd::group(&["close".into()].into(), &params).unwrap();
            for member in group.members() {
                let mut record = strategy::blend_nodes(member.expr()).unwrap();
                let nodes = record.as_array_mut().unwrap();
                let expected = slow + signal - 1 + u64::from(member.name().ends_with("_cross"));
                assert_eq!(
                    signal_minimum(nodes).unwrap(),
                    expected,
                    "{}",
                    member.name()
                );
                nodes.last_mut().unwrap()["inputs"][0] = json!(999);
                assert!(signal_minimum(nodes).is_err());
            }
        }
    }

    #[test]
    fn bar_graphs_bind_fields_edges_and_minimum() {
        for ((name, source), minimum) in crate::factor_build::BAR_ASSETS
            .into_iter()
            .chain(crate::factor_build::VOLUME_ASSETS)
            .zip([1, 2, 14, 15, 1, 1])
        {
            let asset = onlyalpha_calculation::factor_expr::FactorAsset::from_json(
                &format!("{name}.json"),
                source,
            )
            .unwrap();
            let bound = crate::factor_build::bind_parameterized(
                &asset,
                &crate::factor_confirmation::publication_fields(),
                &Default::default(),
            )
            .unwrap();
            let mut proof = strategy::blend_nodes(bound.expr()).unwrap();
            let nodes = proof.as_array_mut().unwrap();
            assert_eq!(signal_minimum(nodes).unwrap(), minimum);
            let last = nodes.last_mut().unwrap();
            last["inputs"] = json!([]);
            assert!(signal_minimum(nodes).is_err());
        }
    }

    #[test]
    fn price_graphs_keep_period_and_minimum_separate() {
        use crate::factor_build::{FactorParameter, PRICE_ASSETS};
        use onlyalpha_calculation::factor_expr::FactorAsset;
        use std::collections::{BTreeMap, BTreeSet};
        let fields = BTreeSet::from(["close".to_string()]);
        let params = BTreeMap::from([("period".into(), FactorParameter::Integer(5))]);
        for (name, source, lag) in PRICE_ASSETS {
            let asset = FactorAsset::from_json(&format!("{name}.json"), source).unwrap();
            let bound = crate::factor_build::bind_parameterized(&asset, &fields, &params).unwrap();
            let mut proof = strategy::blend_nodes(bound.expr()).unwrap();
            let nodes = proof.as_array_mut().unwrap();
            assert_eq!(signal_minimum(nodes).unwrap(), 5 + lag, "{name}");
            let window = if name == "roc" { 2 } else { 1 };
            assert_eq!(nodes[window]["window"], 5);
            nodes[window]["window"] = json!(0);
            assert!(signal_minimum(nodes).is_err());
        }
    }

    #[test]
    fn blend_windows_bind_market_alias_order_and_longest_warmup() {
        let build = json!({"native":{"entry_point":strategy::SPOT_BLEND_ENTRY},
        "blend":{"blend_id":"private.blend.test","blend_revision_fingerprint":"d".repeat(64),
            "configuration_fingerprint":"e".repeat(64),"market":"SPOT","instrument_id":"BTCUSDT.BINANCE"},
        "factors":{"price":{"nodes":[{"field":"close"}],"minimum_observations":1},
            "average":{"nodes":[{"field":"close"},{"type_id":onlyalpha_operators::algebra::Operator::RollingMean.type_id(),"window":20}],"minimum_observations":20}}});
        let check = |b: &Value, m: Value| {
            blend_minimum(b, &json!("BINANCE_SPOT"), &json!("BTCUSDT.BINANCE"), &m)
        };
        assert_eq!(check(&build, json!([20, 1])).unwrap(), 20);
        for m in [json!([1, 20]), json!([20]), json!([20, 1, 1])] {
            assert!(check(&build, m).is_err());
        }
        let mut wrong = build.clone();
        wrong["native"]["entry_point"] = json!(strategy::USDM_BLEND_ENTRY);
        assert!(check(&wrong, json!([20, 1])).is_err());
        let mut wrong = build.clone();
        wrong["factors"]["average"]["nodes"][1]["window"] = json!(10);
        assert!(check(&wrong, json!([20, 1])).is_err());
        let mut wrong = build;
        wrong["blend"]["instrument_id"] = json!("ETHUSDT.BINANCE");
        assert!(check(&wrong, json!([20, 1])).is_err());
    }

    #[test]
    fn range_validation_uses_exact_frozen_originals_beyond_256_kib() {
        let mut parts = Vec::new();
        let mut ids = Vec::new();
        let mut days = Vec::new();
        for i in 0..731i64 {
            let start = 1_704_067_200_000_000_000 + i * 86_400_000_000_000;
            parts.push(json!({"integration_id":"09b1ee1d-1658-4f5d-ac7a-480cbed610f6",
                "integration_revision_fingerprint":"a".repeat(64),"market_data_revision_fingerprint":format!("{i:064x}"),
                "start_ns":start,"end_ns":start+86_400_000_000_000i64}));
            ids.push(json!(format!("acquisition:{i:064x}")));
            days.push(json!({"MARK":i,"INDEX":i,"FUNDING":i}));
        }
        let source = json!({"kind":"RECORDED_RANGE","parts":parts});
        let mut original = json!({"dataset":{"selection":source,"acquisition_ids":ids,"bar_count":1052640},"strategy":{"id":"demo"}});
        assert!(body(&original).is_err());
        let retained = retained_material(&original).unwrap();
        assert!(body(&retained).unwrap().len() < 1024);
        assert_eq!(
            expand_material(&retained, &source, ids.clone(), None).unwrap(),
            original
        );
        let mut changed = source.clone();
        changed["parts"].as_array_mut().unwrap().swap(127, 128);
        assert!(expand_material(&retained, &changed, ids.clone(), None).is_err());
        let mut replaced = ids.clone();
        replaced[730] = ids[0].clone();
        assert!(expand_material(&retained, &source, replaced, None).is_err());
        original["dataset"]["reference_seals"] = json!(days);
        let held = retained_material(&original).unwrap();
        assert_eq!(
            expand_material(&held, &source, ids.clone(), Some(days.clone())).unwrap(),
            original
        );
        days[128]["INDEX"] = json!(0);
        assert!(expand_material(&held, &source, ids, Some(days)).is_err());
    }
}
