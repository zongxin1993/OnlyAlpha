//! 研究能力探针与正式请求共用向量计算、统计和完成复核入口。
use crate::{runtime_generation::Error, storage::sha256_hex};
use onlyalpha_calculation::factor_expr::FactorExpr;
use onlyalpha_json::{Value, encode_record, json, parse_record};
use onlyalpha_runtime::research::time_series::Completion;

mod panel;
pub(crate) use panel::research_fields;

/// 单标的面板按冻结图输入传价格和所需的成交量，收益标签始终取收盘价。
pub(crate) fn compute(input: &Value) -> Result<Completion, Error> {
    crate::admission::exact_fields(
        input,
        &[
            "instrument",
            "rows",
            "warmup",
            "snapshot",
            "revision",
            "expression",
            "graph",
            "observations_start_ns",
            "observations_end_ns",
            "forecast_bars",
            "sampling",
            "study",
        ],
    )
    .map_err(|_| Error::Invalid)?;
    let study = crate::admission::study_for(input).map_err(|_| Error::Invalid)?;
    let expression = &input["expression"];
    if expression.is_string() {
        return panel::compute(input, &study);
    }
    crate::admission::exact_fields(
        expression,
        &[
            "asset",
            "canonical",
            "source_sha256",
            "parameters_fingerprint",
        ],
    )
    .map_err(|_| Error::Invalid)?;
    let asset = &expression["asset"];
    let raw = asset["source"].as_str().ok_or(Error::Invalid)?;
    if expression["source_sha256"] != sha256_hex(raw.as_bytes()) {
        return Err(Error::Invalid);
    }
    let bound = crate::admission::bind_frozen_asset(asset).map_err(|_| Error::Invalid)?;
    if expression["canonical"] != bound.expr().canonical()
        || expression["parameters_fingerprint"]
            != crate::storage::canonical(&bound.record()["parameters"])
                .map_err(|_| Error::Invalid)?
                .1
    {
        return Err(Error::Invalid);
    }
    panel::compute_factor(input, &study, bound.expr())
}

const LIMIT: usize = 256 * 1024;

pub(crate) fn probe_input() -> Result<Value, Error> {
    const BAR: i64 = 60_000_000_000;
    let prices = [
        "8", "8", "8", "16", "32", "16", "8", "32", "16", "8", "4", "8",
    ];
    let snapshot = sha256_hex(
        &encode_record(&json!(["PROBE.ONLYALPHA", BAR, prices]), LIMIT)
            .map_err(|_| Error::Corrupt)?,
    );
    let factor = FactorExpr::compile("Mean($close, 3)").map_err(|_| Error::Corrupt)?;
    let revision = sha256_hex(factor.canonical().as_bytes());
    let rows = prices
        .iter()
        .zip(1..)
        .map(|(v, n)| json!([n * BAR, v]))
        .collect::<Vec<_>>();
    let mut input = json!({
        "instrument":"PROBE.ONLYALPHA","rows":rows,"warmup":2,"snapshot":snapshot,"revision":revision,
        "expression":factor.source(),"graph":factor.fingerprint(),"observations_start_ns":3*BAR,
        "observations_end_ns":13*BAR,"forecast_bars":1,
        "sampling":{"expected_block_length":5,"replicates":4096,"confidence_bps":9500,"seed":"0d".repeat(32)},
    });
    input["study"] = crate::admission::study_for(&input)
        .map_err(|_| Error::Invalid)?
        .to_record();
    Ok(input)
}

pub(super) fn probe() -> Result<Value, Error> {
    let input = probe_input()?;
    let snapshot = &input["snapshot"];
    let result = compute(&input)?;
    let payload = encode_record(&result.members(), LIMIT).map_err(|_| Error::Corrupt)?;
    let mut received = parse_record(&payload, LIMIT).map_err(|_| Error::Corrupt)?;
    result
        .verify_members(&received)
        .map_err(|_| Error::Corrupt)?;
    let pairs = result
        .samples()
        .each_ref()
        .map(|s| s.diagnostics().complete_pairs);
    if pairs != [4, 4]
        || received["CALCULATION_VALUES"][2]["feature"] != "8"
        || received["CALCULATION_VALUES"][2]["target"] != "1"
    {
        return Err(Error::Corrupt);
    }
    let mut altered = received.clone();
    altered["CALCULATION_VALUES"][2]["feature"] = json!("9");
    received["CAUSAL_EVIDENCE"]["factor_revision"] = json!(snapshot);
    let body_rejected = result.verify_members(&altered).is_err();
    let binding_rejected = result.verify_members(&received).is_err();
    if !body_rejected || !binding_rejected {
        return Err(Error::Corrupt);
    }
    Ok(json!({
        "contract":"ONLYALPHA_TIME_SERIES_EXECUTION_PROBE_V1","complete_pairs":pairs,
        "altered_body_rejected":body_rejected,"altered_binding_rejected":binding_rejected,
        "content_sha256":sha256_hex(&payload),
    }))
}
