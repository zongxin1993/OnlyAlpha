//! Durable Acquisition Intent and exact publication of verified market facts.

use std::{collections::BTreeSet, fmt};

use onlyalpha_domain::time::OnlyUtcDateTime;
use onlyalpha_json::{Value, encode_record, json, parse_record};
use sha2::{Digest, Sha256};
use tokio_postgres::Transaction;

use super::{
    MAX_CATALOG_BYTES, MAX_PHYSICAL_ROWS, PhysicalPartition, SourceProofError,
    VerifiedMarketSegment,
    catalog::{BAR_SEAL_CHECKS, Catalog, Scope, physical_partitions, project_construction},
    fingerprint, integer, is_digest, normalize_utc, text, utc,
};
use crate::storage::{AuthoritySession, StorageError};

#[derive(Debug)]
pub(crate) enum PublicationError {
    Integration(crate::admission::AdmissionError),
    Source(SourceProofError),
    Storage(StorageError),
    AcquisitionInProgress,
    OutcomeUnknown { original: String },
}

impl From<SourceProofError> for PublicationError {
    fn from(error: SourceProofError) -> Self {
        Self::Source(error)
    }
}

impl From<StorageError> for PublicationError {
    fn from(error: StorageError) -> Self {
        Self::Storage(error)
    }
}

impl fmt::Display for PublicationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Integration(error) => error.fmt(formatter),
            Self::Source(error) => write!(formatter, "MARKET_SOURCE_PUBLICATION_{error:?}"),
            Self::Storage(error) => error.fmt(formatter),
            Self::AcquisitionInProgress => {
                formatter.write_str("MARKET_SOURCE_ACQUISITION_IN_PROGRESS")
            }
            Self::OutcomeUnknown { original } => {
                write!(formatter, "MARKET_SOURCE_PUBLICATION_UNKNOWN {original}")
            }
        }
    }
}

impl std::error::Error for PublicationError {}

type Result<T> = std::result::Result<T, PublicationError>;
use SourceProofError::{BudgetExceeded, InvalidRequest, Mismatch, MissingEvidence, Unavailable};

pub(super) struct AcquisitionIntent {
    record: Value,
    id: String,
}

impl AcquisitionIntent {
    pub(super) fn id(&self) -> &str {
        &self.id
    }

    pub(super) fn scope(&self) -> &Value {
        &self.record["requested_scope"]
    }
}

pub(super) struct AcquisitionAttempt {
    record: Value,
    id: String,
}

/// Holds the acquisition lease on the existing Backend writer connection.
/// If the operation is cancelled, dropping this owner revokes both locks.
pub(super) struct AcquisitionExecution<'a> {
    writer: &'a mut AuthoritySession,
    released: bool,
    intent: &'a AcquisitionIntent,
    key: i64,
}

impl Drop for AcquisitionExecution<'_> {
    fn drop(&mut self) {
        if !self.released {
            self.writer.revoke();
        }
    }
}

