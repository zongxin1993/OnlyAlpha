//! 使用已核对的研究计划和冻结面板计算。执行身份与计划授权由调用者验证。
use super::Error;
use onlyalpha_calculation::factor_expr::FactorExpr;
use onlyalpha_domain::time::OnlyTimestamp;
use onlyalpha_json::Value;
use onlyalpha_runtime::{
    OnlyAlphaRuntime, ResearchPanel,
    research::time_series::{Completion, Study},
};
use std::collections::BTreeMap;

pub(super) fn compute(input: &Value, study: &Study) -> Result<Completion, Error> {
    let source = input["expression"].as_str().ok_or(Error::Invalid)?;
    let factor = FactorExpr::compile(source).map_err(|_| Error::Invalid)?;
    compute_factor(input, study, &factor)
}

pub(super) fn compute_factor(
    input: &Value,
    study: &Study,
    factor: &FactorExpr,
) -> Result<Completion, Error> {
    let text = |key: &str| input[key].as_str().ok_or(Error::Invalid);
    let rows = input["rows"]
        .as_array()
        .filter(|rows| !rows.is_empty() && rows.len() <= 8192)
        .ok_or(Error::Limit)?;
    let warmup = usize::try_from(input["warmup"].as_u64().ok_or(Error::Invalid)?)
        .map_err(|_| Error::Limit)?;
    if study.to_record() != input["study"]
        || factor.fingerprint() != text("graph")?
        || factor.has_cross_section()
        || factor.inputs().len() != 1
        || !factor.inputs().contains("close")
        || factor.minimum_observations().saturating_sub(1) != warmup
        || factor.vector_work(rows.len(), 1) > rows.len().saturating_mul(1024)
    {
        return Err(Error::Invalid);
    }
    let mut times = Vec::with_capacity(rows.len());
    let mut close = Vec::with_capacity(rows.len());
    for row in rows {
        let [at, value] = row.as_array().ok_or(Error::Invalid)?.as_slice() else {
            return Err(Error::Invalid);
        };
        times.push(OnlyTimestamp::from_unix_nanos(
            at.as_i64().ok_or(Error::Invalid)?.into(),
        ));
        let price = value
            .as_str()
            .filter(|p| p.len() <= 64 && p.bytes().all(|b| b.is_ascii_digit() || b == b'.'))
            .ok_or(Error::Invalid)?;
        close.push(Some(price.parse().map_err(|_| Error::Invalid)?));
    }
    let panel = ResearchPanel::new(
        text("snapshot")?,
        vec![(
            text("instrument")?.parse().map_err(|_| Error::Invalid)?,
            times,
            BTreeMap::from([("close".into(), close)]),
        )],
        warmup,
    )
    .map_err(|_| Error::Invalid)?;
    OnlyAlphaRuntime::new()
        .map_err(|_| Error::Corrupt)?
        .run_time_series(&panel, factor, text("revision")?, study)
        .map_err(|_| Error::Corrupt)
}
