//! 每段都是独立的已封存修订。区间仅固定有序选择，不产生新的市场修订。
use crate::admission::{AdmissionError as Error, CommandId, exact_fields};
use onlyalpha_domain::{base::OnlyDomainModel, market::OnlyBarSemantic};
use onlyalpha_json::{Value, json};
use std::collections::BTreeSet;

type Result<T> = std::result::Result<T, Error>;
const PIN: [&str; 5] = [
    "integration_id",
    "integration_revision_fingerprint",
    "market_data_revision_fingerprint",
    "start_ns",
    "end_ns",
];

pub(crate) fn replay_revision(source: &Value) -> Result<String> {
    if source["kind"] == "RECORDED_RANGE" {
        recorded_parts(source)?;
        Ok(crate::storage::canonical(&json!(["ONLYALPHA_RECORDED_RANGE_V1", source]))?.1)
    } else {
        Ok(source["market_data_revision_fingerprint"]
            .as_str()
            .filter(|s| super::is_digest(s))
            .ok_or(Error::Invalid)?
            .to_owned())
    }
}

pub(crate) fn recorded_parts(source: &Value) -> Result<Vec<Value>> {
    let common = [
        "expected_type_id",
        "source_id",
        "environment",
        "instrument_id",
        "bar_semantic",
    ];
    if !common[..4].iter().all(|key| {
        source[*key]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty() && s.trim() == s)
    }) {
        return Err(Error::Invalid);
    }
    let mut fields = common.to_vec();
    fields.extend(["kind", "start_ns", "end_ns"]);
    let parts = match source["kind"].as_str() {
        Some("RECORDED_REVISION") => {
            fields.extend_from_slice(&PIN[..3]);
            exact_fields(source, &fields)?;
            std::slice::from_ref(source)
        }
        Some("RECORDED_RANGE") => {
            fields.push("parts");
            exact_fields(source, &fields)?;
            source["parts"]
                .as_array()
                .filter(|a| a.len() >= 2)
                .ok_or(Error::Invalid)?
                .as_slice()
        }
        _ => return Err(Error::Invalid),
    };
    let semantic =
        OnlyBarSemantic::from_record(&source["bar_semantic"]).map_err(|_| Error::Invalid)?;
    let minutes = i64::try_from(semantic.stride_minutes().map_err(|_| Error::Invalid)?)
        .map_err(|_| Error::Invalid)?;
    let step = minutes
        .checked_mul(60_000_000_000)
        .filter(|n| *n > 0)
        .ok_or(Error::Invalid)?;
    let mut cursor = source["start_ns"].as_i64().ok_or(Error::Invalid)?;
    let mut revisions = BTreeSet::new();
    let mut items = Vec::with_capacity(parts.len());
    for part in parts {
        if parts.len() > 1 {
            exact_fields(part, &PIN)?;
        }
        CommandId::parse(part["integration_id"].as_str().ok_or(Error::Invalid)?)?;
        let end = part["end_ns"].as_i64().ok_or(Error::Invalid)?;
        if part["start_ns"] != cursor
            || end <= cursor
            || (i128::from(end) - i128::from(cursor)) % i128::from(step) != 0
            || !PIN[1..3]
                .iter()
                .all(|k| part[*k].as_str().is_some_and(super::is_digest))
            || !revisions.insert(
                part["market_data_revision_fingerprint"]
                    .as_str()
                    .ok_or(Error::Invalid)?,
            )
        {
            return Err(Error::Invalid);
        }
        let mut item = part.clone();
        item["kind"] = json!("RECORDED_REVISION");
        for key in common {
            item[key] = source[key].clone();
        }
        items.push(item);
        cursor = end;
    }
    if source["end_ns"] != cursor {
        return Err(Error::Invalid);
    }
    Ok(items)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ordered_revision_cuts_are_exact_and_cannot_override_common_identity() {
        let t = 60_000_000_000_i64;
        let pin = |a: &str, b: &str, start, end| {
            json!({"integration_id":"31e4d89f-f714-4c68-9fe7-0c453ee347b9",
            "integration_revision_fingerprint":a.repeat(64),"market_data_revision_fingerprint":b.repeat(64),
            "start_ns":start,"end_ns":end})
        };
        let input = json!({"kind":"RECORDED_RANGE","source_id":"example","environment":"GLOBAL","expected_type_id":"spot",
            "instrument_id":"ETHUSDT.BINANCE","bar_semantic":OnlyBarSemantic::fixed_duration(1.into(),None).unwrap().to_record(),
            "start_ns":0,"end_ns":3*t,"parts":[pin("a","b",0,t),pin("c","d",t,3*t)]});
        let parts = recorded_parts(&input).unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[1]["instrument_id"], "ETHUSDT.BINANCE");
        assert_eq!(recorded_parts(&parts[1]).unwrap(), parts[1..]);
        for start in [0, 2 * t, t + 1] {
            let mut bad = input.clone();
            bad["parts"][1]["start_ns"] = json!(start);
            assert!(recorded_parts(&bad).is_err());
            assert!(replay_revision(&bad).is_err());
        }
        for (key, value) in [
            ("instrument_id", json!("BTCUSDT.BINANCE")),
            ("market_data_revision_fingerprint", json!("b".repeat(64))),
        ] {
            let mut bad = input.clone();
            bad["parts"][1][key] = value;
            assert!(recorded_parts(&bad).is_err());
        }
        let mut changed = input.clone();
        changed["parts"][1]["integration_revision_fingerprint"] = json!("f".repeat(64));
        assert_ne!(
            replay_revision(&changed).unwrap(),
            replay_revision(&input).unwrap()
        );
    }
}
