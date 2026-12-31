//! Backtest release authorization by the separately provisioned deployment login.
use std::path::Path;

use onlyalpha_json::{Value, json};

use super::{
    BuildEvidence, Directory, Error, LoadedRuntime, Result, RuntimeGenerations, require_digest,
    storage::PinnedFile, text,
};
use crate::{
    admission::AuthenticatedSubject,
    integration::{USDM_CONTRACT_TYPE, USDM_INSTRUMENT, is_usdm_archive},
    storage::{AuthoritySession, AuthorityTransaction, uuid4},
};

const PURPOSE: &str = "BACKTEST_PREPARATION";
const DIRECTORY: &str = "/run/onlyalpha-deployment";

/// 业务和计算进程的文件视图中不得投递签发目录，连空目录和链接也拒绝。
pub(crate) fn require_business_view() -> Result<()> {
    match std::fs::symlink_metadata(DIRECTORY) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        _ => Err(Error::UnauthorizedIssuer),
    }
}

struct Issuer {
    directory: Directory,
    session: AuthoritySession,
    subject: AuthenticatedSubject,
    namespace: String,
    originals: Vec<PinnedFile>,
}

fn verify_originals(originals: &[PinnedFile]) -> Result<()> {
    originals
        .iter()
        .try_for_each(PinnedFile::verify)
        .map_err(|_| Error::UnauthorizedIssuer)
}

impl Issuer {
    async fn connect() -> Result<Self> {
        super::diagnostic::backtest_issuer()?;
        let directory =
            Directory::open(Path::new(DIRECTORY)).map_err(|_| Error::UnauthorizedIssuer)?;
        // 只有两个签发操作使用此入口。先核准当前进程，再读取专用登录。
        let loaded = LoadedRuntime::capture().map_err(|_| Error::UnauthorizedIssuer)?;
        let (mut originals, _) = BuildEvidence::approval(&loaded.build_handoff, None)
            .map_err(|_| Error::UnauthorizedIssuer)?;
        let (bytes, credential) = directory
            .deployed_record("issuer.json", 16 * 1024)
            .map_err(|_| Error::UnauthorizedIssuer)?;
        originals.push(credential);
        let config = onlyalpha_json::parse_record(&bytes, 16 * 1024).map_err(|_| Error::Invalid)?;
        if config.as_object().is_none_or(|values| values.len() != 4) {
            return Err(Error::Invalid);
        }
        let namespace = text(&config, "semantic_store_id")?;
        if !uuid4(namespace) || !super::diagnostic::database_allowed(text(&config, "database")?) {
            return Err(Error::Invalid);
        }
        super::diagnostic::namespace(namespace)?;
        let subject = AuthenticatedSubject::from_authenticated_identity(text(&config, "subject")?)
            .map_err(|_| Error::Invalid)?;
        verify_originals(&originals)?;
        let session = AuthoritySession::connect_deployment(
            text(&config, "dsn")?,
            text(&config, "database")?,
            namespace,
        )
        .await?;
        verify_originals(&originals)?;
        Ok(Self {
            directory,
            originals,
            session,
            subject,
            namespace: namespace.to_owned(),
        })
    }
}

