//! Immutable data-source configuration and its original publication commands.
mod frozen;
mod history;
pub(crate) use frozen::FrozenInstallation;
pub(crate) use history::HISTORY_WORLD;

use onlyalpha_json::{Value, json, parse_record};
use tokio_postgres::Transaction;

use crate::{
    admission::{AdmissionError as Error, AdmissionService, AuthenticatedSubject, CommandId},
    storage::{
        AuthoritySession, AuthorityTransaction, canonical, insert_command, insert_receipt,
        protected_files::{ProtectedDirectory, ProtectedFileError, read_bounded},
        stamp,
    },
};

pub(crate) const SPOT_TYPE: &str = "binance.spot.market_data";
pub(crate) const USDM_CONTRACT_TYPE: &str = "binance.usdm.contract.archive";
pub(crate) const USDM_INSTRUMENT: &str = "BTCUSDT-PERP.BINANCE";

pub(crate) fn is_usdm_archive(id: &str) -> bool {
    id.starts_with("binance.usdm.")
}

// 成交柱使用独立的 Integration。MARK、INDEX 和资金费属于其下的独立参考角色。
// 其他安装继续使用各自的插件配置与来源身份。
fn verify_bar_installation(type_id: &str, installation: &Value) -> Result<()> {
    let profile = &installation["profile"];
    let source = profile["source_id"].as_str();
    if !is_usdm_archive(type_id) && !source.is_some_and(is_usdm_archive) {
        return Ok(());
    }
    let declaration = &profile["frozen_scope"];
    let config = &installation["configuration"];
    if type_id != USDM_CONTRACT_TYPE
        || source != Some(USDM_CONTRACT_TYPE)
        || installation["descriptor"]["plugin_id"] != "onlyalpha-data-source-binance"
        || config["schema_version"] != 3
        || config["environment"] != "GLOBAL"
        || profile["market"] != "USDM"
        || profile["environment"] != "GLOBAL"
        || profile["historical_trade_minutes"] != json!([1])
        || declaration["market"] != "USDM"
        || declaration["source_definition"] != "BINANCE_USDM_1M_LAST_RAW"
        || declaration["primary_object_role"] != "archive"
    {
        return Err(Error::Conflict);
    }
    crate::admission::exact_fields(&config["objects"], &["archive", "checksum", "instrument"])
}

type Result<T> = std::result::Result<T, Error>;
const CREATE: &str = "CREATE_INTEGRATION";
const PUBLISH: &str = "PUBLISH_INTEGRATION_REVISION";
const DISABLE: &str = "SET_INTEGRATION_LIFECYCLE";

fn file_error(error: ProtectedFileError) -> Error {
    match error {
        ProtectedFileError::Missing => Error::MissingEvidence,
        ProtectedFileError::Unavailable => Error::Unavailable,
        _ => Error::Corrupt,
    }
}

fn read(dir: &ProtectedDirectory, name: &str, limit: usize) -> Result<Vec<u8>> {
    let mut file = dir.open_file(name).map_err(file_error)?;
    let bytes = read_bounded(&mut file, limit).map_err(file_error)?;
    dir.verify_file(name, &file).map_err(file_error)?;
    Ok(bytes)
}

fn command_hash(
    subject: &AuthenticatedSubject,
    namespace: &str,
    kind: &str,
    body: &Value,
) -> Result<String> {
    Ok(canonical(&json!([
        "ONLYALPHA_SPOT_INTEGRATION_COMMAND_V1",
        namespace,
        subject.id(),
        kind,
        body
    ]))?
    .1)
}

