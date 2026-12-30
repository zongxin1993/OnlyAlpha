//! 已复核的研究发布投影。描述统计使用原分段。回测侧只接收当前页特征，不传未来标签。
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

struct Source {
    market_kind: String,
    summary: Value,
    revisions: Vec<(String, i64, i64)>,
}

fn source(binding: &Value) -> Result<Source> {
    let market = &binding["market"];
    let [instrument] = array(&market["instruments"])? else {
        return Err(Error::Integrity);
    };
    let parts = array(&market["manifest"]["provenance"])?;
    let first = parts.first().ok_or(Error::Integrity)?;
    let kind = text(&first["source_metadata"]["sealed_input"]["scope"]["market"])?;
    let mut revisions = Vec::new();
    for part in parts {
        let input = &part["source_metadata"]["sealed_input"];
        let scope = &input["scope"];
        ensure(scope["instrument_id"] == *instrument && scope["market"] == kind)?;
        revisions.push((
            text(&input["evidence"]["revision"]["fingerprint"])?.to_owned(),
            time(&scope["start_ns"])?,
            time(&scope["end_ns"])?,
        ));
    }
    Ok(Source {
        market_kind: kind.to_owned(),
        revisions,
        summary: json!({"instrument_id":text(instrument)?,"start_ns":time(&market["start_ns"])?.to_string(),
        "end_ns":time(&market["end_ns"])?.to_string(),"warmup_rows":count(&market["warmup_rows"])?,
        "horizon_bars":count(&binding["target_expressions"][0]["horizon_bars"])?}),
    })
}

pub(crate) struct Signals {
    pub(crate) market_kind: String,
    pub(crate) identity: ResearchComparison,
    pub(crate) info: Value,
    pub(crate) revisions: Vec<(String, i64, i64)>,
    pub(crate) values: onlyalpha_runtime::research::time_series::Descriptive,
    pub(crate) effective_parameters: Option<String>,
    pub(crate) plan: Value,
    statistics: Value,
}

pub(crate) fn describe(binding: &Value, members: &[Member], fingerprint: &str) -> Result<Signals> {
    let Source {
        market_kind,
        summary: mut info,
        revisions,
    } = source(binding)?;
    let identity = query::comparison_identity(binding)?;
    let evidence = parse(content(members, "causal_evidence")?)?;
    let proof = &evidence["body"];
    let rows = parse(content(members, "calculation_values")?)?;
    let statistics = parse(content(members, "statistics")?)?;
    let registered = super::research::registered(&proof["study"])?;
    let label = registered.target().map_err(|_| Error::Integrity)?;
    let [target] = array(&binding["target_expressions"])? else {
        return Err(Error::Integrity);
    };
    ensure(
        target["fingerprint"] == label.fingerprint() && target["canonical"] == label.canonical(),
    )?;
    let values = registered
        .describe(proof, array(&rows)?, array(&statistics)?)
        .map_err(|_| Error::Integrity)?;
    info["run_id"] = json!(text(&binding["scope"]["run_id"])?);
    info["publication_fingerprint"] = json!(fingerprint);
    info["factor_id"] = identity.factor["factor_id"].clone();
    info["factor_revision_fingerprint"] = identity.factor["revision_fingerprint"].clone();
    info["parameters_fingerprint"] = json!(identity.parameters);
    info["graph_fingerprint"] = json!(identity.graph);
    Ok(Signals {
        market_kind,
        identity,
        effective_parameters: None,
        plan: proof["study"].clone(),
        statistics,
        info,
        revisions,
        values,
    })
}

fn estimate(saved: &Value) -> Result<Value> {
    let point = &saved["point"];
    let ci = &saved["interval"];
    let undefined = ci.get("undefined_replicates").map(count).transpose()?;
    Ok(json!({
        "point":{"status":text(&point["status"])?,"decimal_value":point["decimal_value"]},
        "interval":{"status":text(&ci["status"])?,"lower":ci["lower"],"upper":ci["upper"],
            "undefined_replicates":undefined}
    }))
}

impl Signals {
    // 原发布提供系数与区间。均值和分档只使用 Runtime 已复核的段内标签。
    pub(crate) fn outcome(&self) -> Result<Value> {
        let dist = self.values.distribution().map_err(|_| Error::Integrity)?;
        let mut samples = Vec::with_capacity(2);
        for (i, mean) in self.values.mean_returns().into_iter().enumerate() {
            let segment = &dist["samples"][i];
            let stat = &self.statistics[i];
            samples.push(json!({"role":segment["role"],"start_ns":segment["start_ns"],"end_ns":segment["end_ns"],
                "complete_pairs":count(&stat["diagnostics"]["complete_pairs"])?,
                "boundary_exclusions":segment["boundary_exclusions"],"mean_return":mean,"spread":segment["spread"],
                "buckets":segment["buckets"],"pearson":estimate(&stat["pearson"])?,
                "spearman":estimate(&stat["spearman"])?,"change":null}));
        }
        Ok(
            json!({"publication":self.info,"boundaries":dist["boundaries"],"samples":samples,
            "expected_block_length":count(&self.plan["expected_block_length"])?,
            "confidence_bps":count(&self.plan["confidence_bps"])?,"replicates":count(&self.plan["replicates"])?}),
        )
    }
}

pub(crate) fn project(
    binding: &Value,
    members: &[Member],
    timestamps: &BTreeSet<i64>,
) -> Result<Study> {
    let Source {
        mut summary,
        revisions,
        ..
    } = source(binding)?;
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
    summary["samples"] = Value::Array(samples);
    Ok(Study {
        identity: query::comparison_identity(binding)?,
        revisions,
        values,
        summary,
    })
}
