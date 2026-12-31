//! 逐份保留研究原估计与区间。跨周期只比点值，不能将单次研究的区间解释为差值区间。
use super::*;
use publication::Signals;

pub(super) fn market_differences(left: &Signals, right: &Signals) -> Vec<&'static str> {
    let a = &left.info;
    let b = &right.info;
    let mut differences = Vec::new();
    if a["instrument_id"] != b["instrument_id"] {
        differences.push("instrument_id");
    }
    if a["start_ns"] != b["start_ns"] || a["end_ns"] != b["end_ns"] {
        differences.push("window");
    }
    // 行情身份按有序修订及每段范围比较，Dataset 总摘要还包含预热等研究选择。
    if left.revisions != right.revisions {
        differences.push("sources");
    }
    differences
}

fn definition_differences(left: &Signals, right: &Signals) -> Vec<&'static str> {
    [
        "factor_id",
        "factor_revision_fingerprint",
        "parameters_fingerprint",
        "graph_fingerprint",
    ]
    .into_iter()
    .filter(|&key| left.info[key] != right.info[key])
    .collect()
}

// 变化量为两个已报告的 Q12 数值之差。空均值、退化的相关系数都不能作为零处理。
fn change(left: &Value, right: &Value) -> Result<Value> {
    if left.is_null() || right.is_null() {
        return Ok(Value::Null);
    }
    Ok(json!(
        subtract_decimal(left, right)?
            .normalized()
            .to_plain_string()
    ))
}

fn outcome(study: &Signals, base: Option<&Value>) -> Result<Value> {
    let mut result = study.outcome().map_err(|_| Error::Corrupt)?;
    if let Some(base) = base {
        for i in 0..2 {
            let a = &base["samples"][i];
            let b = &mut result["samples"][i];
            if ["role", "start_ns", "end_ns"]
                .iter()
                .any(|k| a[*k] != b[*k])
            {
                return Err(Error::Corrupt);
            }
            let metric = |key: &str| {
                change(
                    &a[key]["point"]["decimal_value"],
                    &b[key]["point"]["decimal_value"],
                )
            };
            b["change"] = json!({"pearson":metric("pearson")?,"spearman":metric("spearman")?,
                "mean_return":change(&a["mean_return"],&b["mean_return"])?,
                "spread":change(&a["spread"],&b["spread"])?});
        }
    }
    Ok(result)
}

pub(in crate::admission) fn decay(studies: &[Signals]) -> Result<Value> {
    let mut ordered = BTreeMap::new();
    for study in studies {
        let bars = study.plan["horizon_bars"].as_u64().ok_or(Error::Corrupt)?;
        if ordered.insert(bars, study).is_some() {
            return Err(Error::Invalid);
        }
    }
    let mut ordered = ordered.into_values();
    let base = ordered.next().ok_or(Error::Invalid)?;
    let mut horizons = vec![outcome(base, None)?];
    for other in ordered {
        if !market_differences(base, other).is_empty()
            || !definition_differences(base, other).is_empty()
            || base.info["warmup_rows"] != other.info["warmup_rows"]
            || !base.values.same_signals(&other.values)
        {
            return Err(Error::Conflict);
        }
        horizons.push(outcome(other, Some(&horizons[0]))?);
    }
    Ok(
        json!({"method":"TIME_SERIES_HORIZON_DECAY_V1","baseline_run_id":base.info["run_id"],"horizons":horizons}),
    )
}

fn parameters(study: &Signals) -> Result<(&str, Value)> {
    let original = study
        .effective_parameters
        .as_deref()
        .ok_or(Error::MissingEvidence)?;
    let value = onlyalpha_json::parse_compact_record(original.as_bytes(), original.len())
        .map_err(|_| Error::Corrupt)?;
    if !value.is_object()
        || study.info["parameters_fingerprint"] != crate::storage::sha256_hex(original.as_bytes())
    {
        return Err(Error::Corrupt);
    }
    Ok((original, value))
}

pub(in crate::admission) fn compare(left: &Signals, right: &Signals) -> Result<Value> {
    let (a, l) = parameters(left)?;
    let (b, r) = parameters(right)?;
    let keys = l
        .as_object()
        .ok_or(Error::Corrupt)?
        .keys()
        .chain(r.as_object().ok_or(Error::Corrupt)?.keys());
    let changed = keys
        .filter(|key| l.get(*key) != r.get(*key))
        .collect::<BTreeSet<_>>();
    let mut inputs = market_differences(left, right);
    if left.info["warmup_rows"] != right.info["warmup_rows"] {
        inputs.push("warmup_rows");
    }
    if left.plan["samples"] != right.plan["samples"] {
        inputs.push("samples");
    }
    if left.plan["horizon_bars"] != right.plan["horizon_bars"] {
        inputs.push("horizon_bars");
    }
    if inputs.is_empty() && !left.values.same_return_sample(&right.values) {
        inputs.push("return_sample");
    }
    if [
        "expected_block_length",
        "replicates",
        "confidence_bps",
        "seed",
    ]
    .into_iter()
    .any(|k| left.plan[k] != right.plan[k])
    {
        inputs.push("sampling");
    }
    let first = outcome(left, None)?;
    let second = outcome(right, inputs.is_empty().then_some(&first))?;
    Ok(
        json!({"method":"TIME_SERIES_RESEARCH_COMPARISON_V1","left":first,"right":second,
        "left_effective_parameters_json":a,"right_effective_parameters_json":b,
        "changed_parameters":changed,"definition_differences":definition_differences(left,right),
        "input_differences":inputs,"comparable":inputs.is_empty()}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn changes_are_signed_decimal_differences_of_available_estimates() {
        assert_eq!(change(&json!("0.125"), &json!("0.125")).unwrap(), "0");
        assert_eq!(change(&json!("0.125"), &json!("0.325")).unwrap(), "0.2");
        assert_eq!(change(&json!("-0.25"), &json!("0.0625")).unwrap(), "0.3125");
        assert_eq!(
            change(&json!("0.000000000001"), &json!("0")).unwrap(),
            "-0.000000000001"
        );
        assert_eq!(change(&Value::Null, &json!("2")).unwrap(), Value::Null);
        assert_eq!(change(&json!("2"), &Value::Null).unwrap(), Value::Null);
        assert!(change(&json!("1e3"), &json!("2")).is_err());
    }
}
