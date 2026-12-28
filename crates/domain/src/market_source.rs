//! 固定输入切片的完整内容读取。摘要由调用方从原 Run 配置提供。
use crate::{
    base::{OnlyDomainModel, invalid},
    errors::OnlyDomainError,
    funding::{FundingCutoff, FundingReplay, FundingTiming, funding_time_ns},
    identifiers::OnlyInstrumentId,
    market::{OnlyFundingRateFact, OnlyReferencePriceFact},
    numeric::OnlyDecimal,
    time::OnlyUtcDateTime,
    trading::OnlyReferencePriceKind,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};

#[cfg(test)]
#[path = "tests/market_source_tests.rs"]
mod tests;

const MAX_CUT_BYTES: usize = 32 * 1024 * 1024;

fn sha(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
/// 从已冻结源工件的实际字节读取。解码单条行情 DTO 不能得到该切片。
pub struct OnlyMarketSourceCut {
    fingerprint: String,
    rows: Vec<SourceRow>,
    facts: BTreeMap<String, SourceFact>,
    funding_timing: BTreeMap<usize, FundingTiming>,
    funding_pairs: Vec<(String, String)>,
}

struct SourceRow {
    digest: String,
    fact_ids: Vec<String>,
}

struct SourceFact {
    row: usize,
    record: Value,
}

/// A reference from a verified input cut. Explicit settlement MARKs are read separately.
pub struct ReferenceObservation<'a> {
    pub record: &'a Value,
    pub fact: OnlyReferencePriceFact,
    pub original: Option<Arc<OnlyReferencePriceFact>>,
    pub legacy_funding_mark: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ReferenceObservationError {
    Scope(OnlyReferencePriceKind),
    Revision,
}

/// The exact original pair and its economic meaning, ordered by observation.
pub struct FundingObservation<'a> {
    pub mark: &'a Value,
    pub rate: &'a Value,
    pub timing: &'a FundingTiming,
    pub meaning: FundingMeaning,
}

/// Equality of observations within one run excludes transport identity and formatting.
#[derive(PartialEq, Eq, Hash)]
pub struct FundingMeaning {
    slot: u64,
    exact: u64,
    cutoff: FundingCutoff,
    instrument: OnlyInstrumentId,
    source: String,
    data_version: String,
    rule_version: String,
    rate: OnlyDecimal,
    mark: OnlyDecimal,
}

