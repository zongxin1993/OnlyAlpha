//! Backtest access to a retained acquisition and its exact sealed market revision.

use onlyalpha_domain::{
    base::OnlyDomainModel,
    market::{OnlyBar, OnlyBarSemantic, OnlyBarType, OnlyBarTypeInput},
};
use onlyalpha_json::{Value, json, parse_record};

use super::{MAX_CATALOG_BYTES, SourceProofError, catalog, fingerprint, publication};
use crate::{
    admission::{AdmissionError as Error, AuthenticatedSubject, CommandId},
    integration,
    storage::{AuthorityTransaction, ClickHouseSettings},
};

type Result<T> = std::result::Result<T, Error>;

fn field<'a>(record: &'a Value, name: &str) -> Result<&'a str> {
    record[name]
        .as_str()
        .filter(|value| !value.is_empty() && value.len() <= 512)
        .ok_or(Error::Invalid)
}

fn proof(error: SourceProofError) -> Error {
    match error {
        SourceProofError::MissingEvidence => Error::MissingEvidence,
        SourceProofError::Mismatch => Error::Corrupt,
        SourceProofError::InvalidRequest => Error::Invalid,
        SourceProofError::Unavailable | SourceProofError::BudgetExceeded => Error::Unavailable,
    }
}

/// 核对这一主体在准确来源角色上的最新授权。调用方另验原 Integration、角色与封存原件。
pub(crate) async fn require_subject_source_grant(
    tx: &AuthorityTransaction<'_, '_>,
    subject: &AuthenticatedSubject,
    source: &Value,
) -> Result<()> {
    let id = CommandId::parse(field(source, "integration_id")?)?;
    let revision = field(source, "integration_revision_fingerprint")?;
    if !super::is_digest(revision) {
        return Err(Error::Invalid);
    }
    let source_id = field(source, "source_id")?;
    let environment = field(source, "environment")?;
    let instrument = field(source, "instrument_id")?;
    let params: &[&(dyn tokio_postgres::types::ToSql + Sync)] = &[
        &tx.semantic_store(),
        &subject.id(),
        &id.as_str(),
        &revision,
        &source_id,
        &environment,
        &instrument,
    ];
    // Same scope and lock key as the issuance trigger. Read the latest decision
    // in a separate READ COMMITTED statement after acquiring the barrier.
    tx.sql()
        .query_one(
            "SELECT pg_advisory_xact_lock_shared(hashtextextended(jsonb_build_array(
           'onlyalpha.backtest-source',$1::text::uuid,$2::text,$3::text::uuid,$4::text,
           $5::text,$6::text,$7::text,'BACKTEST_PREPARATION')::text,0))",
            params,
        )
        .await
        .map_err(|_| Error::Unavailable)?;
    let allowed = tx.sql().query_opt(
        "SELECT a.authorized FROM public.backtest_source_authorization a
         JOIN public.backtest_deployment_issuer i ON (i.semantic_store_id,i.login_oid,i.login_name,i.subject_id)
             =(a.semantic_store_id,a.issuer_oid,a.issuer_login,a.issuer_subject)
         WHERE a.semantic_store_id=$1::text::uuid AND a.subject_id=$2 AND a.integration_id=$3::text::uuid
           AND a.integration_revision=$4 AND a.source_id=$5 AND a.environment=$6 AND a.instrument_id=$7
           AND a.purpose='BACKTEST_PREPARATION' ORDER BY a.revision DESC LIMIT 1", params,
    ).await.map_err(|_| Error::Unavailable)?;
    if !allowed.is_some_and(|row| row.get::<_, bool>(0)) {
        return Err(Error::Denied);
    }
    Ok(())
}

async fn require_source_grant(
    tx: &AuthorityTransaction<'_, '_>,
    subject: &AuthenticatedSubject,
    source: &Value,
    active: bool,
) -> Result<Value> {
    require_subject_source_grant(tx, subject, source).await?;
    let id = CommandId::parse(field(source, "integration_id")?)?;
    let revision = field(source, "integration_revision_fingerprint")?;
    let publication = if !active {
        integration::verify_revision(tx.sql(), tx.semantic_store(), &id, revision).await?
    } else {
        integration::active_publication(tx, &id, revision).await?
    };
    let original = &publication["publication"];
    let profile = &original["installation"]["profile"];
    if original["type_id"] != field(source, "expected_type_id")?
        || profile["source_id"] != source["source_id"]
        || profile["environment"] != source["environment"]
        || (original["type_id"] == integration::USDM_CONTRACT_TYPE
            && source["instrument_id"] != integration::USDM_INSTRUMENT)
    {
        return Err(Error::Denied);
    }
    if active {
        integration::verify_installed(tx.semantic_store(), &publication)?;
    }
    Ok(publication)
}