impl AcquisitionExecution<'_> {
    pub(super) async fn latest_open_attempt_time(&mut self) -> Result<Option<OnlyUtcDateTime>> {
        let intent = self.intent;
        let key = self.key;
        self.writer.observe(async |authority| {
            let tx = authority.sql();
            require_lease(tx, key, intent.id()).await?;
            let attempt = tx.query_opt(
                "SELECT to_char(a.started_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'),
                        o.attempt_id IS NULL
                 FROM public.market_data_acquisition_attempt a
                 LEFT JOIN public.market_data_acquisition_attempt_outcome o USING (attempt_id)
                 WHERE a.acquisition_id=$1 ORDER BY a.attempt_number DESC LIMIT 1",
                &[&intent.id()],
            ).await.map_err(|_| Unavailable)?;
            let Some(attempt) = attempt else {
                return Ok(None);
            };
            if !attempt.try_get::<_, bool>(1).map_err(|_| Mismatch)? {
                return Ok(None);
            }
            let started = attempt.try_get::<_, &str>(0).map_err(|_| Mismatch)?
                .parse::<OnlyUtcDateTime>().map_err(|_| Mismatch)?;
            Ok(Some(started))
        }).await
    }

    pub(super) async fn observed_at(&mut self) -> Result<OnlyUtcDateTime> {
        authoritative_time(self.writer).await
    }

    /// Read the exact scope already published by a completed catalog transaction.
    /// The caller still has to verify its physical rows before reuse.
    pub(super) async fn recover_revision(&mut self) -> Result<Option<PublishedRevision>> {
        let key = self.key;
        let intent = self.intent;
        let scope = Scope::parse(intent.scope())?;
        self.writer
            .observe(async |authority| {
                let tx = authority.sql();
                require_lease(tx, key, intent.id()).await?;
                verify_intent(tx, intent).await?;
                let existing = tx
                    .query(
                        "SELECT revision_fingerprint FROM public.market_data_revision
                 WHERE scope=$1::text::jsonb LIMIT 2",
                        &[&encoded(intent.scope())?],
                    )
                    .await
                    .map_err(|_| Unavailable)?;
                let original = match existing.as_slice() {
                    [] => return Ok(None),
                    [row] => row.try_get::<_, &str>(0).map_err(|_| Mismatch)?,
                    _ => return Err(Mismatch.into()),
                };
                if !is_digest(original) {
                    return Err(Mismatch.into());
                }
                let catalog = Catalog::new(authority).load(original, &scope).await?;
                Ok(Some(PublishedRevision {
                    id: text(&catalog.revision["revision_id"])?.into(),
                    fingerprint: original.into(),
                    seal_id: text(&catalog.seal["seal_id"])?.into(),
                }))
            })
            .await
    }

    pub(super) async fn verify_held(&mut self) -> Result<()> {
        let key = self.key;
        let id = self.intent.id();
        self.writer
            .observe(async |authority| require_lease(authority.sql(), key, id).await)
            .await
    }

    pub(super) async fn close(mut self) -> Result<()> {
        let key = self.key;
        let id = self.intent.id();
        self.writer
            .observe(async |authority| {
                let tx = authority.sql();
                require_lease(tx, key, id).await?;
                let released = tx
                    .query_one("SELECT pg_catalog.pg_advisory_unlock($1::bigint)", &[&key])
                    .await
                    .map_err(|_| Unavailable)?;
                if !released.try_get::<_, bool>(0).map_err(|_| Mismatch)?
                    || lease_held(tx, key).await?
                {
                    return Err(Unavailable.into());
                }
                Ok::<_, PublicationError>(())
            })
            .await?;
        self.released = true;
        Ok(())
    }
}

impl AcquisitionAttempt {
    pub(super) fn id(&self) -> &str {
        &self.id
    }

    pub(super) fn started_at(&self) -> Result<OnlyUtcDateTime> {
        Ok(utc(&self.record["started_at"])?)
    }
}

pub(super) struct PublishedRevision {
    pub(super) id: String,
    pub(super) fingerprint: String,
    pub(super) seal_id: String,
}

pub(super) async fn authoritative_time(writer: &mut AuthoritySession) -> Result<OnlyUtcDateTime> {
    writer
        .observe(async |authority| {
            let row = authority
                .sql()
                .query_one(
                    "SELECT pg_catalog.to_char(pg_catalog.clock_timestamp() AT TIME ZONE 'UTC',
                'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')",
                    &[],
                )
                .await
                .map_err(|_| Unavailable)?;
            row.try_get::<_, &str>(0)
                .map_err(|_| Mismatch)?
                .parse()
                .map_err(|_| Mismatch.into())
        })
        .await
}

/// Put once before opening the provider archive, WAL or ClickHouse write path.
pub(super) async fn admit_acquisition(
    writer: &mut AuthoritySession,
    scope: &Value,
    integration_binding: &str,
    archive_source: &super::acquisition::SourceOrigin,
    at: OnlyUtcDateTime,
) -> Result<AcquisitionIntent> {
    let parsed = Scope::parse(scope)?;
    if !is_digest(integration_binding)
        || scope["bar_construction"]["plan"]["integration_revision_fingerprint"]
            != integration_binding
    {
        return Err(InvalidRequest.into());
    }
    let digest = acquisition_fingerprint(&parsed, integration_binding)?;
    let id = format!("acquisition:{digest}");
    let record = json!({
        "acquisition_id": id,
        "request_fingerprint": digest,
        "source_id": scope["source_id"],
        "requested_scope": scope,
        "provenance": "REPLAY",
        "integration_binding_fingerprint": integration_binding,
        "identity_version": 2,
        "admitted_at": formatted(at)?,
    });
    let retained = writer
        .durable(async |authority| {
            let tx = authority.sql();
            {
                let source = archive_source;
                if get(tx, Table::Intent, &id, &["admitted_at"])
                    .await?
                    .is_some()
                {
                    source.check(authority, &id).await?;
                } else {
                    let original = crate::integration::active_publication(
                        authority,
                        &source.integration,
                        &source.revision,
                    )
                    .await
                    .map_err(PublicationError::Integration)?;
                    crate::integration::verify_installed(authority.semantic_store(), &original)
                        .map_err(PublicationError::Integration)?;
                }
            }
            let retained = put(
                tx,
                Table::Intent,
                &id,
                record,
                &["admitted_at"],
                &["admitted_at"],
            )
            .await?;
            archive_source.bind(authority, &id).await?;
            Ok(retained)
        })
        .await
        .map_err(|error| unknown(error, &id))?;
    Ok(AcquisitionIntent {
        record: retained,
        id,
    })
}

