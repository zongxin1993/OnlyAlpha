//! Source-bound immutable Research Dataset V2.

mod columnar;
mod operator;
mod record;
mod store;
#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) use tests::materialize_test_days;

use std::{collections::BTreeSet, fmt};

use onlyalpha_domain::{
    base::OnlyDomainModel,
    identifiers::OnlyInstrumentId,
    market::{OnlyBar, OnlyBarSemantic},
    time::OnlyUtcDateTime,
};
use onlyalpha_json::{Value, json};
use onlyalpha_market_data_construction::OnlyConstructionIdentity;

use crate::{
    market_source::{MAX_CATALOG_BYTES, VerifiedDatasetSource},
    storage::protected_files::ProtectedFileError,
};
pub use operator::{DatasetInput, materialize_dataset, observe_dataset};
use record::{
    bar_row, canonical, content_fingerprint, definition, digest_text, fingerprint, integer, nanos,
    schema, text, utc_record,
};
pub(crate) use store::DatasetStore;

pub(crate) const LIMIT: usize = 128 * 1024 * 1024;
pub(crate) const MAX_ROWS: usize = onlyalpha_runtime::research::time_series::MAX_STUDY_ROWS;
const MINUTE_NS: i64 = 60_000_000_000;

type Result<T> = std::result::Result<T, DatasetError>;
use DatasetError as Error;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DatasetError {
    Invalid,
    UnsupportedConstruction,
    SourceMismatch,
    Missing,
    Corrupt,
    BudgetExceeded,
    Busy,
    Unavailable,
    OutcomeUnknown { materialization_id: String },
}

impl fmt::Display for DatasetError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let code = match self {
            Self::Invalid => "DATASET_INPUT_INVALID",
            Self::UnsupportedConstruction => "DATASET_CONSTRUCTION_UNSUPPORTED",
            Self::SourceMismatch => "DATASET_SOURCE_LINEAGE_MISMATCH",
            Self::Missing => "DATASET_SNAPSHOT_MISSING",
            Self::Corrupt => "DATASET_SNAPSHOT_CORRUPT",
            Self::BudgetExceeded => "DATASET_READ_BUDGET_EXCEEDED",
            Self::Busy => "DATASET_STORE_BUSY",
            Self::Unavailable => "DATASET_STORE_UNAVAILABLE",
            Self::OutcomeUnknown { materialization_id } => {
                return write!(
                    formatter,
                    "DATASET_PUBLICATION_UNKNOWN {materialization_id}"
                );
            }
        };
        formatter.write_str(code)
    }
}

impl std::error::Error for DatasetError {}

impl From<ProtectedFileError> for DatasetError {
    fn from(error: ProtectedFileError) -> Self {
        match error {
            ProtectedFileError::Missing => Self::Missing,
            ProtectedFileError::Invalid => Self::Corrupt,
            ProtectedFileError::BudgetExceeded => Self::BudgetExceeded,
            ProtectedFileError::Busy => Self::Busy,
            ProtectedFileError::Unavailable | ProtectedFileError::OutcomeUnknown => {
                Self::Unavailable
            }
        }
    }
}

/// 各段完整覆盖同一条研究时间轴。预热只在整窗开头计入，标签只在整窗终点截断。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct DatasetWindow {
    pub(crate) observations_start_ns: i64,
    pub(crate) observations_end_ns: i64,
    pub(crate) warmup_rows: usize,
    pub(crate) forecast_bars: usize,
}

#[derive(Clone, Copy)]
struct Grid {
    start: i64,
    end: i64,
    stride: i64,
    rows: usize,
    eligible_labels: usize,
    label_end_exclusive_ns: i64,
}

impl DatasetWindow {
    pub(crate) fn validate_scopes(&self, scopes: &[&Value]) -> Result<()> {
        self.source_grid(scopes).map(|_| ())
    }