async fn require_issuer(
    tx: &AuthorityTransaction<'_, '_>,
    subject: &AuthenticatedSubject,
) -> Result<()> {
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

pub(super) async fn lock_release(
    tx: &AuthorityTransaction<'_, '_>,
    fingerprint: &str,
) -> Result<()> {
    require_digest(fingerprint)?;
    tx.sql().query_one(
        "SELECT pg_advisory_xact_lock(hashtextextended('onlyalpha.backtest-release:' || $1::text,0))",
        &[&fingerprint],
    ).await.map_err(|_| Error::Unavailable)?;
    Ok(())
}

/// Historical credentials are valid for their original operation after revocation.
pub(crate) async fn require_issued(
    tx: &AuthorityTransaction<'_, '_>,
    release: &Value,
) -> Result<()> {
    verify_recorded_issuance(tx.sql(), tx.semantic_store(), release, None).await
}

// 同一代际和模型允许多份清单。这里仅定位候选，不能替代原件和签发记录的交叉核验。
pub(super) async fn issued_candidate(
    tx: &AuthorityTransaction<'_, '_>,
    generation: &str,
    profile: &str,
) -> Result<String> {
    let rows = tx
        .sql()
        .query(
            "SELECT release_fingerprint FROM public.backtest_release_issuance
             WHERE semantic_store_id=$1::text::uuid AND purpose=$2 AND generation_fingerprint=$3
               AND profile=$4 LIMIT 2",
            &[&tx.semantic_store(), &PURPOSE, &generation, &profile],
        )
        .await
        .map_err(|_| Error::Unavailable)?;
    let pins = rows
        .iter()
        .map(|row| row.try_get::<_, &str>(0))
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|_| Error::Corrupt)?;
    unique_candidate(&pins).map(str::to_owned)
}

fn unique_candidate<'a>(pins: &[&'a str]) -> Result<&'a str> {
    match pins {
        [] => Err(Error::Missing),
        [pin] if super::is_digest(pin) => Ok(pin),
        [_] => Err(Error::Corrupt),
        _ => Err(Error::CommandConflict),
    }
}

#[cfg(test)]
#[test]
fn discovery_requires_exactly_one_issued_candidate() {
    let first = "a".repeat(64);
    let second = "b".repeat(64);
    assert_eq!(unique_candidate(&[]), Err(Error::Missing));
    assert_eq!(unique_candidate(&[&first]), Ok(first.as_str()));
    assert_eq!(unique_candidate(&["invalid"]), Err(Error::Corrupt));
    assert_eq!(
        unique_candidate(&[&first, &second]),
        Err(Error::CommandConflict)
    );
    assert_eq!(
        unique_candidate(&[&second, &first]),
        Err(Error::CommandConflict)
    );
}

pub(super) async fn verify_recorded_issuance(
    tx: &tokio_postgres::Transaction<'_>,
    namespace: &str,
    release: &Value,
    current_issuer: Option<&str>,
) -> Result<()> {
    let profile = super::release::release_profile(release)?;
    if release["semantic_store_id"] != namespace || release["purpose"] != PURPOSE {
        return Err(Error::Corrupt);
    }
    let fingerprint = super::checked_digest(release, "release_manifest_fingerprint")?;
    let valid: bool = tx.query_one(
        "SELECT EXISTS (SELECT FROM public.backtest_release_issuance a
            JOIN public.backtest_deployment_issuer i ON
                (i.semantic_store_id,i.login_oid,i.login_name,i.subject_id)
                =(a.semantic_store_id,a.issuer_oid,a.issuer_login,a.issuer_subject)
            WHERE a.semantic_store_id=$1::text::uuid AND a.purpose=$2 AND a.profile=$3
              AND a.release_fingerprint=$4 AND a.generation_fingerprint=$5
              AND ($6::text IS NULL OR (a.issuer_subject=$6 AND i.enabled AND a.issuer_login=session_user)))",
        &[&namespace,&PURPOSE,&profile,&fingerprint,
          &text(release,"runtime_generation_fingerprint")?, &current_issuer],
    ).await.map_err(|_| Error::Unavailable)?.get(0);
    valid.then_some(()).ok_or(Error::Missing)
}