impl OnlyMarketSourceCut {
    pub fn read(bytes: &[u8], expected: &str) -> Result<Self, OnlyDomainError> {
        if bytes.len() > MAX_CUT_BYTES || sha(bytes) != expected {
            return Err(invalid("market source cut digest or size"));
        }
        let record = onlyalpha_json::parse_record(bytes, MAX_CUT_BYTES)
            .map_err(|_| invalid("market source cut encoding"))?;
        Self::from_verified_record(&record, expected)
    }
    /// Verify an already decoded cut against the caller-held compact encoding digest.
    pub fn read_record(record: &Value, expected: &str) -> Result<Self, OnlyDomainError> {
        let encoded =
            onlyalpha_json::encode_record(record, MAX_CUT_BYTES).map_err(|error| match error {
                onlyalpha_json::JsonError::ResourceLimit => {
                    invalid("market source cut digest or size")
                }
                _ => invalid("market source cut encoding"),
            })?;
        if sha(&encoded) != expected {
            return Err(invalid("market source cut digest or size"));
        }
        Self::from_verified_record(record, expected)
    }
    /// 复核已经由回测宿主按页接收的完整来源。保持原全量规范摘要、全局事实身份与顺序，
    /// 每页独立校验字节预算。原始报文和插件的单件读者仍用 read 或 read_record。
    pub fn read_replay_record(record: &Value, expected: &str) -> Result<Self, OnlyDomainError> {
        let invalid_encoding = || invalid("market source cut encoding");
        let invalid_size = || invalid("market source cut digest or size");
        let rows = record.as_array().ok_or_else(invalid_encoding)?;
        onlyalpha_json::validate_record(record).map_err(|_| invalid_encoding())?;
        for page in rows.chunks(1440) {
            onlyalpha_json::measure(&page, MAX_CUT_BYTES).map_err(|_| invalid_size())?;
        }
        if crate::execution_history::record_digest(record) != expected {
            return Err(invalid_size());
        }
        Self::from_verified_record(record, expected)
    }
    fn from_verified_record(record: &Value, expected: &str) -> Result<Self, OnlyDomainError> {
        let rows = record
            .as_array()
            .ok_or_else(|| invalid("market source cut encoding"))?;
        let mut source_rows = Vec::with_capacity(rows.len());
        let mut facts = BTreeMap::new();
        let mut funding_timing = BTreeMap::new();
        let mut funding_pairs = Vec::new();

        for (index, row) in rows.iter().enumerate() {
            let raw = row["raw"]
                .as_str()
                .ok_or_else(|| invalid("market source original row"))?;
            let raw_hash = sha(raw.as_bytes());
            let timing = row.get("funding_timing");
            if row
                .as_object()
                .is_none_or(|r| r.len() != 3 + usize::from(timing.is_some()))
                || row["raw_sha256"] != raw_hash
            {
                return Err(invalid("market source original hash"));
            }
            let entries = row["facts"]
                .as_array()
                .filter(|r| !r.is_empty() && r.len() <= 2)
                .ok_or_else(|| invalid("market source facts"))?;
            if let Some(timing) = timing {
                let timing = FundingTiming::from_record(timing)?;
                validate_funding_timing(entries, &timing)?;
                funding_timing.insert(index, timing);
                funding_pairs.push((
                    entries[0]["fact_id"]
                        .as_str()
                        .ok_or_else(|| invalid("market source fact id"))?
                        .to_owned(),
                    entries[1]["fact_id"]
                        .as_str()
                        .ok_or_else(|| invalid("market source fact id"))?
                        .to_owned(),
                ));
            }
            let mut fact_ids = Vec::with_capacity(entries.len());
            for value in entries {
                let canonical = if value.get("funding_time").is_some() {
                    OnlyFundingRateFact::from_record(value)?.to_record()
                } else {
                    OnlyReferencePriceFact::from_record(value)?.to_record()
                };
                let id = value["fact_id"]
                    .as_str()
                    .ok_or_else(|| invalid("market source fact id"))?;
                if canonical != *value
                    || facts
                        .insert(
                            id.into(),
                            SourceFact {
                                row: index,
                                record: canonical,
                            },
                        )
                        .is_some()
                {
                    return Err(invalid("market source duplicate or noncanonical fact"));
                }
                fact_ids.push(id.to_owned());
            }
            source_rows.push(SourceRow {
                digest: raw_hash,
                fact_ids,
            });
        }
        Ok(Self {
            fingerprint: expected.into(),
            rows: source_rows,
            facts,
            funding_timing,
            funding_pairs,
        })
    }
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }
    pub fn fact(&self, id: &str) -> Option<&Value> {
        self.facts.get(id).map(|fact| &fact.record)
    }
    pub fn contains(&self, raw: &Value) -> bool {
        raw["fact_id"].as_str().and_then(|id| self.fact(id)) == Some(raw)
    }

    /// Check ordinary reference revisions without changing the source cut's raw row order.
    /// Legacy unversioned MARKs keep their source-order semantics, and legacy funding
    /// MARKs remain visible to the legacy settlement path without becoming revisions.
    pub fn reference_observations(
        &self,
        instrument: &str,
        source: &str,
        data_version: &str,
    ) -> Result<Vec<ReferenceObservation<'_>>, ReferenceObservationError> {
        let mut observations = Vec::new();
        let mut slots = BTreeMap::<(u8, OnlyUtcDateTime), Vec<usize>>::new();
        for (index, row) in self.rows.iter().enumerate() {
            if self.funding_timing.contains_key(&index) {
                continue;
            }
            for id in &row.fact_ids {
                let record = &self.facts[id].record;
                if record.get("funding_time").is_some() {
                    continue;
                }
                let fact = OnlyReferencePriceFact::from_record(record)
                    .expect("source cut contains canonical reference facts");
                let kind = *fact.kind();
                if !matches!(
                    kind,
                    OnlyReferencePriceKind::Mark | OnlyReferencePriceKind::Index
                ) {
                    continue;
                }
                let legacy_funding_mark = row
                    .fact_ids
                    .iter()
                    .any(|id| funding_mark_matches(record, &self.facts[id].record));
                if !legacy_funding_mark {
                    if fact
                        .source_record_hash()
                        .as_ref()
                        .is_some_and(|digest| digest != &row.digest)
                        || (row.fact_ids.len() != 1
                            && (kind == OnlyReferencePriceKind::Index || record["revision"] != 0))
                    {
                        return Err(ReferenceObservationError::Revision);
                    }
                    let (economic_time, priority, _, _) = fact.stable_order();
                    slots
                        .entry((priority, economic_time))
                        .or_default()
                        .push(observations.len());
                }
                observations.push(ReferenceObservation {
                    record,
                    fact,
                    original: None,
                    legacy_funding_mark,
                });
            }
        }
        for mut slot in slots.into_values() {
            let kind = *observations[slot[0]].fact.kind();
            if kind == OnlyReferencePriceKind::Mark
                && slot
                    .iter()
                    .all(|&index| observations[index].record["revision"] == 0)
            {
                continue;
            }
            slot.sort_by_key(|&index| observations[index].record["revision"].as_u64());
            let original = Arc::new(observations[slot[0]].fact.clone());
            let mut previous = None;
            for (revision, index) in slot.into_iter().enumerate() {
                let observation = &mut observations[index];
                let fact = &observation.fact;
                if fact.instrument_id().to_string() != instrument
                    || fact.source() != source
                    || fact.data_version() != data_version
                {
                    return Err(ReferenceObservationError::Scope(kind));
                }
                if observation.record["revision"].as_u64() != Some(revision as u64)
                    || fact.source_record_hash().is_none()
                    || previous.is_some_and(|at| at >= *fact.ts_init())
                {
                    return Err(ReferenceObservationError::Revision);
                }
                previous = Some(*fact.ts_init());
                observation.original = Some(Arc::clone(&original));
            }
        }
        Ok(observations)
    }

    /// The pair's declaration is bound by the same immutable cut as the original row.
    pub fn funding_timing(&self, fact_id: &str) -> Option<&FundingTiming> {
        self.facts
            .get(fact_id)
            .and_then(|fact| self.funding_timing.get(&fact.row))
    }

    /// Reconstruct all in-sample observations in nanosecond visibility order.
    /// The immutable row order breaks ties at the same observed nanosecond.
    pub fn funding_observations(
        &self,
        report: &FundingReplay,
        visible_through: u64,
    ) -> Result<Vec<FundingObservation<'_>>, OnlyDomainError> {
        let sample = report.sample();
        let mut mapped_slots = HashMap::new();
        let mut result = Vec::new();
        for (mark, rate) in &self.funding_pairs {
            let source = &self.facts[rate];
            let timing = &self.funding_timing[&source.row];
            if timing.observed_ns() > visible_through {
                continue;
            }
            let rate = &source.record;
            let mark = &self.facts[mark].record;
            let f = OnlyFundingRateFact::from_record(rate)?;
            let exact = funding_time_ns(*f.funding_time())?;
            let slot = report.mapped_slot(exact, timing)?;
            let settlement = (f.instrument_id().clone(), f.source().clone(), exact);
            if mapped_slots
                .insert(settlement, slot)
                .is_some_and(|prior| prior != slot)
            {
                return Err(invalid("FUNDING_SETTLEMENT_SLOT_CONFLICT"));
            }
            if !sample.contains(&slot) {
                continue;
            }
            let m = OnlyReferencePriceFact::from_record(mark)?;
            result.push(FundingObservation {
                mark,
                rate,
                timing,
                meaning: FundingMeaning {
                    slot,
                    exact,
                    cutoff: timing.cutoff().clone(),
                    instrument: f.instrument_id().clone(),
                    source: f.source().clone(),
                    data_version: f.data_version().clone(),
                    rule_version: timing.rule_version().to_owned(),
                    rate: f.rate().clone(),
                    mark: m.value().value().clone(),
                },
            });
        }
        result.sort_by_key(|candidate| candidate.timing.observed_ns());
        Ok(result)
    }

    /// Verify two distinct frozen facts and their membership in the same original source row.
    pub fn contains_same_row(&self, left: &Value, right: &Value) -> bool {
        let Some(left_id) = left["fact_id"].as_str() else {
            return false;
        };
        let Some(right_id) = right["fact_id"].as_str() else {
            return false;
        };
        if left_id == right_id {
            return false;
        }
        match (self.facts.get(left_id), self.facts.get(right_id)) {
            (Some(a), Some(b)) => a.row == b.row && a.record == *left && b.record == *right,
            _ => false,
        }
    }
}