    fn source_grid(self, scopes: &[&Value]) -> Result<(Grid, OnlyBarSemantic)> {
        let &first = scopes.first().ok_or(Error::Invalid)?;
        if scopes.len() > MAX_ROWS {
            return Err(Error::BudgetExceeded);
        }
        if first["data_kind"] != "BAR" {
            return Err(Error::SourceMismatch);
        }
        let construction = OnlyConstructionIdentity::from_record(&first["bar_construction"])
            .map_err(|_| Error::SourceMismatch)?;
        let plan = construction.plan();
        let semantic = plan.target().clone();
        if !semantic.is_aligned() || !plan.recipe().is_native() {
            return Err(Error::UnsupportedConstruction);
        }
        let stride_minutes = semantic
            .stride_minutes()
            .map_err(|_| Error::UnsupportedConstruction)?;
        let stride = i64::try_from(stride_minutes)
            .map_err(|_| Error::Invalid)?
            .checked_mul(MINUTE_NS)
            .ok_or(Error::Invalid)?;
        let origin = i64::try_from(plan.grid_origin()).map_err(|_| Error::Invalid)?;
        let grid = self.grid(stride, origin)?;
        let mut next = grid.start;
        for (index, &scope) in scopes.iter().enumerate() {
            let start = integer(&scope["start_ns"])?;
            let end = integer(&scope["end_ns"])?;
            if start.checked_add(stride) != Some(next)
                || start >= end
                || (i128::from(end) - i128::from(start)) % i128::from(stride) != 0
            {
                return Err(Error::SourceMismatch);
            }
            if index != 0 {
                // 先逐份核验构造指纹。允许变化的只有时间边界、集成绑定及其派生指纹。
                OnlyConstructionIdentity::from_record(&scope["bar_construction"])
                    .map_err(|_| Error::SourceMismatch)?;
                let mut expected = first.clone();
                expected["start_ns"] = scope["start_ns"].clone();
                expected["end_ns"] = scope["end_ns"].clone();
                let actual = &scope["bar_construction"];
                expected["bar_construction"]["fingerprint"] = actual["fingerprint"].clone();
                expected["bar_construction"]["plan"]["fingerprint"] =
                    actual["plan"]["fingerprint"].clone();
                expected["bar_construction"]["plan"]["integration_revision_fingerprint"] =
                    actual["plan"]["integration_revision_fingerprint"].clone();
                if expected != *scope {
                    return Err(Error::SourceMismatch);
                }
            }
            next = end.checked_add(stride).ok_or(Error::SourceMismatch)?;
        }
        if next != grid.end {
            return Err(Error::SourceMismatch);
        }
        Ok((grid, semantic))
    }

    fn grid(self, stride: i64, origin: i64) -> Result<Grid> {
        let start = self.observations_start_ns;
        let end = self.observations_end_ns;
        let width = end
            .checked_sub(start)
            .filter(|value| *value > 0)
            .ok_or(Error::Invalid)?;
        if start < 0
            || stride <= 0
            || (i128::from(start) - i128::from(origin)) % i128::from(stride) != 0
            || width % stride != 0
        {
            return Err(Error::Invalid);
        }
        let observations = usize::try_from(width / stride).map_err(|_| Error::BudgetExceeded)?;
        if self.forecast_bars == 0 || self.forecast_bars >= observations {
            return Err(Error::Invalid);
        }
        let forecast = i64::try_from(self.forecast_bars)
            .ok()
            .and_then(|bars| bars.checked_mul(stride))
            .ok_or(Error::Invalid)?;
        let label_end_exclusive_ns = end.checked_sub(forecast).ok_or(Error::Invalid)?;
        let rows = observations
            .checked_add(self.warmup_rows)
            .filter(|count| *count <= MAX_ROWS)
            .ok_or(Error::BudgetExceeded)?;
        let history = i64::try_from(self.warmup_rows)
            .ok()
            .and_then(|total| total.checked_mul(stride))
            .ok_or(Error::Invalid)?;
        let start = start
            .checked_sub(history)
            .filter(|value| *value >= 0)
            .ok_or(Error::Invalid)?;
        Ok(Grid {
            start,
            end,
            stride,
            rows,
            eligible_labels: observations - self.forecast_bars,
            label_end_exclusive_ns,
        })
    }
}

