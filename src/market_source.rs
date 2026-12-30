//! Verification of the exact market catalog and its ClickHouse projection.
//! This evidence is one input to Dataset materialization. It carries no
//! Dataset Snapshot, Runtime Generation, or Research admission authority.

mod acquisition;
pub(crate) mod bars;
mod catalog;
mod directory;
mod history;
mod physical;
mod publication;
mod range;
mod recorded;
pub(crate) use directory::list_authorized_revisions;
pub(crate) use range::{recorded_parts, replay_revision};
pub(crate) mod references;
mod wal;

pub(crate) use recorded::{
    RecordedInput, authorize_backtest_source, check_backtest_source_access,
    list_recorded_revisions, require_subject_source_grant, select_recorded_bars,
};

pub(crate) use acquisition::{import as import_frozen_bars, query_history};

use physical::VerifiedMarketSegment;

pub(crate) fn spot_pair(instrument: &str) -> bool {
    instrument.strip_suffix("USDT.BINANCE").is_some_and(|base| {
        !base.is_empty()
            && base != "USDT"
            && base.len() <= 60
            && base
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
    })
}

use std::collections::BTreeSet;

use onlyalpha_domain::{
    base::OnlyDomainModel, enums::OnlyAdjustmentType, market::OnlyBar, time::OnlyUtcDateTime,
};
use onlyalpha_json::{JsonError, Value, encode_record, json, parse_record};

use crate::storage::{
    AuthorityTransaction, ClickHouseConnection, ClickHouseSettings, physical_fields,
};

pub(crate) const MAX_CATALOG_BYTES: usize = 512 * 1024;
const MAX_PHYSICAL_ROWS: usize = 50_000;
pub(crate) const MAX_PHYSICAL_BYTES: usize = 32 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SourceProofError {
    InvalidRequest,
    MissingEvidence,
    Mismatch,
    Unavailable,
    BudgetExceeded,
}

/// Exact frozen slice read from the catalog and physical fact owner.
pub(crate) struct VerifiedDatasetSource {
    scope: Value,
    evidence: Value,
    segments: Value,
    bars: Vec<OnlyBar>,
    fact_ids: Vec<String>,
}

impl VerifiedDatasetSource {
    pub(crate) fn scope(&self) -> &Value {
        &self.scope
    }

    pub(crate) fn revision(&self) -> &Value {
        &self.evidence["revision"]
    }

    pub(crate) fn seal(&self) -> &Value {
        &self.evidence["seal"]
    }

    pub(crate) fn evidence(&self) -> &Value {
        &self.evidence
    }

    pub(crate) fn segments(&self) -> &Value {
        &self.segments
    }

    pub(crate) fn bars(&self) -> &[OnlyBar] {
        &self.bars
    }

    pub(crate) fn fact_ids(&self) -> &[String] {
        &self.fact_ids
    }

    #[cfg(test)]
    pub(crate) fn simulated_dataset_source(
        scope: Value,
        evidence: Value,
        segments: Value,
        bars: Vec<OnlyBar>,
        fact_ids: Vec<String>,
    ) -> Self {
        Self {
            scope,
            evidence,
            segments,
            bars,
            fact_ids,
        }
    }
}

/// An immutable catalog cut. The database transaction ends before a potentially large
/// physical read; all physical rows are still bound to the original digests and segments.
struct FrozenCatalog {
    catalog: catalog::SealedCatalog,
    scope: Value,
    grid: (i64, i64, i64),
}

async fn load_catalog(
    tx: &AuthorityTransaction<'_, '_>,
    revision: &str,
    expected_scope: &Value,
) -> Result<FrozenCatalog, SourceProofError> {
    if !is_digest(revision) {
        return Err(SourceProofError::InvalidRequest);
    }
    let scope = catalog::Scope::parse(expected_scope).map_err(|e| match e {
        SourceProofError::Mismatch => SourceProofError::InvalidRequest,
        other => other,
    })?;
    let catalog = catalog::Catalog::new(tx).load(revision, &scope).await?;
    Ok(FrozenCatalog {
        catalog,
        scope: expected_scope.clone(),
        grid: scope.grid(),
    })
}

pub(crate) async fn verify_sealed_source(
    reader: &mut crate::storage::AuthoritySession,
    clickhouse: &ClickHouseSettings,
    revision: &str,
    expected_scope: &Value,
) -> Result<VerifiedDatasetSource, SourceProofError> {
    let rows = read_sealed_window(reader, clickhouse, revision, expected_scope, None).await?;
    Ok(VerifiedDatasetSource {
        scope: expected_scope.clone(),
        evidence: rows.evidence,
        segments: rows.segments,
        bars: rows.bars,
        fact_ids: rows.fact_ids,
    })
}