fn acquisition_fingerprint(scope: &Scope<'_>, binding: &str) -> Result<String> {
    let projected = scope.projection();
    Ok(fingerprint(
        &json!({"source_id":projected["source_id"],"requested_scope":projected,
        "provenance":"REPLAY","integration_binding_fingerprint":binding}),
    )?)
}

pub(super) async fn original_archive_revision(
    tx: &crate::storage::AuthorityTransaction<'_, '_>,
    scope: &Value,
    binding: &str,
    id: &str,
) -> Result<String> {
    let digest = acquisition_fingerprint(&Scope::parse(scope)?, binding)?;
    if id != format!("acquisition:{digest}") {
        return Err(Mismatch.into());
    }
    let record = get(tx.sql(), Table::Intent, id, &["admitted_at"])
        .await?
        .ok_or(MissingEvidence)?;
    if record["identity_version"] != 2
        || record["requested_scope"] != *scope
        || record["provenance"] != "REPLAY"
        || record["acquisition_id"] != id
        || record["request_fingerprint"] != digest
        || record["source_id"] != scope["source_id"]
        || record["integration_binding_fingerprint"] != binding
    {
        return Err(Mismatch.into());
    }
    let row = tx
        .sql()
        .query_opt(
            "SELECT r.revision_fingerprint FROM public.market_data_acquisition_attempt a
        JOIN public.market_data_acquisition_attempt_outcome o USING (attempt_id)
        JOIN public.market_data_revision r ON r.revision_id=o.revision_id
        WHERE a.acquisition_id=$1 AND o.outcome='COMPLETE' AND r.scope=$2::text::jsonb",
            &[&id, &encoded(scope)?],
        )
        .await
        .map_err(|_| Unavailable)?
        .ok_or(MissingEvidence)?;
    Ok(row.get(0))
}

/// Bind the original collision-safe 64-bit advisory namespace before acquiring
/// the lease on the same physical writer connection used by publication.
pub(super) async fn acquire_execution<'a>(
    writer: &'a mut AuthoritySession,
    intent: &'a AcquisitionIntent,
) -> Result<AcquisitionExecution<'a>> {
    let digest = Sha256::digest(intent.id().as_bytes());
    let key = i64::from_be_bytes(digest[..8].try_into().map_err(|_| InvalidRequest)?);
    let id = intent.id();
    writer
        .durable(async |authority| {
            let tx = authority.sql();
            verify_intent(tx, intent).await?;
            tx.execute(
            "INSERT INTO public.market_acquisition_execution_lock_key (lock_key, acquisition_id)
             VALUES ($1,$2) ON CONFLICT DO NOTHING",
            &[&key, &id],
        ).await.map_err(|_| Unavailable)?;
            let rows = tx.query(
            "SELECT lock_key, acquisition_id FROM public.market_acquisition_execution_lock_key
             WHERE lock_key=$1 OR acquisition_id=$2 LIMIT 2",
            &[&key, &id],
        ).await.map_err(|_| Unavailable)?;
            if rows.len() != 1
                || rows[0].try_get::<_, i64>(0).map_err(|_| Mismatch)? != key
                || rows[0].try_get::<_, &str>(1).map_err(|_| Mismatch)? != id
            {
                return Err(Mismatch.into());
            }
            Ok(())
        })
        .await
        .map_err(|error| unknown(error, id))?;
    let execution = AcquisitionExecution {
        writer,
        intent,
        key,
        released: false,
    };
    execution
        .writer
        .observe(async |authority| {
            let tx = authority.sql();
            if lease_held(tx, key).await? {
                return Err(PublicationError::AcquisitionInProgress);
            }
            let acquired = tx
                .query_one(
                    "SELECT pg_catalog.pg_try_advisory_lock($1::bigint)",
                    &[&key],
                )
                .await
                .map_err(|_| Unavailable)?;
            if !acquired.try_get::<_, bool>(0).map_err(|_| Mismatch)? {
                return Err(PublicationError::AcquisitionInProgress);
            }
            require_lease(tx, key, id).await
        })
        .await?;
    Ok(execution)
}