/// Dataset and materialization recovered under the exact validated Source
/// Revision. The owning preparation separately checks subject authorization.
#[derive(Debug)]
pub struct MaterializedDataset {
    manifest: Value,
    lineage: Value,
    bars: Vec<OnlyBar>,
    eligible_labels: usize,
    label_end_exclusive_ns: i64,
    snapshot: String,
    id: String,
}

impl MaterializedDataset {
    pub fn manifest(&self) -> &Value {
        &self.manifest
    }
    pub fn lineage(&self) -> &Value {
        &self.lineage
    }
    pub fn bars(&self) -> &[OnlyBar] {
        &self.bars
    }
    pub fn eligible_labels(&self) -> usize {
        self.eligible_labels
    }
    pub fn label_end_exclusive_ns(&self) -> i64 {
        self.label_end_exclusive_ns
    }
    pub fn snapshot_fingerprint(&self) -> &str {
        &self.snapshot
    }
    pub fn materialization_id(&self) -> &str {
        &self.id
    }
}

struct Candidate {
    definition: Value,
    content: String,
    construction: String,
    snapshot: String,
    lineage: Value,
    provenance: Value,
    rows: Vec<Value>,
    grid: Grid,
}

/// 每次取得原修订即扣减同一份目录预算，避免留存多份证明后才发现超限。
pub(crate) fn charge_source_proof(
    source: &VerifiedDatasetSource,
    remaining: &mut usize,
) -> Result<()> {
    for part in [source.scope(), source.evidence(), source.segments()] {
        *remaining = remaining
            .checked_sub(canonical(part)?.len())
            .ok_or(Error::BudgetExceeded)?;
    }
    Ok(())
}

// 单段 V2 是四元组数组。多段还需绑定每道分界，防止在总窗口不变时挪动相邻边界。
fn source_construction(provenance: &Value) -> Result<String> {
    let entries = provenance
        .as_array()
        .filter(|items| !items.is_empty())
        .ok_or(Error::SourceMismatch)?;
    if entries.len() > MAX_ROWS {
        return Err(Error::BudgetExceeded);
    }
    let mut revisions = BTreeSet::new();
    let mut seals = BTreeSet::new();
    let mut bindings = Vec::with_capacity(entries.len());
    for entry in entries {
        let metadata = &entry["source_metadata"];
        let sealed = &metadata["sealed_input"];
        let evidence = &sealed["evidence"];
        let revision = digest_text(&evidence["revision"]["fingerprint"])?;
        let seal = &evidence["seal"];
        let seal_id = text(&seal["seal_id"])?;
        if evidence["revision"]["revision_id"] != format!("market-data-revision:{revision}")
            || seal["revision_id"] != evidence["revision"]["revision_id"]
            || seal["revision_fingerprint"] != revision
            || seal_id.is_empty()
            || !revisions.insert(revision)
            || !seals.insert(seal_id)
        {
            return Err(Error::SourceMismatch);
        }
        let instrument = text(&entry["instrument_id"])?;
        let construction = digest_text(&metadata["bar_construction_fingerprint"])?;
        let mut binding = vec![
            json!(instrument),
            json!(construction),
            json!(revision),
            json!(seal_id),
        ];
        if entries.len() > 1 {
            let scope = &sealed["scope"];
            let ranges = json!([[
                integer(&scope["start_ns"])?.to_string(),
                integer(&scope["end_ns"])?.to_string()
            ]]);
            if evidence["revision"]["scope"] != *scope
                || evidence["manifest"]["scope"] != *scope
                || scope["bar_construction"]["fingerprint"] != construction
                || entry["resolved_ranges"] != ranges
                || entry["observed_ranges"] != ranges
            {
                return Err(Error::SourceMismatch);
            }
            binding.push(json!(fingerprint(scope)?));
        }
        bindings.push(Value::Array(binding));
    }
    fingerprint(&Value::Array(bindings))
}

fn snapshot_fingerprint(
    definition: &str,
    dataset_schema: &str,
    content: &str,
    rows: usize,
    construction: &str,
) -> Result<String> {
    fingerprint(&json!({
        "schema_version": 2,
        "definition_fingerprint": definition,
        "dataset_schema_fingerprint": dataset_schema,
        "content_fingerprint": content,
        "row_count": rows,
        "construction_fingerprint": construction,
    }))
}