pub(super) async fn issue(root: &Path, generation: &str, profile: Option<&str>) -> Result<Value> {
    let minute = profile.map(super::minute::Profile::parse).transpose()?;
    let Issuer {
        directory,
        mut session,
        namespace,
        subject,
        originals,
    } = Issuer::connect().await?;
    let owner = RuntimeGenerations::open(root, &namespace)?;
    let hold = session
        .durable(async |tx| {
            require_issuer(tx, &subject).await?;
            verify_originals(&originals)?;
            let selected = owner.select_backtest_release(generation, &directory, minute)?;
            lock_release(tx, selected.fingerprint()?).await?;
            let hold = owner.hold_for_issue(selected)?;
            let fingerprint = text(hold.manifest(), "release_manifest_fingerprint")?;
            let profile = super::release::release_profile(hold.manifest())?;
            hold.publish()?;
            tx.sql()
                .execute(
                    "INSERT INTO public.backtest_release_issuance
                (semantic_store_id,purpose,profile,release_fingerprint,generation_fingerprint)
             VALUES ($1::text::uuid,$2,$3,$4,$5)
             ON CONFLICT (semantic_store_id,purpose,release_fingerprint) DO NOTHING",
                    &[&namespace, &PURPOSE, &profile, &fingerprint, &generation],
                )
                .await
                .map_err(|_| Error::Unavailable)?;
            // A conflict on the content address cannot make another deployment
            // identity the issuer of the existing immutable registration.
            verify_recorded_issuance(
                tx.sql(),
                tx.semantic_store(),
                hold.manifest(),
                Some(subject.id()),
            )
            .await?;
            hold.verify()?;
            verify_originals(&originals)?;
            // The journal guard stays alive through the actual PostgreSQL commit.
            Ok::<_, Error>(hold)
        })
        .await?;
    Ok(hold.manifest().clone())
}

async fn source_operation_lock(tx: &AuthorityTransaction<'_, '_>, operation: &str) -> Result<()> {
    if !uuid4(operation) {
        return Err(Error::Invalid);
    }
    tx.sql().query_one(
        "SELECT pg_advisory_xact_lock(hashtextextended('onlyalpha.backtest-source-operation:' || $1::text,0))",
        &[&operation],
    ).await.map_err(|_| Error::Unavailable)?;
    Ok(())
}

async fn source_receipt(
    tx: &AuthorityTransaction<'_, '_>,
    operation: &str,
) -> Result<Option<Value>> {
    let row = tx.sql().query_opt(
        "SELECT a.subject_id,a.integration_id::text,a.integration_revision,a.source_id,a.environment,
                a.instrument_id,a.purpose,a.authorized,a.revision,a.issuer_subject,a.issuer_login::text
         FROM public.backtest_source_authorization a JOIN public.backtest_deployment_issuer i
           ON (i.semantic_store_id,i.login_oid,i.login_name,i.subject_id) =
              (a.semantic_store_id,a.issuer_oid,a.issuer_login,a.issuer_subject)
         WHERE a.semantic_store_id=$1::text::uuid AND a.operation_id=$2::text::uuid",
        &[&tx.semantic_store(), &operation],
    ).await.map_err(|_| Error::Unavailable)?;
    let Some(row) = row else {
        return Ok(None);
    };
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
    tx: &AuthorityTransaction<'_, '_>,
    operation: &str,
    subject: &AuthenticatedSubject,
) -> Result<Value> {
    source_operation_lock(tx, operation).await?;
    source_receipt(tx, operation)
        .await?
        .filter(|record| record["subject"] == subject.id())
        .ok_or(Error::Missing)
}

/// 四种 USD-M 角色共享原 Integration，各有自己的授权范围与签发候选。
/// 非 USD-M 来源继续由已部署的原政策决定。
fn check_source_role(type_id: &str, [source, environment, instrument]: [&str; 3]) -> Result<()> {
    if !is_usdm_archive(type_id) && !is_usdm_archive(source) {
        return Ok(());
    }
    if type_id != USDM_CONTRACT_TYPE
        || environment != "GLOBAL"
        || instrument != USDM_INSTRUMENT
        || !matches!(
            source,
            USDM_CONTRACT_TYPE
                | "binance.usdm.mark.archive"
                | "binance.usdm.index.archive"
                | "binance.usdm.funding.archive"
        )
    {
        return Err(Error::Invalid);
    }
    Ok(())
}