// 部分窗口也要核对全部物理段。只有全量读端可据此创建 VerifiedDatasetSource。
async fn read_sealed_window(
    reader: &mut crate::storage::AuthoritySession,
    clickhouse: &ClickHouseSettings,
    revision: &str,
    expected_scope: &Value,
    selection: Option<std::ops::Range<usize>>,
) -> Result<CatalogRows, SourceProofError> {
    let cut = reader
        .control_snapshot(async |tx| load_catalog(tx, revision, expected_scope).await)
        .await?;
    read_catalog(cut, clickhouse, selection).await
}

impl From<crate::storage::StorageError> for SourceProofError {
    fn from(_: crate::storage::StorageError) -> Self {
        Self::Unavailable
    }
}

/// 短事务只复核封存目录。物理行已由独立读者按同一份分段证明逐行核验。
pub(crate) async fn recheck_sealed_source(
    tx: &AuthorityTransaction<'_, '_>,
    revision_fingerprint: &str,
    expected_scope: &Value,
    evidence: &Value,
    segments: &Value,
) -> Result<(), SourceProofError> {
    let cut = load_catalog(tx, revision_fingerprint, expected_scope).await?;
    let catalog = cut.catalog;
    if catalog.revision != evidence["revision"]
        || catalog.manifest != evidence["manifest"]
        || catalog.seal != evidence["seal"]
        || !catalog
            .segments
            .iter()
            .map(|s| &s.record)
            .eq(array(segments)?)
        || !catalog
            .segments
            .iter()
            .map(|s| &s.proof)
            .eq(array(&evidence["physical_proofs"])?)
    {
        return Err(SourceProofError::Mismatch);
    }
    Ok(())
}

// 选区可以小于封存范围。只有读取完整范围的入口才签发 VerifiedDatasetSource。
struct CatalogRows {
    evidence: Value,
    segments: Value,
    bars: Vec<OnlyBar>,
    fact_ids: Vec<String>,
}

async fn read_catalog(
    cut: FrozenCatalog,
    clickhouse: &ClickHouseSettings,
    selection: Option<std::ops::Range<usize>>,
) -> Result<CatalogRows, SourceProofError> {
    use SourceProofError::{Mismatch, Unavailable};
    let mut history = history::HistoryWindow::new(cut.grid, selection)?;
    let FrozenCatalog {
        catalog,
        scope: expected_scope,
        grid: (start, end, stride),
    } = cut;
    let clickhouse = ClickHouseConnection::verified(clickhouse)
        .await
        .map_err(|_| Unavailable)?;
    let count = history.count();
    let fields = physical_fields("market_bar").ok_or(Mismatch)?;
    let mut normalizers = BTreeSet::new();
    let mut segment_records = Vec::new();
    let mut proofs = Vec::new();
    for segment in catalog.segments {
        history::check_segment(&segment.partitions)?;
        let physical_bars = clickhouse
            .verify_market_segment(&segment.id, &segment.partitions, MAX_PHYSICAL_BYTES)
            .await?;
        for row in physical_bars {
            let bar = |name| {
                let index = fields
                    .iter()
                    .position(|field| *field == name)
                    .ok_or(Mismatch)?;
                text(array(&row)?.get(index).ok_or(Mismatch)?)
            };
            let payload =
                parse_record(bar("canonical_payload_json")?.as_bytes(), MAX_CATALOG_BYTES)
                    .map_err(|_| Mismatch)?;
            let event = bar("ts_event_ns")?.parse::<i64>().map_err(|_| Mismatch)?;
            let source = bar("source_id")?;
            let fact = bar("canonical_fact_id")?;
            let instrument = bar("instrument_id")?;
            if bar("segment_id")? != segment.id
                || bar("segment_content_hash")? != text(&segment.record["content_hash"])?
                || bar("capture_session_id")? != text(&segment.record["capture_session_id"])?
                || source != text(&expected_scope["source_id"])?
                || instrument != text(&expected_scope["instrument_id"])?
                || payload["source_id"] != source
                || payload["instrument_id"] != instrument
                || payload["update_id"] != fact
                || payload["ts_event"].as_i64() != Some(event)
                || payload["data_type"] != "BAR"
                || payload["payload"]["kind"] != "BAR"
                || payload["data_version"] != expected_scope["data_version"]
                || fingerprint(&payload)? != bar("canonical_payload_hash")?
            {
                return Err(Mismatch);
            }
            let value = OnlyBar::from_record(&payload["payload"]["value"]).map_err(|_| Mismatch)?;
            let value_end = i64::try_from(value.bar_end().timestamp().total_nanoseconds())
                .map_err(|_| Mismatch)?;
            let value_start = i64::try_from(value.bar_start().timestamp().total_nanoseconds())
                .map_err(|_| Mismatch)?;
            let initialized = i64::try_from(value.ts_init().timestamp().total_nanoseconds())
                .map_err(|_| Mismatch)?;
            if !*value.is_closed()
                || value.ts_event() != value.bar_end()
                || value.adjustment_type() != &OnlyAdjustmentType::Raw
                || value.instrument_id().to_string() != instrument
                || value_end != event
                || payload["ts_init"].as_i64() != Some(initialized)
                || bar("bar_start_ns")?.parse::<i64>().ok() != Some(value_start)
                || bar("bar_end_ns")?.parse::<i64>().ok() != Some(value_end)
                || value_end.checked_sub(value_start) != Some(stride)
                || bar("quality_state")? != "VALID"
                || fingerprint(&value.bar_type().to_record())? != text(&expected_scope["bar_type"])?
            {
                return Err(Mismatch);
            }
            if start < event && event <= end {
                let normalizer = (
                    bar("normalizer_id")?.to_owned(),
                    bar("normalizer_version")?.to_owned(),
                );
                normalizers.insert(normalizer);
                history.record(event, fact, value)?;
            }
        }
        segment_records.push(segment.record);
        proofs.push(segment.proof);
    }
    let (fact_ids, bars) = history.finish()?;
    if catalog.revision["normalizers"] != json!(normalizers)
        || catalog.manifest["proof"]
            != json!([
                format!("canonical_fact_count={count}"),
                format!("bar_grid_count={count}"),
                "closed_external_bar=true",
            ])
    {
        return Err(Mismatch);
    }
    Ok(CatalogRows {
        evidence: json!({
            "revision":catalog.revision,"manifest":catalog.manifest,"seal":catalog.seal,
            "physical_proofs":proofs,
        }),
        segments: json!(segment_records),
        bars,
        fact_ids,
    })
}

