//! Source-bound immutable Research Dataset V2.

mod columnar;
mod operator;
mod record;
mod store;

use std::fmt;

use onlyalpha_domain::{
    base::OnlyDomainModel,
    identifiers::OnlyInstrumentId,
    market::{OnlyBar, OnlyBarSemantic},
    time::OnlyUtcDateTime,
};
use onlyalpha_json::{Value, json};
use onlyalpha_market_data_construction::OnlyConstructionIdentity;

use crate::{market_source::VerifiedDatasetSource, storage::protected_files::ProtectedFileError};
pub use operator::{DatasetInput, materialize_dataset, observe_dataset};
use record::{
    bar_row, content_fingerprint, definition, digest_text, fingerprint, integer, nanos, schema,
    text, utc_record,
};
pub(crate) use store::DatasetStore;

pub(crate) const LIMIT: usize = 128 * 1024 * 1024;
pub(crate) const MAX_ROWS: usize = 8_192;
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

/// The authorized Research interval and input requirements supplied by the
/// original preparation. A verified Source must already cover its exact grid.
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
    pub(crate) fn validate_scope(self, scope: &Value) -> Result<()> {
        self.source_grid(scope).map(|_| ())
    }

    fn source_grid(
        self,
        scope: &Value,
    ) -> Result<(Grid, OnlyConstructionIdentity, OnlyBarSemantic)> {
        if scope["data_kind"] != "BAR" {
            return Err(Error::SourceMismatch);
        }
        let construction = OnlyConstructionIdentity::from_record(&scope["bar_construction"])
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
        if integer(&scope["start_ns"])?.checked_add(stride) != Some(grid.start)
            || integer(&scope["end_ns"])?.checked_add(stride) != Some(grid.end)
        {
            return Err(Error::SourceMismatch);
        }
        Ok((grid, construction, semantic))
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

fn source_construction(
    instrument: &str,
    bar_construction: &str,
    revision: &str,
    seal_id: &str,
) -> Result<String> {
    fingerprint(&json!([[instrument, bar_construction, revision, seal_id]]))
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
    let source = &manifest["provenance"][0];
    let metadata = &source["source_metadata"];
    let evidence = &metadata["sealed_input"]["evidence"];
    let construction = source_construction(
        text(&source["instrument_id"])?,
        digest_text(&metadata["bar_construction_fingerprint"])?,
        digest_text(&evidence["revision"]["fingerprint"])?,
        text(&evidence["seal"]["seal_id"])?,
    )?;
    let rows = usize::try_from(integer(&manifest["row_count"])?).map_err(|_| Error::Corrupt)?;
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
    fn from_source(window: DatasetWindow, source: &VerifiedDatasetSource) -> Result<Self> {
        let scope = source.scope();
        let revision = source.revision();
        let seal = source.seal();
        let seal_id = text(&seal["seal_id"])?;
        let revision_fingerprint = digest_text(&revision["fingerprint"])?;
        if revision["revision_id"] != format!("market-data-revision:{revision_fingerprint}")
            || revision["scope"] != *scope
            || source.evidence()["revision"] != *revision
            || source.evidence()["seal"] != *seal
            || seal_id.is_empty()
        {
            return Err(Error::SourceMismatch);
        }
        let (grid, construction_model, semantic) = window.source_grid(scope)?;
        let construction_record = construction_model.to_record();
        let plan = &construction_record["plan"];
        let source_start = integer(&scope["start_ns"])?;
        let source_end = integer(&scope["end_ns"])?;
        let instrument_id = text(&scope["instrument_id"])?;
        let instrument = instrument_id
            .parse::<OnlyInstrumentId>()
            .map_err(|_| Error::SourceMismatch)?;
        if instrument.to_string() != instrument_id {
            return Err(Error::SourceMismatch);
        }
        let rows = verified_rows(source.bars(), &instrument, &semantic, grid)?;
        let definition = definition(&instrument, &semantic, grid.start, grid.end)?;
        let content = content_fingerprint(&rows)?;
        let construction_fingerprint = construction_model.fingerprint();
        let construction = source_construction(
            instrument_id,
            &construction_fingerprint,
            revision_fingerprint,
            seal_id,
        )?;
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
            "scopes": [without_versions(scope)],
            "constructions": [construction_fingerprint],
        }))?;
        let lineage = json!({
            "dataset_snapshot_fingerprint": snapshot,
            "market_data_revision_bindings": [{
                "source_id": scope["source_id"],
                "instrument_id": instrument_id,
                "data_kind": "BAR",
                "revision_id": revision["revision_id"],
                "revision_fingerprint": revision_fingerprint,
            }],
            "materializer_id": "onlyalpha.sealed-market-data",
            "materializer_version": "1",
            "request_fingerprint": request,
        });
        let ranges = json!([[source_start.to_string(), source_end.to_string()]]);
        let provenance = json!([{
            "instrument_id": instrument_id,
            "source_id": scope["source_id"],
            "plugin_id": "durable-market-data",
            "plugin_version": "1",
            "data_version": scope["data_version"],
            "cache_content_fingerprint": null,
            "resolved_ranges": ranges,
            "observed_ranges": ranges,
            "source_metadata": {
                "bar_construction_fingerprint": construction_fingerprint,
                "construction_recipe": plan["resolved_recipe"],
                "sealed_input": {"scope": scope, "evidence": source.evidence(), "segments": source.segments()},
            },
        }]);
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
    bars: &[OnlyBar],
    instrument: &OnlyInstrumentId,
    semantic: &OnlyBarSemantic,
    grid: Grid,
) -> Result<Vec<Value>> {
    if bars.len() > MAX_ROWS {
        return Err(Error::BudgetExceeded);
    }
    if bars.len() != grid.rows {
        return Err(Error::SourceMismatch);
    }
    let mut ordered = bars.iter().collect::<Vec<_>>();
    ordered.sort_by_key(|bar| *bar.ts_event());
    let mut close = grid.start;
    let mut rows = Vec::with_capacity(ordered.len());
    for bar in ordered {
        if bar.instrument_id() != instrument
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