/// 从留存的来源和清单重算 Dataset V2 身份，必须与原研究规格的快照相同。
pub(crate) fn verify_snapshot(manifest: &Value, expected: &Value) -> Result<()> {
    let construction = source_construction(&manifest["provenance"])?;
    let rows = usize::try_from(integer(&manifest["row_count"])?).map_err(|_| Error::Corrupt)?;
    if !(1..=MAX_ROWS).contains(&rows) {
        return Err(Error::BudgetExceeded);
    }
    let definition = fingerprint(&manifest["definition"])?;
    let dataset_schema = fingerprint(&manifest["dataset_schema"])?;
    let snapshot = snapshot_fingerprint(
        &definition,
        &dataset_schema,
        digest_text(&manifest["content_fingerprint"])?,
        rows,
        &construction,
    )?;
    if manifest["schema_version"] != 2
        || !manifest["definition"].is_object()
        || !manifest["dataset_schema"].is_object()
        || manifest["definition_fingerprint"] != definition
        || manifest["dataset_schema_fingerprint"] != dataset_schema
        || manifest["construction_fingerprint"] != construction
        || manifest["snapshot_fingerprint"] != snapshot
        || *expected != snapshot
    {
        return Err(Error::SourceMismatch);
    }
    Ok(())
}

impl Candidate {
    fn from_sources(window: DatasetWindow, sources: &[VerifiedDatasetSource]) -> Result<Self> {
        let mut remaining = MAX_CATALOG_BYTES;
        for source in sources {
            charge_source_proof(source, &mut remaining)?;
        }
        let scopes = sources
            .iter()
            .map(VerifiedDatasetSource::scope)
            .collect::<Vec<_>>();
        let (grid, semantic) = window.source_grid(&scopes)?;
        let instrument_id = text(&scopes[0]["instrument_id"])?;
        let instrument = instrument_id
            .parse::<OnlyInstrumentId>()
            .map_err(|_| Error::SourceMismatch)?;
        if instrument.to_string() != instrument_id {
            return Err(Error::SourceMismatch);
        }
        let mut provenance = Vec::with_capacity(sources.len());
        let mut bindings = Vec::with_capacity(sources.len());
        let mut constructions = Vec::with_capacity(sources.len());
        for source in sources {
            let scope = source.scope();
            let revision = source.revision();
            if revision["scope"] != *scope || source.evidence()["manifest"]["scope"] != *scope {
                return Err(Error::SourceMismatch);
            }
            let start = integer(&scope["start_ns"])?;
            let end = integer(&scope["end_ns"])?;
            let ranges = json!([[start.to_string(), end.to_string()]]);
            let construction = &scope["bar_construction"];
            constructions.push(&construction["fingerprint"]);
            bindings.push(json!({
                "source_id": scope["source_id"],
                "instrument_id": instrument_id,
                "data_kind": "BAR",
                "revision_id": revision["revision_id"],
                "revision_fingerprint": revision["fingerprint"],
            }));
            provenance.push(json!({
                "instrument_id": instrument_id,
                "source_id": scope["source_id"],
                "plugin_id": "durable-market-data",
                "plugin_version": "1",
                "data_version": scope["data_version"],
                "cache_content_fingerprint": null,
                "resolved_ranges": ranges,
                "observed_ranges": ranges,
                "source_metadata": {
                    "bar_construction_fingerprint": construction["fingerprint"],
                    "construction_recipe": construction["plan"]["resolved_recipe"],
                    "sealed_input": {"scope": scope, "evidence": source.evidence(), "segments": source.segments()},
                },
            }));
        }
        let provenance = Value::Array(provenance);
        let construction = source_construction(&provenance)?;
        let rows = verified_rows(sources, &instrument, &semantic, grid)?;
        let definition = definition(&instrument, &semantic, grid.start, grid.end)?;
        let content = content_fingerprint(&rows)?;
        let snapshot = snapshot_fingerprint(
            &fingerprint(&definition)?,
            &fingerprint(&schema())?,
            &content,
            rows.len(),
            &construction,
        )?;
        let mut request_definition = definition.clone();
        request_definition["bar_semantic"] = without_versions(&definition["bar_semantic"]);
        request_definition["instruments"] = json!([without_versions(&instrument.to_record())]);
        let request = fingerprint(&json!({
            "definition": request_definition,
            "scopes": scopes.iter().map(|scope| without_versions(scope)).collect::<Vec<_>>(),
            "constructions": constructions,
        }))?;
        let lineage = json!({
            "dataset_snapshot_fingerprint": snapshot,
            "market_data_revision_bindings": bindings,
            "materializer_id": "onlyalpha.sealed-market-data",
            "materializer_version": "1",
            "request_fingerprint": request,
        });
        Ok(Self {
            definition,
            content,
            construction,
            snapshot,
            lineage,
            provenance,
            rows,
            grid,
        })
    }