pub(crate) struct PhysicalPartition {
    pub(crate) table: String,
    pub(crate) rows: usize,
    pub(crate) digest: String,
}

const PARTITION_NAMES: [&str; 4] = [
    "market_bar",
    "market_raw_event",
    "market_reference_price",
    "market_trade",
];

fn fingerprint(value: &Value) -> Result<String, SourceProofError> {
    fingerprint_with_limit(value, MAX_CATALOG_BYTES)
}

fn fingerprint_with_limit(value: &Value, max_bytes: usize) -> Result<String, SourceProofError> {
    // These catalog identities contain exact integers and strings. Do not
    // reinterpret legacy floating point metadata as current typed identities.
    fn has_inexact_number(value: &Value) -> bool {
        match value {
            Value::Number(number) => number.as_str().contains(['.', 'e', 'E']),
            Value::Object(object) => object.values().any(has_inexact_number),
            Value::Array(items) => items.iter().any(has_inexact_number),
            _ => false,
        }
    }
    if has_inexact_number(value) {
        return Err(SourceProofError::Mismatch);
    }
    let bytes = encode_record(value, max_bytes).map_err(|error| match error {
        JsonError::ResourceLimit => SourceProofError::BudgetExceeded,
        _ => SourceProofError::Mismatch,
    })?;
    Ok(crate::storage::sha256_hex(&bytes))
}

fn is_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn text(value: &Value) -> Result<&str, SourceProofError> {
    value
        .as_str()
        .filter(|text| !text.is_empty() && text.trim() == *text)
        .ok_or(SourceProofError::Mismatch)
}

fn integer(value: &Value) -> Result<i64, SourceProofError> {
    value.as_i64().ok_or(SourceProofError::Mismatch)
}

fn array(value: &Value) -> Result<&[Value], SourceProofError> {
    value
        .as_array()
        .map(Vec::as_slice)
        .ok_or(SourceProofError::Mismatch)
}

fn exact_fields(value: &Value, fields: &[&str]) -> Result<(), SourceProofError> {
    if value.as_object().is_some_and(|object| {
        object.len() == fields.len() && fields.iter().all(|name| object.contains_key(*name))
    }) {
        Ok(())
    } else {
        Err(SourceProofError::Mismatch)
    }
}

fn utc(value: &Value) -> Result<OnlyUtcDateTime, SourceProofError> {
    text(value)?.parse().map_err(|_| SourceProofError::Mismatch)
}

fn normalize_utc(value: &mut Value) -> Result<(), SourceProofError> {
    let time = utc(value)?.to_string();
    let time = time.strip_suffix('Z').ok_or(SourceProofError::Mismatch)?;
    *value = format!("{time}+00:00").into();
    Ok(())
}

// Source identities omit the schema markers of nested construction records.
fn construction_projection(value: &Value) -> Value {
    match value {
        Value::Object(object) => Value::Object(
            object
                .iter()
                .filter(|(name, _)| name.as_str() != "schema_version")
                .map(|(name, value)| (name.clone(), construction_projection(value)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(construction_projection).collect()),
        _ => value.clone(),
    }
}