async fn original(
    tx: &Transaction<'_>,
    command: &CommandId,
    kind: &str,
    intent: &str,
    outcome_kind: &str,
) -> Result<Option<String>> {
    let row = tx
        .query_opt(
            "SELECT a.command_kind,a.command_fingerprint,r.outcome_kind,r.outcome_id,
            a.schema_version,r.schema_version FROM public.product_command_admission a LEFT JOIN
            public.product_command_receipt r USING (command_id,command_kind,command_fingerprint)
            WHERE command_id=$1::text::uuid",
            &[&command.as_str()],
        )
        .await
        .map_err(|_| Error::Unavailable)?;
    let Some(row) = row else { return Ok(None) };
    if row.get::<_, &str>(0) != kind || row.get::<_, &str>(1) != intent {
        return Err(Error::Conflict);
    }
    if row.get::<_, Option<&str>>(2) != Some(outcome_kind)
        || row.get::<_, i16>(4) != 1
        || row.get::<_, Option<i16>>(5) != Some(1)
    {
        return Err(Error::Corrupt);
    }
    Ok(Some(row.get::<_, Option<String>>(3).ok_or(Error::Corrupt)?))
}

fn integration_id(body: &Value) -> Result<CommandId> {
    CommandId::parse(body["integration_id"].as_str().ok_or(Error::Invalid)?)
}

async fn lock_integration(tx: &Transaction<'_>, id: &CommandId) -> Result<()> {
    tx.query_opt("SELECT integration_id FROM public.integration WHERE integration_id=$1::text::uuid FOR UPDATE",
        &[&id.as_str()]).await.map_err(|_|Error::Unavailable)?.ok_or(Error::MissingEvidence)?;
    Ok(())
}

async fn head(tx: &Transaction<'_>, id: &CommandId) -> Result<(String, Option<String>)> {
    let row = tx
        .query_opt(
            "SELECT lifecycle_state,current_revision_fingerprint FROM public.integration
        WHERE integration_id=$1::text::uuid",
            &[&id.as_str()],
        )
        .await
        .map_err(|_| Error::Unavailable)?
        .ok_or(Error::MissingEvidence)?;
    Ok((row.get(0), row.get(1)))
}

async fn source_type(
    settings: &crate::storage::PostgresSettings,
    id: &CommandId,
) -> Result<String> {
    let mut session = AuthoritySession::connect(settings).await?;
    session
        .control_snapshot(async |tx| {
            let row = tx
                .sql()
                .query_opt(
                    "SELECT type_id FROM public.integration WHERE integration_id=$1::text::uuid",
                    &[&id.as_str()],
                )
                .await
                .map_err(|_| Error::Unavailable)?
                .ok_or(Error::Denied)?;
            Ok(row.get(0))
        })
        .await
}

