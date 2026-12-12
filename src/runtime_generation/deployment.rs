//! Backtest release authorization by the separately provisioned deployment login.
use std::path::Path;

use onlyalpha_json::{Value, json};

use crate::{
    admission::AuthenticatedSubject,
    storage::{AuthoritySession, AuthorityTransaction, uuid4},
};
use super::{Access, BACKTEST_PROFILE, Directory, Error, Result, RuntimeGenerations, require_digest, text};

const PURPOSE: &str = "BACKTEST_PREPARATION";

struct Issuer {
    session: AuthoritySession,
    subject: AuthenticatedSubject,
    namespace: String,
}

impl Issuer {
    async fn connect() -> Result<Self> {
        let directory = Directory::open(Path::new("/run/onlyalpha-deployment"))?;
        directory.require_private()?;
        let bytes = directory.read("issuer.json", Access::Record, 16 * 1024)?;
        let config = onlyalpha_json::parse_record(&bytes, 16 * 1024).map_err(|_| Error::Invalid)?;
        if config.as_object().is_none_or(|values| values.len() != 4) {
            return Err(Error::Invalid);
        }
        let namespace = text(&config, "semantic_store_id")?;
        if !uuid4(namespace) { return Err(Error::Invalid); }
        let subject = AuthenticatedSubject::from_authenticated_identity(text(&config, "subject")?)
            .map_err(|_| Error::Invalid)?;
        let session = AuthoritySession::connect_deployment(
            text(&config, "dsn")?, text(&config, "database")?, namespace,
        ).await?;
        Ok(Self { session, subject, namespace: namespace.to_owned() })
    }
}

async fn require_issuer(tx: &AuthorityTransaction<'_, '_>, subject: &AuthenticatedSubject) -> Result<()> {
    tx.sql().query_one(
        "SELECT pg_advisory_xact_lock_shared(hashtextextended('onlyalpha.backtest-issuer:' || $1::text,0))",
        &[&tx.semantic_store()],
    ).await.map_err(|_| Error::Unavailable)?;
    let permitted: bool = tx.sql().query_one(
        "SELECT EXISTS (SELECT FROM public.backtest_deployment_issuer i JOIN pg_roles p ON p.oid=i.login_oid
            WHERE i.semantic_store_id=$1::text::uuid AND i.subject_id=$2 AND i.enabled
              AND i.login_name=session_user AND p.rolname=session_user AND p.rolcanlogin
              AND current_user=session_user AND system_user IS NOT NULL)",
        &[&tx.semantic_store(), &subject.id()],
    ).await.map_err(|_| Error::Unavailable)?.get(0);
    permitted.then_some(()).ok_or(Error::UnauthorizedIssuer)
}

pub(super) async fn lock_release(tx: &AuthorityTransaction<'_, '_>, fingerprint: &str) -> Result<()> {
    require_digest(fingerprint)?;
    tx.sql().query_one(
        "SELECT pg_advisory_xact_lock(hashtextextended('onlyalpha.backtest-release:' || $1::text,0))",
        &[&fingerprint],
    ).await.map_err(|_| Error::Unavailable)?;
    Ok(())
}

/// Historical credentials are valid for their original operation after revocation.
pub(crate) async fn require_issued(tx: &AuthorityTransaction<'_, '_>, release: &Value) -> Result<()> {
    let namespace = tx.semantic_store();
    if release["semantic_store_id"] != namespace || release["purpose"] != PURPOSE
        || release["profile"] != BACKTEST_PROFILE {
        return Err(Error::Corrupt);
    }
    let valid: bool = tx.sql().query_one(
        "SELECT EXISTS (SELECT FROM public.backtest_release_issuance a
            JOIN public.backtest_deployment_issuer i ON
                (i.semantic_store_id,i.login_oid,i.login_name,i.subject_id)
                =(a.semantic_store_id,a.issuer_oid,a.issuer_login,a.issuer_subject)
            WHERE a.semantic_store_id=$1::text::uuid AND a.purpose=$2 AND a.profile=$3
              AND a.release_fingerprint=$4 AND a.generation_fingerprint=$5)",
        &[&namespace,&PURPOSE,&BACKTEST_PROFILE,&text(release,"release_manifest_fingerprint")?,
          &text(release,"runtime_generation_fingerprint")?],
    ).await.map_err(|_| Error::Unavailable)?.get(0);
    valid.then_some(()).ok_or(Error::Missing)
}

pub(super) async fn issue(root: &Path, generation: &str) -> Result<Value> {
    let Issuer { mut session, namespace, subject } = Issuer::connect().await?;
    let owner = RuntimeGenerations::open(root, &namespace)?;
    let hold = session.durable(async |tx| {
        require_issuer(tx, &subject).await?;
        let hold = owner.issue_backtest_release(generation)?;
        let fingerprint = text(hold.manifest(), "release_manifest_fingerprint")?;
        lock_release(tx, fingerprint).await?;
        hold.publish()?;
        tx.sql().execute(
            "INSERT INTO public.backtest_release_issuance
                (semantic_store_id,purpose,profile,release_fingerprint,generation_fingerprint)
             VALUES ($1::text::uuid,$2,$3,$4,$5)
             ON CONFLICT (semantic_store_id,purpose,release_fingerprint) DO NOTHING",
            &[&namespace,&PURPOSE,&BACKTEST_PROFILE,&fingerprint,&generation],
        ).await.map_err(|_| Error::Unavailable)?;
        require_issued(tx, hold.manifest()).await?;
        // The journal guard stays alive through the actual PostgreSQL commit.
        Ok::<_, Error>(hold)
    }).await?;
    Ok(hold.manifest().clone())
}