pub(super) async fn set_source(
    operation: &str,
    beneficiary: &str,
    integration: &str,
    revision: &str,
    selection: [&str; 3],
    authorized: bool,
) -> Result<Value> {
    if !uuid4(operation) || !uuid4(integration) {
        return Err(Error::Invalid);
    }
    require_digest(revision)?;
    let [source, environment, instrument] = selection;
    if selection
        .iter()
        .any(|v| v.is_empty() || v.len() > 512 || v.trim() != *v)
    {
        return Err(Error::Invalid);
    }
    let beneficiary = AuthenticatedSubject::from_authenticated_identity(beneficiary)
        .map_err(|_| Error::Invalid)?;
    let Issuer {
        mut session,
        namespace,
        subject,
        originals,
        ..
    } = Issuer::connect().await?;
    super::diagnostic::business(&namespace, beneficiary.id())?;
    session.durable(async |tx| {
        require_issuer(tx, &subject).await?;
        source_operation_lock(tx, operation).await?;
        verify_originals(&originals)?;
        if let Some(original) = source_receipt(tx, operation).await? {
            if original["subject"] != beneficiary.id() || original["integration_id"] != integration
                || original["integration_revision_fingerprint"] != revision || original["authorized"] != authorized
                || original["source_id"] != source || original["environment"] != environment
                || original["instrument_id"] != instrument || original["issuer_subject"] != subject.id() {
                return Err(Error::CommandConflict);
            }
            verify_originals(&originals)?;
            return Ok(original);
        }
        if authorized {
            // 只读原有列权限。角色原件与唯一封存由同一事务内的签发触发器核对。
            let row = tx.sql().query_opt(
                "SELECT type_id FROM public.integration_revision
                 WHERE integration_id=$1::text::uuid AND revision_fingerprint=$2",
                &[&integration, &revision],
            ).await.map_err(|_| Error::Unavailable)?.ok_or(Error::Missing)?;
            check_source_role(row.get(0), selection)?;
        }
        tx.sql().execute(
            "INSERT INTO public.backtest_source_authorization
                (semantic_store_id,operation_id,subject_id,integration_id,integration_revision,source_id,
                 environment,instrument_id,purpose,authorized)
             VALUES ($1::text::uuid,$2::text::uuid,$3,$4::text::uuid,$5,$6,$7,$8,$9,$10)",
            &[&namespace,&operation,&beneficiary.id(),&integration,&revision,&source,&environment,&instrument,&PURPOSE,&authorized],
        ).await.map_err(|_| Error::Unavailable)?;
        let receipt = source_receipt(tx, operation).await?.ok_or(Error::Corrupt)?;
        verify_originals(&originals)?;
        Ok(receipt)
    }).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usdm_source_roles_require_the_same_contract_integration_and_instrument() {
        for source in [
            "binance.usdm.contract.archive",
            "binance.usdm.mark.archive",
            "binance.usdm.index.archive",
            "binance.usdm.funding.archive",
        ] {
            let scope = [source, "GLOBAL", "BTCUSDT-PERP.BINANCE"];
            check_source_role(USDM_CONTRACT_TYPE, scope).unwrap();
            assert!(check_source_role("binance.spot.market_data", scope).is_err());
            for wrong in [
                [source, "GLOBAL", "BTCUSDT.BINANCE"],
                [source, "TESTNET", "BTCUSDT-PERP.BINANCE"],
            ] {
                assert!(check_source_role(USDM_CONTRACT_TYPE, wrong).is_err());
            }
        }
        for source in [
            "binance.usdm.unknown.archive",
            "binance.spot.market_data.live",
        ] {
            assert!(
                check_source_role(USDM_CONTRACT_TYPE, [source, "GLOBAL", USDM_INSTRUMENT]).is_err()
            );
        }
        // 旧政策仍由候选视图核对，命令解析不增加供应商白名单。
        for id in [
            "binance.spot.market_data",
            "binance.spot.history",
            "local.market_data",
        ] {
            check_source_role(
                id,
                ["binance.spot.market_data.live", "GLOBAL", "BTCUSDT.BINANCE"],
            )
            .unwrap();
        }
    }
}