struct SelectedRevision {
    acquisition: String,
    scope: Value,
    start_index: usize,
    count: usize,
}

async fn recorded_selection(
    tx: &AuthorityTransaction<'_, '_>,
    source: &Value,
    publication: &Value,
) -> Result<SelectedRevision> {
    let revision = field(source, "market_data_revision_fingerprint")?;
    if !super::is_digest(revision) {
        return Err(Error::Invalid);
    }
    let integration = field(source, "integration_id")?;
    let configuration = field(source, "integration_revision_fingerprint")?;
    let rows = tx
        .sql()
        .query(
            "SELECT p.acquisition_id,p.capability,p.object_manifest::text,
                CASE WHEN octet_length(r.scope::text)<=$4 THEN r.scope::text END,
                a.attempt_id,a.attempt_number,a.identity_version
         FROM public.market_acquisition_source_origin p
         JOIN public.market_data_acquisition_attempt a USING(acquisition_id)
         JOIN public.market_data_acquisition_attempt_outcome o USING(attempt_id)
         JOIN public.market_data_revision r USING(revision_id)
         WHERE p.integration_id=$1::text::uuid AND p.integration_revision=$2
           AND r.revision_fingerprint=$3 AND o.outcome='COMPLETE'
           AND o.detail='EXACT_MARKET_DATA_SEALED' LIMIT 2",
            &[
                &integration,
                &configuration,
                &revision,
                &(MAX_CATALOG_BYTES as i32),
            ],
        )
        .await
        .map_err(|_| Error::Unavailable)?;
    let row = match rows.as_slice() {
        [] => return Err(Error::Denied),
        [row] => row,
        _ => return Err(Error::Corrupt),
    };
    let acquisition: String = row.get(0);
    let capability: &str = row.get(1);
    let manifest = parse_record(row.get::<_, &str>(2).as_bytes(), MAX_CATALOG_BYTES)
        .map_err(|_| Error::Corrupt)?;
    let scope = parse_record(
        row.get::<_, Option<&str>>(3)
            .ok_or(Error::Corrupt)?
            .as_bytes(),
        MAX_CATALOG_BYTES,
    )
    .map_err(|_| Error::Corrupt)?;
    let attempt: &str = row.get(4);
    let occurrence: i32 = row.get(5);
    let attempt_hash =
        fingerprint(&json!({"acquisition_id":acquisition,"attempt_number":occurrence}))
            .map_err(proof)?;
    if attempt != format!("acquisition-attempt:{attempt_hash}")
        || occurrence < 1
        || row.get::<_, i16>(6) != 2
    {
        return Err(Error::Corrupt);
    }
    let binding = fingerprint(&json!([
        capability,
        tx.semantic_store(),
        integration,
        configuration,
        manifest
    ]))
    .map_err(proof)?;
    if scope["bar_construction"]["plan"]["integration_revision_fingerprint"] != binding
        || scope["instrument_id"] != source["instrument_id"]
    {
        return Err(Error::Denied);
    }
    if source["expected_type_id"] == integration::USDM_CONTRACT_TYPE {
        let installation = &publication["publication"]["installation"];
        if capability != onlyalpha_wasm_host::frozen_source::EXECUTION_WORLD
            || manifest != installation["configuration"]["objects"]
            || scope
                != super::acquisition::contract_scope(installation, &binding)
                    .map_err(|_| Error::Corrupt)?
        {
            return Err(Error::Corrupt);
        }
    }
    let confirmed = publication::original_archive_revision(tx, &scope, &binding, &acquisition)
        .await
        .map_err(|error| match error {
            publication::PublicationError::Source(error) => proof(error),
            _ => Error::Unavailable,
        })?;
    if confirmed != revision {
        return Err(Error::Corrupt);
    }
    let semantic =
        OnlyBarSemantic::from_record(&source["bar_semantic"]).map_err(|_| Error::Invalid)?;
    let bar_type = OnlyBarType::new(OnlyBarTypeInput {
        instrument_id: field(source, "instrument_id")?
            .parse()
            .map_err(|_| Error::Invalid)?,
        semantic,
    })
    .map_err(|_| Error::Invalid)?;
    if fingerprint(&bar_type.to_record()).map_err(proof)?
        != scope["bar_type"].as_str().ok_or(Error::Corrupt)?
    {
        return Err(Error::Conflict);
    }
    let grid = catalog::Scope::parse(&scope).map_err(proof)?;
    let (first, last, stride) = grid.grid();
    let start = source["start_ns"].as_i64().ok_or(Error::Invalid)?;
    let end = source["end_ns"].as_i64().ok_or(Error::Invalid)?;
    let offset = i128::from(start) - i128::from(first);
    let width = i128::from(end) - i128::from(start);
    let step = i128::from(stride);
    if start < first || end > last || width <= 0 || offset % step != 0 || width % step != 0 {
        return Err(Error::Invalid);
    }
    Ok(SelectedRevision {
        acquisition,
        scope,
        start_index: usize::try_from(offset / step).map_err(|_| Error::Invalid)?,
        count: usize::try_from(width / step).map_err(|_| Error::Invalid)?,
    })
}