async fn source_operation_lock(tx: &AuthorityTransaction<'_, '_>, operation: &str) -> Result<()> {
    if !uuid4(operation) { return Err(Error::Invalid); }
    tx.sql().query_one(
        "SELECT pg_advisory_xact_lock(hashtextextended('onlyalpha.backtest-source-operation:' || $1::text,0))",
        &[&operation],
    ).await.map_err(|_| Error::Unavailable)?;
    Ok(())
}

async fn source_receipt(tx: &AuthorityTransaction<'_, '_>, operation: &str) -> Result<Option<Value>> {
    let row = tx.sql().query_opt(
        "SELECT a.subject_id,a.integration_id::text,a.integration_revision,a.source_id,a.environment,
                a.instrument_id,a.purpose,a.authorized,a.revision,a.issuer_subject,a.issuer_login::text
         FROM public.backtest_source_authorization a JOIN public.backtest_deployment_issuer i
           ON (i.semantic_store_id,i.login_oid,i.login_name,i.subject_id) =
              (a.semantic_store_id,a.issuer_oid,a.issuer_login,a.issuer_subject)
         WHERE a.semantic_store_id=$1::text::uuid AND a.operation_id=$2::text::uuid",
        &[&tx.semantic_store(), &operation],
    ).await.map_err(|_| Error::Unavailable)?;
    let Some(row) = row else { return Ok(None); };
    if row.get::<_, &str>(6) != PURPOSE {
        return Err(Error::Corrupt);
    }
    Ok(Some(json!({
        "semantic_store_id":tx.semantic_store(), "operation_id":operation,
        "subject":row.get::<_,&str>(0), "integration_id":row.get::<_,&str>(1),
        "integration_revision_fingerprint":row.get::<_,&str>(2), "source_id":row.get::<_,&str>(3),
        "environment":row.get::<_,&str>(4),"instrument_id":row.get::<_,&str>(5),"purpose":PURPOSE,
        "authorized":row.get::<_,bool>(7),"revision":row.get::<_,i64>(8),
        "issuer_subject":row.get::<_,&str>(9),"issuer_login":row.get::<_,&str>(10)
    })))
}

pub(super) async fn observe_source(
    tx: &AuthorityTransaction<'_, '_>, operation: &str, subject: &AuthenticatedSubject,
) -> Result<Value> {
    source_operation_lock(tx, operation).await?;
    source_receipt(tx, operation).await?
        .filter(|record| record["subject"] == subject.id()).ok_or(Error::Missing)
}

pub(super) async fn set_source(
    operation: &str, beneficiary: &str, integration: &str, revision: &str,
    selection: [&str; 3], authorized: bool,
) -> Result<Value> {
    if !uuid4(operation) || !uuid4(integration) { return Err(Error::Invalid); }
    require_digest(revision)?;
    let [source, environment, instrument] = selection;
    if selection.iter().any(|v| v.is_empty() || v.len() > 512 || v.trim() != *v) {
        return Err(Error::Invalid);
    }
    let beneficiary = AuthenticatedSubject::from_authenticated_identity(beneficiary)
        .map_err(|_| Error::Invalid)?;
    let Issuer { mut session, namespace, subject } = Issuer::connect().await?;
    session.durable(async |tx| {
        require_issuer(tx, &subject).await?;
        source_operation_lock(tx, operation).await?;
        if let Some(original) = source_receipt(tx, operation).await? {
            if original["subject"] != beneficiary.id() || original["integration_id"] != integration
                || original["integration_revision_fingerprint"] != revision || original["authorized"] != authorized
                || original["source_id"] != source || original["environment"] != environment
                || original["instrument_id"] != instrument || original["issuer_subject"] != subject.id() {
                return Err(Error::CommandConflict);
            }
            return Ok(original);
        }
        tx.sql().execute(
            "INSERT INTO public.backtest_source_authorization
                (semantic_store_id,operation_id,subject_id,integration_id,integration_revision,source_id,
                 environment,instrument_id,purpose,authorized)
             VALUES ($1::text::uuid,$2::text::uuid,$3,$4::text::uuid,$5,$6,$7,$8,$9,$10)",
            &[&namespace,&operation,&beneficiary.id(),&integration,&revision,&source,&environment,&instrument,&PURPOSE,&authorized],
        ).await.map_err(|_| Error::Unavailable)?;
        source_receipt(tx, operation).await?.ok_or(Error::Corrupt)
    }).await
}