/// A new started occurrence follows owning recovery of the original WAL/CH
/// state. The caller retains the Product writer lease through the operation.
pub(super) async fn start_attempt(
    execution: &mut AcquisitionExecution<'_>,
    at: OnlyUtcDateTime,
    source: &super::acquisition::SourceOrigin,
) -> Result<AcquisitionAttempt> {
    let intent = execution.intent;
    let key = execution.key;
    let result = execution.writer.durable(async |authority| {
        let tx = authority.sql();
        require_lease(tx, key, intent.id()).await?;
        tx.query_one(
            "SELECT acquisition_id FROM public.market_acquisition_intent WHERE acquisition_id=$1 FOR UPDATE",
            &[&intent.id()],
        ).await.map_err(|_| Unavailable)?;
        verify_intent(tx, intent).await?;
        {
            source.check(authority, intent.id()).await?;
            let original = crate::integration::active_publication(
                authority, &source.integration, &source.revision,
            ).await.map_err(PublicationError::Integration)?;
            crate::integration::verify_installed(authority.semantic_store(), &original)
                .map_err(PublicationError::Integration)?;
        }
        if at < utc(&intent.record["admitted_at"])? {
            return Err(InvalidRequest.into());
        }
        let row = tx.query_one(
            "SELECT COUNT(*), COALESCE(MAX(attempt_number),0)
             FROM public.market_data_acquisition_attempt WHERE acquisition_id=$1",
            &[&intent.id()],
        ).await.map_err(|_| Unavailable)?;
        let count = row.try_get::<_, i64>(0).map_err(|_| Mismatch)?;
        let last = row.try_get::<_, i32>(1).map_err(|_| Mismatch)?;
        if count != i64::from(last) {
            return Err(Mismatch.into());
        }
        let attempt_number = last.checked_add(1).ok_or(BudgetExceeded)?;
        let fingerprint = fingerprint(&json!({
            "acquisition_id": intent.id(), "attempt_number": attempt_number,
        }))?;
        let id = format!("acquisition-attempt:{fingerprint}");
        let record = json!({
            "attempt_id": id, "acquisition_id": intent.id(), "attempt_number": attempt_number,
            "identity_version": 2, "started_at": formatted(at)?,
        });
        let retained = put(tx, Table::Attempt, &id, record, &["started_at"], &[]).await?;
        Ok(AcquisitionAttempt { record: retained, id })
    }).await;
    result.map_err(|error| unknown(error, intent.id()))
}

/// Original physical proof derived from sealed WAL expectations, before
/// reading or writing ClickHouse. Physical owners must prove equality.
pub(super) fn physical_proof(segment: &Value, partitions: &[PhysicalPartition]) -> Result<Value> {
    let mut identity = segment.clone();
    normalize_segment(&mut identity)?;
    let segment_id = text(&segment["segment_id"])?;
    let content_hash = text(&segment["content_hash"])?;
    let metadata = fingerprint(&identity)?;
    let partitions: Vec<_> = partitions
        .iter()
        .map(|partition| {
            json!({
                "table": partition.table,
                "row_count": partition.rows,
                "row_set_digest": partition.digest,
            })
        })
        .collect();
    let body = json!([
        1,
        segment_id,
        content_hash,
        metadata,
        segment["raw_count"],
        segment["canonical_count"],
        partitions,
    ]);
    let digest = fingerprint(&body)?;
    let proof = json!({
        "schema_version": 1, "segment_id": segment_id,
        "segment_content_hash": content_hash, "segment_metadata_fingerprint": metadata,
        "raw_count": segment["raw_count"], "canonical_count": segment["canonical_count"],
        "partitions": partitions, "fingerprint": digest,
    });
    validate_physical(&identity, &proof)?;
    Ok(proof)
}