/// List sealed candidates for an already authorized source and instrument. The caller pins
/// a returned fingerprint explicitly when preparing or reading a backtest.
pub(crate) async fn list_recorded_revisions(
    tx: &AuthorityTransaction<'_, '_>,
    subject: &AuthenticatedSubject,
    body: &Value,
) -> Result<Value> {
    use crate::admission::exact_fields;
    exact_fields(body, &["source", "after", "limit"])?;
    let source = &body["source"];
    exact_fields(
        source,
        &[
            "integration_id",
            "integration_revision_fingerprint",
            "expected_type_id",
            "source_id",
            "environment",
            "instrument_id",
        ],
    )?;
    require_source_grant(tx, subject, source, false).await?;
    let after = match &body["after"] {
        Value::Null => "",
        Value::String(pin) if super::is_digest(pin) => pin.as_str(),
        _ => return Err(Error::Invalid),
    };
    let limit = body["limit"]
        .as_i64()
        .filter(|n| (1..=32).contains(n))
        .ok_or(Error::Invalid)?;
    let rows=tx.sql().query(
        "SELECT r.revision_fingerprint,intent.acquisition_id,s.seal_id,r.scope->>'start_ns',r.scope->>'end_ns',r.scope->>'bar_type'
         FROM public.market_acquisition_source_origin p
         JOIN public.market_acquisition_intent intent USING(acquisition_id)
         JOIN public.market_data_acquisition_attempt a USING(acquisition_id)
         JOIN public.market_data_acquisition_attempt_outcome o USING(attempt_id)
         JOIN public.market_data_revision r ON r.revision_id=o.revision_id AND r.scope=intent.requested_scope
         JOIN public.market_revision_seal s ON s.revision_id=r.revision_id AND s.revision_fingerprint=r.revision_fingerprint
         WHERE p.integration_id=$1::text::uuid AND p.integration_revision=$2 AND r.scope->>'instrument_id'=$3
           AND r.revision_fingerprint>$4 AND o.outcome='COMPLETE' AND o.detail='EXACT_MARKET_DATA_SEALED'
         ORDER BY r.revision_fingerprint LIMIT $5",
        &[&field(source,"integration_id")?, &field(source,"integration_revision_fingerprint")?,
          &field(source,"instrument_id")?,&after,&(limit+1)]
    ).await.map_err(|_|Error::Unavailable)?;
    let mut items = Vec::new();
    for row in rows.iter().take(limit as usize) {
        let revision: &str = row.try_get(0).map_err(|_| Error::Corrupt)?;
        if !super::is_digest(revision)
            || items
                .last()
                .is_some_and(|last: &Value| last["market_data_revision_fingerprint"] == revision)
        {
            return Err(Error::Corrupt);
        }
        let cell = |i: usize| row.try_get::<_, &str>(i).map_err(|_| Error::Corrupt);
        let start = cell(3)?.parse::<i64>().map_err(|_| Error::Corrupt)?;
        let end = cell(4)?.parse::<i64>().map_err(|_| Error::Corrupt)?;
        items.push(json!({"market_data_revision_fingerprint":revision,"acquisition_id":cell(1)?,"seal_id":cell(2)?,
            "start_ns":start,"end_ns":end,"bar_type":cell(5)?}));
    }
    let next = if rows.len() > limit as usize {
        items.last().ok_or(Error::Corrupt)?["market_data_revision_fingerprint"].clone()
    } else {
        Value::Null
    };
    let totals=tx.sql().query_one(
        "SELECT count(DISTINCT p.acquisition_id),count(DISTINCT a.attempt_id),count(DISTINCT s.seal_id)
         FROM public.market_acquisition_source_origin p JOIN public.market_acquisition_intent intent USING(acquisition_id)
         LEFT JOIN public.market_data_acquisition_attempt a USING(acquisition_id)
         LEFT JOIN public.market_data_acquisition_attempt_outcome o USING(attempt_id)
         LEFT JOIN public.market_revision_seal s ON s.revision_id=o.revision_id
         WHERE p.integration_id=$1::text::uuid AND p.integration_revision=$2
             AND intent.requested_scope->>'instrument_id'=$3",
        &[&field(source,"integration_id")?,&field(source,"integration_revision_fingerprint")?,&field(source,"instrument_id")?]
    ).await.map_err(|_|Error::Unavailable)?;
    Ok(
        json!({"revisions":items,"next_after":next,"activity":{"acquisitions":totals.get::<_,i64>(0),
        "attempts":totals.get::<_,i64>(1),"seals":totals.get::<_,i64>(2)}}),
    )
}