/// Match the immutable settlement identity carried by the two canonical facts.
/// Callers also verify their membership in the same original source row.
pub fn funding_mark_matches(mark: &Value, rate: &Value) -> bool {
    mark["kind"] == "MARK"
        && rate.get("funding_time").is_some()
        && mark["ts_event"] == rate["funding_time"]
        && !rate["source_record_hash"].is_null()
        && !rate["provider_evidence_id"].is_null()
        && [
            "instrument_id",
            "data_version",
            "source",
            "source_sequence",
            "provider_evidence_id",
            "source_record_hash",
        ]
        .iter()
        .all(|key| mark[key] == rate[key])
}

fn validate_funding_timing(
    entries: &[Value],
    timing: &FundingTiming,
) -> Result<(), OnlyDomainError> {
    let invalid = || invalid("market source funding timing");
    let [mark, rate] = entries else {
        return Err(invalid());
    };
    let m = OnlyReferencePriceFact::from_record(mark)?;
    let f = OnlyFundingRateFact::from_record(rate)?;
    let projected = timing
        .observed_ns()
        .div_ceil(1000)
        .checked_mul(1000)
        .ok_or_else(invalid)?;
    if !funding_mark_matches(mark, rate)
        || funding_time_ns(*f.funding_time())? != timing.exact_ns()
        || funding_time_ns(*m.ts_init())? != projected
        || funding_time_ns(*f.ts_init())? != projected
    {
        return Err(invalid());
    }
    Ok(())
}