/// Publish only the verified WAL/ClickHouse occurrence. All PostgreSQL
/// catalog edges are exact and the original started attempt is retained.
pub(super) async fn publish_catalog(
    execution: &mut AcquisitionExecution<'_>,
    attempt: &AcquisitionAttempt,
    segment: &VerifiedMarketSegment,
    at: OnlyUtcDateTime,
) -> Result<PublishedRevision> {
    let intent = execution.intent;
    let key = execution.key;
    let scope = Scope::parse(intent.scope())?;
    let raw = segment.record();
    scope.verify_segment(raw)?;
    let mut normalized = raw.clone();
    normalize_segment(&mut normalized)?;
    let proof = segment.proof();
    validate_physical(&normalized, proof)?;
    if raw["capture_mode"] != intent.record["provenance"]
        || raw["integration_binding_fingerprint"]
            != intent.record["integration_binding_fingerprint"]
        || attempt.record["acquisition_id"] != intent.id()
        || at < utc(&attempt.record["started_at"])?
        || at < utc(&normalized["sealed_at"])?
    {
        return Err(Mismatch.into());
    }
    let coverage = Coverage::from_verified(&scope, raw, segment.events())?;
    let at = formatted(at)?;
    let result = execution
        .writer
        .durable(async |authority| {
            let tx = authority.sql();
            require_lease(tx, key, intent.id()).await?;
            verify_intent(tx, intent).await?;
            let retained = get(tx, Table::Attempt, attempt.id(), &["started_at"])
                .await?
                .ok_or(MissingEvidence)?;
            if retained != attempt.record {
                return Err(Mismatch.into());
            }
            publish_segment(tx, raw, proof).await?;
            let published = coverage.publish(tx, intent.scope(), &at).await?;
            let visible = Catalog::new(authority)
                .load(&published.fingerprint, &scope)
                .await?;
            if visible.revision["revision_id"] != published.id
                || visible.seal["seal_id"] != published.seal_id
                || visible.segments.len() != 1
                || visible.segments[0].record != normalized
                || visible.segments[0].proof != *proof
            {
                return Err(Mismatch.into());
            }
            put(
                tx,
                Table::Outcome,
                attempt.id(),
                json!({
                    "attempt_id": attempt.id(),
                    "completed_at": at,
                    "outcome": "COMPLETE",
                    "revision_id": published.id,
                    "detail": "EXACT_MARKET_DATA_SEALED",
                }),
                &["completed_at"],
                &["completed_at"],
            )
            .await?;
            Ok(published)
        })
        .await;
    result.map_err(|error| unknown(error, attempt.id()))
}

fn unknown(error: PublicationError, original: &str) -> PublicationError {
    if matches!(
        error,
        PublicationError::Storage(StorageError::OutcomeUnknown)
    ) {
        PublicationError::OutcomeUnknown {
            original: original.to_owned(),
        }
    } else {
        error
    }
}

/// Persist an original input rejection issued before any WAL or physical write.
pub(super) async fn record_archive_rejection(
    execution: &mut AcquisitionExecution<'_>,
    attempt: &AcquisitionAttempt,
    at: OnlyUtcDateTime,
) -> Result<()> {
    let intent = execution.intent;
    let key = execution.key;
    if attempt.record["acquisition_id"] != intent.id() || at < attempt.started_at()? {
        return Err(Mismatch.into());
    }
    let at = formatted(at)?;
    execution
        .writer
        .durable(async |authority| {
            let tx = authority.sql();
            require_lease(tx, key, intent.id()).await?;
            verify_intent(tx, intent).await?;
            let retained = get(tx, Table::Attempt, attempt.id(), &["started_at"])
                .await?
                .ok_or(MissingEvidence)?;
            if retained != attempt.record {
                return Err(Mismatch.into());
            }
            put(
                tx,
                Table::Outcome,
                attempt.id(),
                json!({
                    "attempt_id": attempt.id(), "completed_at": at, "outcome": "FAILED",
                    "revision_id": null, "detail": "SOURCE_ORIGINAL_REJECTED",
                }),
                &["completed_at"],
                &["completed_at"],
            )
            .await?;
            Ok(())
        })
        .await
        .map_err(|error| unknown(error, attempt.id()))
}

async fn verify_intent(tx: &Transaction<'_>, intent: &AcquisitionIntent) -> Result<()> {
    let actual = get(tx, Table::Intent, intent.id(), &["admitted_at"])
        .await?
        .ok_or(MissingEvidence)?;
    if actual != intent.record {
        return Err(Mismatch.into());
    }
    Ok(())
}

