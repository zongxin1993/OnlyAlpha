//! 已复核的研究发布投影。仅保留当前页需要的特征值，不向回测侧传递未来标签。
use super::{
    Error, Member, ResearchComparison, Result, array, content, ensure, parse, query, text,
};
use onlyalpha_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub(crate) struct Study {
    pub(crate) identity: ResearchComparison,
    pub(crate) summary: Value,
    pub(crate) revisions: Vec<(String, i64, i64)>,
    pub(crate) values: BTreeMap<i64, Value>,
}

fn time(value: &Value) -> Result<i64> {
    value.as_i64().ok_or(Error::Integrity)
}

fn count(value: &Value) -> Result<String> {
    Ok(value.as_u64().ok_or(Error::Integrity)?.to_string())
}

fn sample(plan: &Value, stat: &Value) -> Result<Value> {
    let mut row = json!({"role":text(&plan["role"])?,
        "start_ns":time(&plan["start_ns"])?.to_string(),"end_ns":time(&plan["end_ns"])?.to_string(),
        "complete_pairs":count(&stat["diagnostics"]["complete_pairs"])?});
    for key in ["pearson", "spearman"] {
        let point = &stat[key]["point"];
        let status = text(&point["status"])?;
        row[format!("{key}_status")] = json!(status);
        row[key] = if status == "VALID" {
            json!(text(&point["decimal_value"])?)
        } else {
            Value::Null
        };
    }
    Ok(row)
}

pub(crate) fn project(
    binding: &Value,
    members: &[Member],
    timestamps: &BTreeSet<i64>,
) -> Result<Study> {
    let market = &binding["market"];
    let [instrument] = array(&market["instruments"])? else {
        return Err(Error::Integrity);
    };
    let mut revisions = Vec::new();
    for part in array(&market["manifest"]["provenance"])? {
        let input = &part["source_metadata"]["sealed_input"];
        let scope = &input["scope"];
        ensure(scope["instrument_id"] == *instrument)?;
        revisions.push((
            text(&input["evidence"]["revision"]["fingerprint"])?.to_owned(),
            time(&scope["start_ns"])?,
            time(&scope["end_ns"])?,
        ));
    }
    ensure(!revisions.is_empty())?;
    let evidence = parse(content(members, "causal_evidence")?)?;
    let plans = array(&evidence["body"]["study"]["samples"])?;
    let statistics = parse(content(members, "statistics")?)?;
    let reports = array(&statistics)?;
    ensure(plans.len() == 2 && reports.len() == plans.len())?;
    let samples = plans
        .iter()
        .zip(reports)
        .map(|(plan, stat)| sample(plan, stat))
        .collect::<Result<Vec<_>>>()?;
    let mut values = BTreeMap::new();
    for row in array(&parse(content(members, "calculation_values")?)?)? {
        let at = time(&row["timestamp_ns"])?;
        if timestamps.contains(&at) {
            let feature = row.get("feature").ok_or(Error::MissingEvidence)?;
            ensure(
                (feature.is_null() || feature.is_string())
                    && values.insert(at, feature.clone()).is_none(),
            )?;
        }
    }
    Ok(Study {
        identity: query::comparison_identity(binding)?,
        revisions,
        values,
        summary: json!({"instrument_id":text(instrument)?,"start_ns":time(&market["start_ns"])?.to_string(),
        "end_ns":time(&market["end_ns"])?.to_string(),"warmup_rows":count(&market["warmup_rows"])?,
        "horizon_bars":count(&binding["target_expressions"][0]["horizon_bars"])?,"samples":samples}),
    })
}