    fn materialization_id(&self) -> Result<String> {
        Ok(format!(
            "dataset-materialization:{}",
            fingerprint(&self.lineage)?
        ))
    }

    fn lineage(&self, created_at: OnlyUtcDateTime) -> Result<Value> {
        let mut record = self.lineage.clone();
        record["schema_version"] = 1.into();
        record["materialization_id"] = self.materialization_id()?.into();
        record["created_at"] = utc_record(created_at).into();
        Ok(record)
    }

    fn manifest(&self, partition_digest: &str, created_at: OnlyUtcDateTime) -> Result<Value> {
        let dataset_schema = schema();
        Ok(json!({
            "schema_version": 2,
            "snapshot_fingerprint": self.snapshot,
            "definition": self.definition,
            "definition_fingerprint": fingerprint(&self.definition)?,
            "dataset_schema": dataset_schema,
            "dataset_schema_fingerprint": fingerprint(&dataset_schema)?,
            "content_fingerprint": self.content,
            "row_count": self.rows.len(),
            "partitions": [{
                "partition_id": "p-000000",
                "row_count": self.rows.len(),
                "semantic_fingerprint": self.content,
                "relative_path": "data/p-000000.parquet",
                "byte_sha256": partition_digest,
            }],
            "provenance": self.provenance,
            "created_at": utc_record(created_at),
            "construction_fingerprint": self.construction,
        }))
    }
}

fn verified_rows(
    sources: &[VerifiedDatasetSource],
    instrument: &OnlyInstrumentId,
    semantic: &OnlyBarSemantic,
    grid: Grid,
) -> Result<Vec<Value>> {
    let mut close = grid.start;
    let mut rows = Vec::with_capacity(grid.rows);
    let mut facts = BTreeSet::new();
    for source in sources {
        let bars = source.bars();
        if bars.len() > grid.rows - rows.len() || bars.len() != source.fact_ids().len() {
            return Err(Error::SourceMismatch);
        }
        // 来源已按原事件轴交付。逐段核对边界，不能用邻段多给的行补齐本段缺口。
        for (bar, fact) in bars.iter().zip(source.fact_ids()) {
            if fact.is_empty()
                || !facts.insert(fact)
                || bar.instrument_id() != instrument
                || bar.bar_type().semantic() != semantic
                || !bar.is_closed()
                || nanos(*bar.ts_event())? != close
                || nanos(*bar.bar_end())? != close
                || nanos(*bar.bar_start())?.checked_add(grid.stride) != Some(close)
            {
                return Err(Error::SourceMismatch);
            }
            rows.push(bar_row(bar)?);
            close = close.checked_add(grid.stride).ok_or(Error::Invalid)?;
        }
        if integer(&source.scope()["end_ns"])?.checked_add(grid.stride) != Some(close) {
            return Err(Error::SourceMismatch);
        }
    }
    if close != grid.end {
        return Err(Error::SourceMismatch);
    }
    Ok(rows)
}

fn without_versions(value: &Value) -> Value {
    match value {
        Value::Object(object) => Value::Object(
            object
                .iter()
                .filter(|(name, _)| name.as_str() != "schema_version")
                .map(|(name, value)| (name.clone(), without_versions(value)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(without_versions).collect()),
        _ => value.clone(),
    }
}