async fn require_lease(tx: &Transaction<'_>, key: i64, id: &str) -> Result<()> {
    let mapping = tx.query_opt(
        "SELECT acquisition_id FROM public.market_acquisition_execution_lock_key WHERE lock_key=$1",
        &[&key],
    ).await.map_err(|_| Unavailable)?.ok_or(MissingEvidence)?;
    if mapping.try_get::<_, &str>(0).map_err(|_| Mismatch)? != id {
        return Err(Mismatch.into());
    }
    if !lease_held(tx, key).await? {
        return Err(PublicationError::AcquisitionInProgress);
    }
    Ok(())
}

async fn lease_held(tx: &Transaction<'_>, key: i64) -> Result<bool> {
    let row = tx.query_one(
        "SELECT EXISTS(
            SELECT 1 FROM pg_catalog.pg_locks
             WHERE locktype='advisory' AND granted AND pid=pg_catalog.pg_backend_pid()
               AND database=(SELECT oid FROM pg_catalog.pg_database WHERE datname=current_database())
               AND classid=(($1::bigint >> 32) & 4294967295)::oid
               AND objid=($1::bigint & 4294967295)::oid
               AND objsubid=1 AND mode='ExclusiveLock')",
        &[&key],
    ).await.map_err(|_| Unavailable)?;
    row.try_get(0).map_err(|_| Mismatch.into())
}

async fn publish_segment(tx: &Transaction<'_>, record: &Value, proof: &Value) -> Result<()> {
    let id = text(&record["segment_id"])?;
    let source = text(&record["source_id"])?;
    let session = text(&record["capture_session_id"])?;
    put(
        tx,
        Table::Source,
        source,
        json!({
            "source_id": source, "provider": record["provider"], "venue": record["venue"],
            "market": record["market"], "schema_version": 1,
        }),
        &[],
        &[],
    )
    .await?;
    put(
        tx,
        Table::Session,
        session,
        json!({
            "capture_session_id": session, "source_id": source,
            "capture_mode": record["capture_mode"], "provider_schema": record["provider_schema"],
            "codec": record["codec"], "started_at": record["created_at"], "ended_at": null,
        }),
        &["started_at"],
        &[],
    )
    .await?;
    put(
        tx,
        Table::Segment,
        id,
        record.clone(),
        &["created_at", "sealed_at"],
        &[],
    )
    .await?;
    let state = "DURABLE_SEGMENT_COMMITTED";
    let event = format!("{id}:{state}");
    put(
        tx,
        Table::SegmentState,
        &event,
        json!({
            "event_id": event, "segment_id": id, "state": state,
            "occurred_at": record["sealed_at"], "detail": {"content_hash": record["content_hash"]},
        }),
        &["occurred_at"],
        &[],
    )
    .await?;
    put(
        tx,
        Table::Physical,
        id,
        json!({
            "segment_id": id, "proof_fingerprint": proof["fingerprint"], "proof": proof,
        }),
        &[],
        &[],
    )
    .await?;
    Ok(())
}

fn normalize_segment(segment: &mut Value) -> Result<()> {
    normalize_utc(&mut segment["created_at"])?;
    normalize_utc(&mut segment["sealed_at"])?;
    project_construction(segment);
    Ok(())
}

fn validate_physical(segment: &Value, proof: &Value) -> Result<()> {
    let id = text(&segment["segment_id"])?;
    let hash = text(&segment["content_hash"])?;
    if !is_digest(hash) {
        return Err(Mismatch.into());
    }
    let physical = json!({
        "segment_id": id, "proof_fingerprint": proof["fingerprint"], "proof": proof,
    });
    physical_partitions(&physical, segment, id, hash)?;
    Ok(())
}

struct Coverage {
    segment: String,
    content_hash: String,
    normalizers: Value,
    proof: Value,
    manifest: String,
    revision: String,
    seal: String,
}