impl AdmissionService {
    pub(crate) async fn configure_source(
        &self,
        subject: &AuthenticatedSubject,
        kind: &str,
        body: &Value,
    ) -> Result<Value> {
        let fields: &[&str] = match kind {
            CREATE => &["command_id", "integration_id", "type_id"],
            PUBLISH => &[
                "command_id",
                "integration_id",
                "expected_revision",
                "configuration",
            ],
            DISABLE => &["command_id", "integration_id", "expected_revision"],
            _ => return Err(Error::Invalid),
        };
        crate::admission::exact_fields(body, fields)?;
        let namespace = self.settings.semantic_store();
        let id = integration_id(body)?;
        let type_id = if kind == CREATE {
            body["type_id"].as_str().ok_or(Error::Invalid)?.to_owned()
        } else {
            source_type(&self.settings, &id).await?
        };
        let installation = FrozenInstallation::open(namespace, &type_id)?;
        installation.authorize(subject)?;
        let command = CommandId::parse(body["command_id"].as_str().ok_or(Error::Invalid)?)?;
        let intent = frozen::command_hash(subject, namespace, kind, body)?;
        let outcome_kind = if kind == PUBLISH {
            "INTEGRATION_REVISION"
        } else {
            "INTEGRATION"
        };
        // Compiling and opening three guest worlds is independent of the database write.
        let checked = if kind == PUBLISH {
            let mut observer = AuthoritySession::connect(&self.settings).await?;
            if let Some(prior) = observer
                .control_snapshot(async |authority| {
                    let tx = authority.sql();
                    match original(tx, &command, kind, &intent, outcome_kind).await? {
                        Some(rev) => {
                            Ok::<_, Error>(Some(verify_revision(tx, namespace, &id, &rev).await?))
                        }
                        None => Ok(None),
                    }
                })
                .await?
            {
                return Ok(prior);
            }
            let checked = installation.verify(&body["configuration"])?;
            verify_bar_installation(&type_id, &checked)?;
            Some(checked)
        } else {
            None
        };
        self.with_writer(async |session|session.durable(async |authority|{
            authority.lock_command(&command).await?;
            let tx=authority.sql();
            if let Some(prior)=original(tx,&command,kind,&intent,outcome_kind).await? {
                if kind==PUBLISH {
                    return verify_revision(tx,namespace,&id,&prior).await;
                }
                if prior!=id.as_str(){return Err(Error::Corrupt);}
                head(tx,&id).await?;
                return Ok(json!({"command_id":command.as_str(),"integration_id":id.as_str()}));
            }
            let (at,_)=stamp(tx).await?;
            insert_command(tx,&command,kind,&intent).await?;
            let mut outcome=id.as_str().to_owned();
            if kind==CREATE {
                if tx.execute("INSERT INTO public.integration (integration_id,type_id,display_name,lifecycle_state,created_at,updated_at)
                    VALUES ($1::text::uuid,$2,$2,'ACTIVE',$3::text::timestamptz,$3::text::timestamptz)
                    ON CONFLICT (integration_id) DO NOTHING",&[&id.as_str(),&type_id,&at]).await.map_err(|_|Error::Unavailable)?!=1 {
                    return Err(Error::Conflict);
                }
            } else {
                lock_integration(tx,&id).await?;
                let (state,current)=head(tx,&id).await?;
                if state!="ACTIVE" || json!(current)!=body["expected_revision"] {return Err(Error::Conflict);}
                if kind==DISABLE {
                    tx.execute("UPDATE public.integration SET lifecycle_state='DISABLED',updated_at=$2::text::timestamptz
                        WHERE integration_id=$1::text::uuid",&[&id.as_str(),&at]).await.map_err(|_|Error::Unavailable)?;
                } else {
                    let checked=checked.as_ref().ok_or(Error::Corrupt)?;
                    let version:i32=tx.query_one("SELECT coalesce(max(revision_sequence),0)+1 FROM public.integration_revision
                        WHERE integration_id=$1::text::uuid",&[&id.as_str()]).await.map_err(|_|Error::Unavailable)?.get(0);
                    let record=json!({"schema_version":2,"contract":"ONLYALPHA_DATA_SOURCE_PUBLICATION_V2",
                        "type_id":type_id,"semantic_store_id":namespace,"author":subject.id(),"command":body,
                        "sequence":version,"installation":checked});
                    let current_installation=FrozenInstallation::open(namespace,&type_id)?;
                    current_installation.authorize(subject)?;
                    current_installation.verify_original(&record)?;
                    let (config,revision)=canonical(&record)?;
                    let (descriptor,descriptor_fp)=canonical(&checked["descriptor"])?;
                    let config_fp=canonical(&checked["configuration"])?.1;
                    let no_secrets=canonical(&json!([]))?.1;
                    tx.execute("INSERT INTO public.integration_revision (revision_fingerprint,integration_id,revision_sequence,type_id,
                        type_descriptor_fingerprint,type_descriptor_document,configuration_fingerprint,configuration_document,
                        runtime_configuration_fingerprint,secret_binding_fingerprint,created_at)
                        VALUES ($1,$2::text::uuid,$3,$4,$5,$6::text::json,$1,$7::text::json,$8,$9,$10::text::timestamptz)",
                        &[&revision,&id.as_str(),&version,&type_id,&descriptor_fp,&descriptor,&config,&config_fp,&no_secrets,&at])
                        .await.map_err(|_|Error::Unavailable)?;
                    tx.execute("UPDATE public.integration SET current_revision_fingerprint=$2,updated_at=$3::text::timestamptz
                        WHERE integration_id=$1::text::uuid",&[&id.as_str(),&revision,&at]).await.map_err(|_|Error::Unavailable)?;
                    outcome=revision;
                }
            }
            insert_receipt(tx,&command,kind,&intent,outcome_kind,&outcome,&at).await?;
            if kind==PUBLISH {return verify_revision(tx,namespace,&id,&outcome).await;}
            Ok(json!({"command_id":command.as_str(),"integration_id":id.as_str()}))
        }).await).await
    }

    pub(crate) async fn observe_source_publication(
        &self,
        subject: &AuthenticatedSubject,
        body: &Value,
    ) -> Result<Value> {
        crate::admission::exact_fields(
            body,
            &["integration_id", "integration_revision_fingerprint"],
        )?;
        let namespace = self.settings.semantic_store();
        let id = integration_id(body)?;
        FrozenInstallation::open(namespace, &source_type(&self.settings, &id).await?)?
            .authorize(subject)?;
        let revision = body["integration_revision_fingerprint"]
            .as_str()
            .ok_or(Error::Invalid)?;
        let mut session = AuthoritySession::connect(&self.settings).await?;
        session
            .control_snapshot(async |tx| verify_revision(tx.sql(), namespace, &id, revision).await)
            .await
    }
}

pub(crate) async fn verify_revision(
    tx: &Transaction<'_>,
    namespace: &str,
    id: &CommandId,
    revision: &str,
) -> Result<Value> {
    let row=tx.query_opt("SELECT configuration_document::text,type_descriptor_document::text,revision_sequence,
        configuration_fingerprint,type_descriptor_fingerprint,runtime_configuration_fingerprint,secret_binding_fingerprint,
        probe_configuration_fingerprint IS NULL AND probe_configuration_document IS NULL
        AND NOT EXISTS (SELECT FROM public.integration_revision_secret_binding s WHERE s.revision_fingerprint=r.revision_fingerprint)
        ,r.type_id FROM public.integration_revision r WHERE integration_id=$1::text::uuid AND revision_fingerprint=$2",
        &[&id.as_str(),&revision]).await.map_err(|_|Error::Unavailable)?.ok_or(Error::MissingEvidence)?;
    let record =
        parse_record(row.get::<_, &str>(0).as_bytes(), 64 * 1024).map_err(|_| Error::Corrupt)?;
    let checked = &record["installation"];
    let body = &record["command"];
    let author = AuthenticatedSubject::from_authenticated_identity(
        record["author"].as_str().ok_or(Error::Corrupt)?,
    )?;
    let command = CommandId::parse(body["command_id"].as_str().ok_or(Error::Corrupt)?)?;
    let (descriptor, descriptor_fp) = canonical(&checked["descriptor"])?;
    let command_digest = match (
        record["schema_version"].as_u64(),
        record["contract"].as_str(),
    ) {
        (Some(1), Some("ONLYALPHA_BINANCE_SPOT_INTEGRATION_V1"))
            if record["type_id"] == SPOT_TYPE =>
        {
            command_hash(&author, namespace, PUBLISH, body)?
        }
        (Some(2), Some("ONLYALPHA_DATA_SOURCE_PUBLICATION_V2")) => {
            verify_bar_installation(row.get(8), checked).map_err(|_| Error::Corrupt)?;
            frozen::command_hash(&author, namespace, PUBLISH, body)?
        }
        _ => return Err(Error::Corrupt),
    };
    if record["type_id"] != row.get::<_, &str>(8)
        || record["semantic_store_id"] != namespace
        || body["integration_id"] != id.as_str()
        || record["sequence"] != row.get::<_, i32>(2)
        || canonical(&record)?.1 != revision
        || row.get::<_, &str>(3) != revision
        || descriptor != row.get::<_, &str>(1)
        || descriptor_fp != row.get::<_, &str>(4)
        || canonical(&checked["configuration"])?.1 != row.get::<_, &str>(5)
        || canonical(&json!([]))?.1 != row.get::<_, &str>(6)
        || !row.get::<_, bool>(7)
        || original(
            tx,
            &command,
            PUBLISH,
            &command_digest,
            "INTEGRATION_REVISION",
        )
        .await?
        .as_deref()
            != Some(revision)
    {
        return Err(Error::Corrupt);
    }
    Ok(
        json!({"integration_id":id.as_str(),"integration_revision_fingerprint":revision,"publication":record}),
    )
}

pub(crate) async fn active_publication(
    tx: &AuthorityTransaction<'_, '_>,
    id: &CommandId,
    revision: &str,
) -> Result<Value> {
    lock_integration(tx.sql(), id).await?;
    observe_active_publication(tx, id, revision).await
}

/// Read-only preflight. A caller granting new work must use active_publication
/// again in its writer transaction to keep the Integration locked until commit.
pub(crate) async fn observe_active_publication(
    tx: &AuthorityTransaction<'_, '_>,
    id: &CommandId,
    revision: &str,
) -> Result<Value> {
    let (state, current) = head(tx.sql(), id).await?;
    if state != "ACTIVE" || current.as_deref() != Some(revision) {
        return Err(Error::Conflict);
    }
    verify_revision(tx.sql(), tx.semantic_store(), id, revision).await
}

/// 仅用于重开已封存的永续参考原件，不能用这个结果创建采集或封存。
pub(crate) async fn recorded_contract(
    tx: &AuthorityTransaction<'_, '_>,
    id: &CommandId,
    revision: &str,
    lock: bool,
) -> Result<Value> {
    if lock {
        lock_integration(tx.sql(), id).await?;
    }
    let (state, current) = head(tx.sql(), id).await?;
    if state != "ACTIVE" || current.is_none() {
        return Err(Error::Conflict);
    }
    let original = verify_revision(tx.sql(), tx.semantic_store(), id, revision).await?;
    let record = &original["publication"];
    let installed = FrozenInstallation::open(tx.semantic_store(), USDM_CONTRACT_TYPE)?;
    installed.verify_reference_replay(record, current.as_deref() != Some(revision))?;
    Ok(original)
}

pub(crate) fn verify_installed(namespace: &str, original: &Value) -> Result<()> {
    let published = &original["publication"];
    if published["schema_version"] == 2 {
        let installed = FrozenInstallation::open(
            namespace,
            published["type_id"].as_str().ok_or(Error::Corrupt)?,
        )?;
        return installed.verify_original(published);
    }
    Err(Error::MissingEvidence)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usdm_bar_installation_excludes_reference_roles_and_wrong_markets() {
        let valid = json!({
            "descriptor":{"plugin_id":"onlyalpha-data-source-binance"},
            "configuration":{"schema_version":3,"environment":"GLOBAL",
                "objects":{"archive":"a".repeat(64),"checksum":"b".repeat(64),"instrument":"c".repeat(64)}},
            "profile":{"source_id":"binance.usdm.contract.archive","environment":"GLOBAL",
                "market":"USDM","historical_trade_minutes":[1],
                "frozen_scope":{"market":"USDM","primary_object_role":"archive",
                "source_definition":"BINANCE_USDM_1M_LAST_RAW"}}
        });
        verify_bar_installation(USDM_CONTRACT_TYPE, &valid).unwrap();
        for id in ["binance.usdm.mark.archive", SPOT_TYPE, "local.market_data"] {
            assert!(verify_bar_installation(id, &valid).is_err());
        }
        for (field, value) in [
            ("/profile/source_id", json!("binance.usdm.index.archive")),
            ("/profile/frozen_scope/market", json!("SPOT")),
            ("/configuration/schema_version", json!(1)),
            ("/configuration/environment", json!("TESTNET")),
            ("/configuration/objects", json!({"funding":"f".repeat(64)})),
        ] {
            let mut wrong = valid.clone();
            *wrong.pointer_mut(field).unwrap() = value;
            assert!(verify_bar_installation(USDM_CONTRACT_TYPE, &wrong).is_err());
        }
    }
}
