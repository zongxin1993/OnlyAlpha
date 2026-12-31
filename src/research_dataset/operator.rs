//! Exact Source admission to the deployment operator's Dataset store.

use std::{env, path::PathBuf};

use onlyalpha_json::Value;

use super::{DatasetError as Error, DatasetStore, DatasetWindow, MaterializedDataset, Result};
use crate::{
    admission::AuthenticatedSubject,
    market_source::{SourceProofError, verify_sealed_source},
    runtime_generation::RuntimeGenerations,
    storage::{AuthoritySession, ClickHouseSettings, PostgresSettings, StorageError},
};

/// Exact source selector and Research sample. The Range and identity are
/// independently checked against the original Source snapshot.
pub struct DatasetInput<'a> {
    pub scope: &'a Value,
    pub source_revision_fingerprint: &'a str,
    pub observations_start_ns: i64,
    pub observations_end_ns: i64,
    pub warmup_rows: usize,
    pub forecast_bars: usize,
}

/// Seal a Dataset using the explicit local operator and the configured stores.
pub async fn materialize_dataset(input: DatasetInput<'_>) -> Result<MaterializedDataset> {
    resolve(input, None).await
}

/// Independently read the original materialization against its exact Source.
pub async fn observe_dataset(id: &str, input: DatasetInput<'_>) -> Result<MaterializedDataset> {
    resolve(input, Some(id)).await
}

async fn resolve(input: DatasetInput<'_>, id: Option<&str>) -> Result<MaterializedDataset> {
    let identity = env::var("ONLYALPHA_OPERATOR_SUBJECT_ID").map_err(|_| Error::Unavailable)?;
    AuthenticatedSubject::from_authenticated_identity(&identity).map_err(|_| Error::Invalid)?;
    let root = env::var_os("ONLYALPHA_SEMANTIC_STORE_ROOT")
        .map(PathBuf::from)
        .ok_or(Error::Unavailable)?;
    let postgres = PostgresSettings::from_env().map_err(|_| Error::Unavailable)?;
    let clickhouse = ClickHouseSettings::from_env().map_err(|_| Error::Unavailable)?;
    let window = DatasetWindow {
        observations_start_ns: input.observations_start_ns,
        observations_end_ns: input.observations_end_ns,
        warmup_rows: input.warmup_rows,
        forecast_bars: input.forecast_bars,
    };
    window.validate_scopes(&[input.scope])?;
    let mut reader = AuthoritySession::connect(&postgres).await?;
    let source = verify_sealed_source(
        &mut reader,
        &clickhouse,
        input.source_revision_fingerprint,
        input.scope,
    )
    .await?;
    let observed_at = if id.is_none() {
        Some(reader.control_snapshot(async |authority| {
            let row=authority.sql().query_one("SELECT pg_catalog.to_char(pg_catalog.clock_timestamp() AT TIME ZONE 'UTC',
                    'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')",&[]).await.map_err(|_|Error::Unavailable)?;
            row.try_get::<_,String>(0).map_err(|_|Error::Corrupt)
        }).await?)
    } else {
        None
    };
    RuntimeGenerations::open(&root, postgres.semantic_store()).map_err(|_| Error::Unavailable)?;
    let store = DatasetStore::open(&root)?;
    let sources = std::slice::from_ref(&source);
    match (id, observed_at.as_deref()) {
        (Some(id), None) => store.load_exact(id, window, sources).await,
        (None, Some(at)) => store.materialize(window, sources, at).await,
        _ => Err(Error::Corrupt),
    }
}

impl From<StorageError> for Error {
    fn from(_: StorageError) -> Self {
        Self::Unavailable
    }
}

impl From<SourceProofError> for Error {
    fn from(error: SourceProofError) -> Self {
        match error {
            SourceProofError::InvalidRequest => Self::Invalid,
            SourceProofError::MissingEvidence => Self::Missing,
            SourceProofError::Mismatch => Self::SourceMismatch,
            SourceProofError::Unavailable => Self::Unavailable,
            SourceProofError::BudgetExceeded => Self::BudgetExceeded,
        }
    }
}