impl Coverage {
    fn from_verified(
        scope: &Scope<'_>,
        segment: &Value,
        events: &[(i64, String, String)],
    ) -> Result<Self> {
        if events.len() > MAX_PHYSICAL_ROWS {
            return Err(BudgetExceeded.into());
        }
        if segment["canonical_count"] != json!(events.len()) {
            return Err(Mismatch.into());
        }
        let (start, end, stride) = scope.grid();
        let segment_start = integer(&segment["start_ns"])?;
        let segment_end = integer(&segment["end_ns"])?;
        let length = i128::from(segment_end) - i128::from(segment_start);
        if length != events.len() as i128 * i128::from(stride) {
            return Err(Mismatch.into());
        }
        let mut normalizers = BTreeSet::new();
        let mut count = 0_usize;
        for (offset, (time, normalizer, version)) in events.iter().enumerate() {
            let expected = i128::from(segment_start) + (offset + 1) as i128 * i128::from(stride);
            if i128::from(*time) != expected || normalizer.is_empty() || version.is_empty() {
                return Err(Mismatch.into());
            }
            if start < *time && *time <= end {
                normalizers.insert((normalizer, version));
                count += 1;
            }
        }
        if start < segment_start
            || end > segment_end
            || count as i128 * i128::from(stride) != i128::from(end) - i128::from(start)
        {
            return Err(Mismatch.into());
        }
        let segment_id = text(&segment["segment_id"])?;
        let content_hash = text(&segment["content_hash"])?;
        let refs = json!([[segment_id, content_hash]]);
        let proof = json!([
            format!("canonical_fact_count={count}"),
            format!("bar_grid_count={count}"),
            "closed_external_bar=true",
        ]);
        let scope = scope.projection();
        let normalizers = json!(normalizers);
        let manifest = fingerprint(&json!({
            "scope": scope, "segments": refs, "coverage_status": "COMPLETE",
            "proof": proof, "issues": [], "gaps": [],
        }))?;
        let revision = fingerprint(&json!({
            "scope": scope, "manifest": manifest, "segments": refs, "normalizers": normalizers,
            "parent": null, "reason": "EXPLICIT_ACQUISITION",
        }))?;
        let seal = fingerprint(&json!({
            "revision": revision, "manifest": manifest, "checks": BAR_SEAL_CHECKS,
        }))?;
        Ok(Self {
            segment: segment_id.into(),
            content_hash: content_hash.into(),
            normalizers,
            proof,
            manifest,
            revision,
            seal,
        })
    }

    async fn publish(
        &self,
        tx: &Transaction<'_>,
        scope: &Value,
        at: &str,
    ) -> Result<PublishedRevision> {
        let manifest = format!("manifest:{}", self.manifest);
        let revision = format!("market-data-revision:{}", self.revision);
        let seal = format!("seal:{}", self.seal);
        let scope_body = encoded(scope)?;
        let existing = tx.query(
            "SELECT revision_id FROM public.market_data_revision WHERE scope=$1::text::jsonb LIMIT 2",
            &[&scope_body],
        ).await.map_err(|_| Unavailable)?;
        if existing.len() > 1
            || existing
                .first()
                .is_some_and(|row| row.try_get::<_, &str>(0).ok() != Some(revision.as_str()))
        {
            return Err(Mismatch.into());
        }
        put(
            tx,
            Table::Manifest,
            &manifest,
            json!({
                "manifest_id": manifest, "manifest_fingerprint": self.manifest, "scope": scope,
                "complete": true, "coverage_status": "COMPLETE", "proof": self.proof,
                "issues": [], "gaps": [], "created_at": at,
            }),
            &["created_at"],
            &["created_at"],
        )
        .await?;
        put(
            tx,
            Table::ManifestSegment,
            &manifest,
            json!({
                "manifest_id": manifest, "ordinal": 0, "segment_id": self.segment,
                "segment_content_hash": self.content_hash,
            }),
            &[],
            &[],
        )
        .await?;
        put(tx, Table::Revision, &revision, json!({
            "revision_id": revision, "revision_fingerprint": self.revision, "manifest_id": manifest,
            "scope": scope, "parent_revision_id": null, "normalizers": self.normalizers,
            "creation_reason": "EXPLICIT_ACQUISITION", "created_at": at,
        }), &["created_at"], &["created_at"]).await?;
        put(
            tx,
            Table::RevisionSegment,
            &revision,
            json!({
                "revision_id": revision, "ordinal": 0, "segment_id": self.segment,
                "segment_content_hash": self.content_hash,
            }),
            &[],
            &[],
        )
        .await?;
        put(
            tx,
            Table::Seal,
            &revision,
            json!({
                "seal_id": seal, "revision_id": revision, "revision_fingerprint": self.revision,
                "checks": BAR_SEAL_CHECKS, "sealed_at": at,
            }),
            &["sealed_at"],
            &["sealed_at"],
        )
        .await?;
        Ok(PublishedRevision {
            id: revision,
            fingerprint: self.revision.clone(),
            seal_id: seal,
        })
    }
}