pub(crate) async fn authorize_backtest_source(
    tx: &AuthorityTransaction<'_, '_>,
    subject: &AuthenticatedSubject,
    source: &Value,
) -> Result<()> {
    let original = require_source_grant(tx, subject, source, source.get("kind").is_none()).await?;
    if source.get("kind").is_some() {
        let selected = recorded_selection(tx, source, &original).await?;
        let scope = catalog::Scope::parse(&selected.scope).map_err(proof)?;
        catalog::Catalog::new(tx)
            .load(field(source, "market_data_revision_fingerprint")?, &scope)
            .await
            .map_err(proof)?;
    }
    Ok(())
}

pub(crate) async fn check_backtest_source_access(
    tx: &AuthorityTransaction<'_, '_>,
    subject: &AuthenticatedSubject,
    source: &Value,
) -> Result<()> {
    let original = require_source_grant(tx, subject, source, false).await?;
    if source.get("kind").is_some() {
        recorded_selection(tx, source, &original).await?;
    }
    Ok(())
}

pub(crate) struct RecordedBars {
    pub(crate) bars: Vec<OnlyBar>,
    pub(crate) fact_ids: Vec<String>,
    pub(crate) evidence: Value,
}

/// Reopen the complete sealed scope and verify its actual segments before slicing the requested grid.
pub(crate) async fn select_recorded_bars(
    tx: &AuthorityTransaction<'_, '_>,
    subject: &AuthenticatedSubject,
    source: &Value,
) -> Result<RecordedSelection> {
    if source["kind"] != "RECORDED_REVISION" {
        return Err(Error::Invalid);
    }
    let original = require_source_grant(tx, subject, source, false).await?;
    let selected = recorded_selection(tx, source, &original).await?;
    let cut = super::load_catalog(
        tx,
        field(source, "market_data_revision_fingerprint")?,
        &selected.scope,
    )
    .await
    .map_err(proof)?;
    Ok(RecordedSelection { selected, cut })
}

pub(crate) struct RecordedSelection {
    selected: SelectedRevision,
    cut: super::FrozenCatalog,
}

impl RecordedSelection {
    pub(crate) async fn read(self) -> Result<RecordedBars> {
        let Self { selected, cut } = self;
        let clickhouse = ClickHouseSettings::from_env().map_err(Error::Configuration)?;
        let frozen = super::read_catalog(cut, &clickhouse).await.map_err(proof)?;
        let end = selected
            .start_index
            .checked_add(selected.count)
            .ok_or(Error::Corrupt)?;
        let range = selected.start_index..end;
        Ok(RecordedBars {
            bars: frozen
                .bars
                .get(range.clone())
                .ok_or(Error::Corrupt)?
                .to_vec(),
            fact_ids: frozen.fact_ids.get(range).ok_or(Error::Corrupt)?.to_vec(),
            evidence: json!({"acquisition_id":selected.acquisition,"catalog":frozen.evidence(),"segments":frozen.segments()}),
        })
    }
}
