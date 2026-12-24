//! 科学身份仅覆盖可比较的计划、轴和数值。宿主运行信息留在发布证据中。
use super::*;

pub(super) fn plan(binding: &Value) -> Result<String> {
    let [factor] = array(&binding["factor_bindings"])? else {
        return Err(Error::Integrity);
    };
    let [target] = array(&binding["target_expressions"])? else {
        return Err(Error::Integrity);
    };
    let market = &binding["market"];
    for id in [
        &factor["parameters"],
        &factor["expression_fingerprint"],
        &target["fingerprint"],
        &market["dataset_snapshot"],
        &market["axis"],
        &binding["execution_configuration"],
    ] {
        ensure(pin(text(id)?))?;
    }
    ensure(factor["numeric_policy"] == onlyalpha_operators::registry::NUMERIC_POLICY)?;
    Ok(hash(&json!([
        "ONLYALPHA_FACTOR_RESEARCH_SCIENTIFIC_PLAN_V1",
        market["dataset_snapshot"],
        market["axis"],
        market["rows"],
        market["warmup_rows"],
        market["sample_rows"],
        text(&factor["expression"])?,
        factor["expression_fingerprint"],
        factor["parameters"],
        factor["numeric_policy"],
        text(&target["canonical"])?,
        target["fingerprint"],
        target["horizon_bars"],
        binding["execution_configuration"]
    ])))
}

pub(super) fn inspect(
    binding: &Value,
    members: &[Member],
    proof: &Value,
    axis: &Value,
) -> Result<String> {
    let scientific_plan = plan(binding)?;
    let market = &binding["market"];
    let revision = admission::research_source_revision(&market["manifest"], &market["lineage"])
        .map_err(|_| Error::Integrity)?;
    if market["source_revision"] != revision {
        return Err(Error::Integrity);
    }
    let desc = &binding["result_plan"]["members"];
    let factor = &binding["factor_bindings"][0];
    let target = &binding["target_expressions"][0];
    let study = &proof["study"];
    let samples = &study["samples"];
    let study_hash = hash(study);
    let axis_hash = hash(axis);
    let values = parse(content(members, "calculation_values")?)?;
    let statistics = parse(content(members, "statistics")?)?;
    let report = parse(content(members, "research_report")?)?;
    let rows = array(&values)?;
    let points = array(axis)?;
    let warmup = market["warmup_rows"].as_u64().ok_or(Error::Integrity)?;
    ensure(
        !points.is_empty()
            && points.len() == rows.len()
            && market["rows"] == rows.len()
            && (rows.len() as u64)
                .checked_sub(warmup)
                .is_some_and(|n| n > 0 && market["sample_rows"] == n)
            && desc[0]["rows"] == rows.len()
            && desc[0]["axis"] == axis_hash
            && market["axis"] == axis_hash
            && desc[3]["rows"] == 2
            && desc[3]["axis"] == hash(samples)
            && binding["execution_configuration"] == study_hash
            && study["horizon_bars"] == target["horizon_bars"]
            && proof["feature_expression"] == factor["expression_fingerprint"]
            && proof["target_expression"] == target["fingerprint"]
            && proof["factor_revision"] == factor["revision"]
            && proof["snapshot"] == market["dataset_snapshot"]
            && market["instruments"] == json!([proof["instrument"]])
            && proof["warmup"] == warmup
            && pin(text(&proof["panel"])?)
            && pin(text(&proof["factor_revision"])?),
    )?;
    let mut previous = None;
    for (point, row) in points.iter().zip(rows) {
        let [instrument, start, end, event, revision] = array(point)? else {
            return Err(Error::Integrity);
        };
        let (start, end) = (
            start.as_i64().ok_or(Error::Integrity)?,
            end.as_i64().ok_or(Error::Integrity)?,
        );
        ensure(
            instrument == &proof["instrument"]
                && start < end
                && previous.is_none_or(|t| t < end)
                && event.is_i64()
                && revision.is_u64()
                && row["timestamp_ns"] == end
                && row.as_object().is_some_and(|o| o.len() == 3),
        )?;
        previous = Some(end);
    }
    let stats = array(&statistics)?;
    let [dev, oos] = array(samples)? else {
        return Err(Error::Integrity);
    };
    let registered = admission::study_for(&json!({
        "observations_start_ns":dev["start_ns"],"observations_end_ns":oos["end_ns"],
        "forecast_bars":target["horizon_bars"],"sampling":{
            "expected_block_length":study["expected_block_length"],"replicates":study["replicates"],
            "confidence_bps":study["confidence_bps"],"seed":study["seed"]
        }
    }))
    .map_err(|_| Error::Integrity)?;
    registered
        .verify_statistics(proof, rows, stats)
        .map_err(|_| Error::Integrity)?;
    for role in ["feature", "target"] {
        let series: Vec<_> = rows
            .iter()
            .map(|v| json!([v["timestamp_ns"], v[role]]))
            .collect();
        let expr = &proof[format!("{role}_expression")];
        ensure(
            proof[format!("{role}_result")]
                == hash(&json!([
                    "TIME_SERIES_CALCULATION_V1",
                    proof["snapshot"],
                    role,
                    expr,
                    series
                ])),
        )?;
    }
    ensure(
        report
            == json!({"contract":"TIME_SERIES_FACTOR_RESEARCH_REPORT_V1","study":study_hash,
        "calculation":hash(&values),"statistics":hash(&statistics),"scientific_plan":scientific_plan}),
    )?;
    let projections: Vec<_> = [dev, oos]
        .into_iter()
        .zip(stats)
        .map(|(sample, s)| json!([sample, s["pearson"], s["spearman"], s["diagnostics"]]))
        .collect();
    let science = hash(&json!([
        [
            "calculation_values",
            desc[0]["schema"],
            axis_hash,
            hash(&values)
        ],
        [
            "statistics",
            desc[3]["schema"],
            desc[3]["axis"],
            projections
        ]
    ]));
    Ok(hash(&json!([
        "ONLYALPHA_FACTOR_RESEARCH_SCIENTIFIC_RESULT_V1",
        scientific_plan,
        science
    ])))
}
