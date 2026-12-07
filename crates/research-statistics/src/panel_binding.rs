//! 冻结研究面板的共享内容编码。
use super::{
    Cell, Error, EvaluationAxis, OnlyInstrumentId, OnlyTimestamp, column_digest, error, input,
};
use onlyalpha_calculation::factor_expr::MAX_IDENT_LEN;
use onlyalpha_operators::algebra::MAX_CELLS;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

fn count(hash: &mut Sha256, count: usize) {
    hash.update((count as u64).to_be_bytes());
}

fn text(hash: &mut Sha256, value: &str) {
    count(hash, value.len());
    hash.update(value.as_bytes());
}

fn time_axis(hash: &mut Sha256, timestamps: &[OnlyTimestamp], warmup: usize) {
    count(hash, warmup);
    count(hash, timestamps.len());
    for timestamp in timestamps {
        text(hash, &timestamp.unix_nanos().to_string());
    }
}

/// 计算冻结面板 v1 内容摘要。标的须按规范身份排序，列按字段名排序。
/// 传入成员证据摘要时，按同一 v1 编码合成包含证券池绑定的内容身份。
pub fn panel_content_digest(
    ids: &[OnlyInstrumentId],
    timestamps: &[OnlyTimestamp],
    cohorts: &[BTreeMap<String, Vec<Cell>>],
    warmup: usize,
    membership_digest: Option<&str>,
) -> Result<String, Error> {
    let first = cohorts
        .first()
        .ok_or_else(|| error("RESEARCH_PANEL_EMPTY"))?;
    if ids.len() != cohorts.len() {
        return Err(error("RESEARCH_PANEL_LENGTH"));
    }
    if first.is_empty() {
        return Err(error("RESEARCH_PANEL_NO_FIELDS"));
    }
    if timestamps.is_empty() {
        return Err(error("RESEARCH_PANEL_TIME_AXIS"));
    }
    if warmup >= timestamps.len() {
        return Err(error("RESEARCH_PANEL_WARMUP"));
    }
    if timestamps
        .len()
        .saturating_mul(ids.len())
        .saturating_mul(first.len())
        > MAX_CELLS
    {
        return Err(error("RESEARCH_RESOURCE_BUDGET"));
    }
    if ids
        .windows(2)
        .any(|pair| pair[0].to_string() >= pair[1].to_string())
    {
        return Err(error("RESEARCH_STATISTICS_AXIS"));
    }
    if timestamps.windows(2).any(|pair| pair[0] >= pair[1])
        || timestamps
            .iter()
            .any(|t| i64::try_from(t.unix_nanos()).is_err())
    {
        return Err(error("RESEARCH_PANEL_TIME_AXIS"));
    }
    if first.keys().any(|name| name.len() > MAX_IDENT_LEN)
        || cohorts.iter().any(|cohort| cohort.keys().ne(first.keys()))
    {
        return Err(error("RESEARCH_PANEL_SCHEMA"));
    }
    if cohorts.iter().any(|cohort| {
        cohort
            .values()
            .any(|column| column.len() != timestamps.len())
    }) {
        return Err(error("RESEARCH_PANEL_LENGTH"));
    }

    // 与原编码一致：计数及字节长度使用大端 u64，列内容写入十六进制摘要。
    let mut hash = Sha256::new();
    hash.update(b"onlyalpha.research.panel.v1\0");
    time_axis(&mut hash, timestamps, warmup);
    count(&mut hash, first.len());
    for name in first.keys() {
        text(&mut hash, name);
    }
    count(&mut hash, ids.len());
    for (id, cohort) in ids.iter().zip(cohorts) {
        text(&mut hash, &id.to_string());
        for column in cohort.values() {
            hash.update(column_digest(column)?.as_bytes());
        }
    }
    let raw = input::finish_digest(hash);
    match membership_digest {
        Some(membership) => panel_with_membership_digest(&raw, membership),
        None => Ok(raw),
    }
}

/// 将已校验的原始面板摘要与成员证据摘要合成为正式的面板内容身份。
pub fn panel_with_membership_digest(
    raw_digest: &str,
    membership_digest: &str,
) -> Result<String, Error> {
    if !input::fingerprint(raw_digest) || !input::fingerprint(membership_digest) {
        return Err(error("RESEARCH_PANEL_CONTENT_MISMATCH"));
    }
    let mut hash = Sha256::new();
    hash.update(b"onlyalpha.research.panel.with-membership.v1\0");
    text(&mut hash, raw_digest);
    text(&mut hash, membership_digest);
    Ok(input::finish_digest(hash))
}

pub(super) fn panel_axis_digest(axis: EvaluationAxis<'_>) -> String {
    let mut hash = Sha256::new();
    hash.update(b"onlyalpha.research.panel-axis.v1\0");
    time_axis(&mut hash, axis.timestamps, axis.warmup);
    count(&mut hash, axis.instruments.len());
    for id in axis.instruments {
        text(&mut hash, &id.to_string());
    }
    input::finish_digest(hash)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panel_digest_retains_both_v1_encodings() {
        let ids = ["A.TEST".parse().unwrap()];
        let timestamps = [1, 2].map(|n| OnlyTimestamp::from_unix_nanos(n.into()));
        let cohorts = [BTreeMap::from([("close".into(), vec![None; 2])])];
        let raw = panel_content_digest(&ids, &timestamps, &cohorts, 0, None).unwrap();
        assert_eq!(
            raw,
            "01896236a636b258d04ae2466a80327ef3225c6d54077755c157d09d2ad171fc"
        );
        let membership = "a".repeat(64);
        let composed =
            panel_content_digest(&ids, &timestamps, &cohorts, 0, Some(&membership)).unwrap();
        assert_eq!(
            composed,
            "106b3cc609241e22b98be326b8281d6727180ae8a7fa5f6c04331f7324c49b75"
        );
        assert_eq!(
            panel_with_membership_digest(&raw, &membership).unwrap(),
            composed
        );
    }
}