#[derive(Clone, Copy)]
enum Table {
    Intent,
    Attempt,
    Outcome,
    Source,
    Session,
    Segment,
    SegmentState,
    Physical,
    Manifest,
    ManifestSegment,
    Revision,
    RevisionSegment,
    Seal,
}

impl Table {
    fn location(self) -> (&'static str, &'static str) {
        match self {
            Self::Intent => ("market_acquisition_intent", "acquisition_id"),
            Self::Attempt => ("market_data_acquisition_attempt", "attempt_id"),
            Self::Outcome => ("market_data_acquisition_attempt_outcome", "attempt_id"),
            Self::Source => ("market_source", "source_id"),
            Self::Session => ("market_capture_session", "capture_session_id"),
            Self::Segment => ("market_ingest_segment", "segment_id"),
            Self::SegmentState => ("market_segment_state_event", "event_id"),
            Self::Physical => ("market_segment_physical_proof", "segment_id"),
            Self::Manifest => ("market_coverage_manifest", "manifest_id"),
            Self::ManifestSegment => ("market_coverage_manifest_segment", "manifest_id"),
            Self::Revision => ("market_data_revision", "revision_id"),
            Self::RevisionSegment => ("market_revision_segment", "revision_id"),
            Self::Seal => ("market_revision_seal", "revision_id"),
        }
    }
}

async fn get(
    tx: &Transaction<'_>,
    table: Table,
    id: &str,
    times: &[&str],
) -> Result<Option<Value>> {
    let (table, key) = table.location();
    let rows = tx.query(&format!(
        "SELECT CASE WHEN octet_length(doc) <= $2 THEN doc END
         FROM (SELECT to_jsonb(t)::text AS doc FROM public.{table} AS t WHERE t.{key}=$1 LIMIT 2) s"),
        &[&id, &(MAX_CATALOG_BYTES as i32)],
    ).await.map_err(|_| Unavailable)?;
    let row = match rows.as_slice() {
        [] => return Ok(None),
        [row] => row,
        _ => return Err(Mismatch.into()),
    };
    let raw = row
        .try_get::<_, Option<&str>>(0)
        .map_err(|_| Mismatch)?
        .ok_or(BudgetExceeded)?;
    let mut record = parse_record(raw.as_bytes(), MAX_CATALOG_BYTES).map_err(|_| Mismatch)?;
    for name in times {
        normalize_utc(&mut record[*name])?;
    }
    Ok(Some(record))
}

async fn put(
    tx: &Transaction<'_>,
    table: Table,
    id: &str,
    mut expected: Value,
    times: &[&str],
    preserve: &[&str],
) -> Result<Value> {
    let (relation, _) = table.location();
    let body = encoded(&expected)?;
    // Catalog tables are immutable. Even an exact retry selects and verifies
    // the original row after the insert, never assumes the conflict is benign.
    tx.execute(
        &format!(
            "INSERT INTO public.{relation}
         SELECT (pg_catalog.jsonb_populate_record(NULL::public.{relation}, $1::text::jsonb)).*
         ON CONFLICT DO NOTHING"
        ),
        &[&body],
    )
    .await
    .map_err(|_| Unavailable)?;
    let actual = get(tx, table, id, times).await?.ok_or(MissingEvidence)?;
    for name in times {
        normalize_utc(&mut expected[*name])?;
    }
    for name in preserve {
        expected[*name] = actual[*name].clone();
    }
    if actual != expected {
        return Err(Mismatch.into());
    }
    Ok(actual)
}

fn formatted(at: OnlyUtcDateTime) -> Result<String> {
    let mut value = json!(at.to_string());
    normalize_utc(&mut value)?;
    Ok(text(&value)?.to_owned())
}

fn encoded(value: &Value) -> Result<String> {
    let bytes = encode_record(value, MAX_CATALOG_BYTES).map_err(|error| match error {
        onlyalpha_json::JsonError::ResourceLimit => BudgetExceeded,
        _ => Mismatch,
    })?;
    String::from_utf8(bytes).map_err(|_| Mismatch.into())
}
