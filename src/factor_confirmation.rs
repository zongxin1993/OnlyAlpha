//! Human confirmation and explicit publication of a scoped Agent factor proposal.

mod authoring;
mod observation;
mod proposals;
mod records;

use std::{fmt, ops::AsyncFnOnce, sync::Arc};

use tokio_postgres::Transaction;

use onlyalpha_json::json;

use crate::{
    admission::{AuthenticatedSubject, CommandId},
    storage::{
        AuthoritySession, AuthorityTransaction, ControlWriter, PostgresSettings, PreflightError,
        StorageError,
    },
};
use authoring::{Publish, load_authoring, publish, read_publication, save_draft};
pub(crate) use proposals::ProposalKey;
use proposals::{
    CONFIRM, GRANT, REVOKE, STAGE, grant_for_key, load_confirmation, load_grant, load_snapshot,
    lock_lineage, verified_head, write_grant, write_snapshot,
};
use records::{Intent, Stamp, fingerprint, required_pin, verify_absent};

pub(crate) fn valid_factor_id(id: &str) -> bool {
    id.strip_prefix("private.factor.").is_some_and(|name| {
        name.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
            && name.split(['.', '_', '-']).all(|part| {
                !part.is_empty()
                    && part
                        .bytes()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
            })
    })
}

pub(crate) fn publication_fields() -> std::collections::BTreeSet<String> {
    ["open", "high", "low", "close", "volume"]
        .map(str::to_owned)
        .into_iter()
        .collect()
}

/// Inputs to the Human-authorized, bounded Agent staging grant.
pub struct ProposalGrant {
    pub grant_id: CommandId,
    pub service_subject: String,
    pub credential_sha256: String,
    pub proposal_limit: u32,
    pub expires_at_unix_ms: i64,
}

/// The exact Agent model occurrence that generated a proposal.
pub struct ProposalOrigin {
    pub session_id: CommandId,
    pub event_fingerprint: String,
    pub result_fingerprint: String,
    pub workflow_fingerprint: String,
    pub model_revision: String,
}

/// A declarative standalone FactorAsset and the bases seen by the Agent.
pub struct StageFactorProposal {
    pub origin: ProposalOrigin,
    pub asset_name: String,
    pub source_text: String,
    pub display_name: String,
    pub usage_summary: String,
    pub hypothesis: String,
    pub expected_proposal_fingerprint: Option<String>,
    /// 首版为 None。修改已发布的因子时必须指定读取时的不可变版本。
    pub expected_revision_fingerprint: Option<String>,
    pub expected_draft_fingerprint: Option<String>,
    pub expected_display_fingerprint: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConfirmedFactor {
    owner: String,
    command_id: CommandId,
    proposal_fingerprint: String,
    factor_id: String,
    base_revision_fingerprint: Option<String>,
    draft_fingerprint: String,
    display_fingerprint: String,
}

impl ConfirmedFactor {
    pub fn command_id(&self) -> &CommandId {
        &self.command_id
    }
    pub fn proposal_fingerprint(&self) -> &str {
        &self.proposal_fingerprint
    }
    pub fn factor_id(&self) -> &str {
        &self.factor_id
    }
    pub fn draft_fingerprint(&self) -> &str {
        &self.draft_fingerprint
    }
    pub fn display_fingerprint(&self) -> &str {
        &self.display_fingerprint
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PublishedFactor {
    confirmed: ConfirmedFactor,
    publication_command: CommandId,
    revision_fingerprint: String,
    source_sha256: String,
    source_text: String,
    asset_name: String,
}

impl PublishedFactor {
    /// 离线单测的受控发布前置条件。没有数据库回执，不能以此证明实际发布或授权。
    #[cfg(test)]
    pub(crate) fn test_publication(name: &str, source: &str) -> Self {
        let source_sha256 = crate::storage::sha256_hex(source.as_bytes());
        Self {
            confirmed: ConfirmedFactor {
                owner: "offline".into(),
                command_id: CommandId::parse("cba193dd-caf1-4132-b358-fe19a36c659a").unwrap(),
                proposal_fingerprint: "a".repeat(64),
                factor_id: format!("private.factor.{name}"),
                base_revision_fingerprint: None,
                draft_fingerprint: "b".repeat(64),
                display_fingerprint: "c".repeat(64),
            },
            publication_command: CommandId::parse("27571d59-290f-41c1-ad0f-f9944b553e21").unwrap(),
            revision_fingerprint: crate::storage::sha256_hex(
                format!("fixture:{name}:{source_sha256}").as_bytes(),
            ),
            source_sha256,
            source_text: source.into(),
            asset_name: name.into(),
        }
    }

    pub fn factor_id(&self) -> &str {
        self.confirmed.factor_id()
    }
    pub fn revision_fingerprint(&self) -> &str {
        &self.revision_fingerprint
    }
    /// 原确认所依据的已发布版本。首版没有父版本。
    pub fn parent_revision_fingerprint(&self) -> Option<&str> {
        self.confirmed.base_revision_fingerprint.as_deref()
    }
    pub fn source_sha256(&self) -> &str {
        &self.source_sha256
    }
    pub fn publication_command_id(&self) -> &CommandId {
        &self.publication_command
    }
    pub fn confirmation_command_id(&self) -> &CommandId {
        self.confirmed.command_id()
    }
    pub fn proposal_fingerprint(&self) -> &str {
        self.confirmed.proposal_fingerprint()
    }
    pub(crate) fn source_text(&self) -> &str {
        &self.source_text
    }
    pub(crate) fn asset_name(&self) -> &str {
        &self.asset_name
    }
    pub(crate) fn owner_subject_id(&self) -> &str {
        &self.confirmed.owner
    }

    pub(crate) async fn verify_original(
        &self,
        settings: &PostgresSettings,
        subject: &AuthenticatedSubject,
    ) -> Result<()> {
        AuthoritySession::connect(settings)
            .await?
            .control_snapshot(async |scope| {
                let original = load_publication(
                    scope.sql(),
                    subject,
                    &self.publication_command,
                    &self.confirmed,
                )
                .await?;
                if original != *self {
                    return Err(Error::Corrupt);
                }
                Ok(())
            })
            .await
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FactorConfirmationError {
    Invalid,
    Denied,
    Conflict,
    GrantExhausted,
    MissingEvidence,
    Corrupt,
    Unavailable,
    OutcomeUnknown,
    WriterAlreadyHeld,
    WriterClosed,
    Configuration(PreflightError),
}

impl fmt::Display for FactorConfirmationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::Invalid => "因子提案输入无效",
            Self::Denied => "当前主体无权执行该因子提案操作",
            Self::Conflict => "命令身份、提案或因子草稿的绑定不匹配",
            Self::GrantExhausted => "因子提案授权额度已用尽",
            Self::MissingEvidence => "缺少原因子提案的持久证据",
            Self::Corrupt => "因子提案或原命令的持久证据不一致",
            Self::Unavailable => "因子提案存储暂不可用",
            Self::WriterAlreadyHeld => "已有后端持有 PostgreSQL 单写权限",
            Self::WriterClosed => "因子提案写入会话已关闭",
            Self::OutcomeUnknown => "因子提案提交结果未知，请查回原命令",
            Self::Configuration(error) => return error.fmt(formatter),
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for FactorConfirmationError {}

impl From<StorageError> for FactorConfirmationError {
    fn from(error: StorageError) -> Self {
        match error {
            StorageError::Startup(error) => Self::Configuration(error),
            StorageError::Denied => Self::Denied,
            StorageError::Unavailable
            | StorageError::DurabilityUnavailable
            | StorageError::CommitRejected => Self::Unavailable,
            StorageError::WriterAlreadyHeld => Self::WriterAlreadyHeld,
            StorageError::WriterClosed => Self::WriterClosed,
            StorageError::OutcomeUnknown => Self::OutcomeUnknown,
        }
    }
}

use FactorConfirmationError as Error;
type Result<T> = std::result::Result<T, Error>;

pub struct FactorConfirmationService {
    settings: PostgresSettings,
    writer: Arc<ControlWriter>,
}

impl FactorConfirmationService {
    pub fn from_env() -> Result<Self> {
        Self::from_env_with_writer(Arc::default())
    }

    pub(crate) fn from_env_with_writer(writer: Arc<ControlWriter>) -> Result<Self> {
        Ok(Self {
            settings: PostgresSettings::from_env().map_err(Error::Configuration)?,
            writer,
        })
    }

    async fn write<T>(
        &self,
        operation: impl for<'a, 'b> AsyncFnOnce(&mut AuthorityTransaction<'a, 'b>) -> Result<T>,
    ) -> Result<T> {
        self.writer
            .run(&self.settings, async |session| {
                session.durable(operation).await
            })
            .await
    }

    /// Release the backend writer before handing over to another host. Read-only lookup remains available.
    pub async fn close(&self) -> Result<()> {
        self.writer.close().await.map_err(Into::into)
    }

    /// Register a grant from an authenticated Human. The Agent secret is provisioned separately.
    pub async fn grant(
        &self,
        subject: &AuthenticatedSubject,
        command: CommandId,
        input: ProposalGrant,
    ) -> Result<String> {
        let owner = subject.id();
        let body = proposals::grant_body(&input)?;
        let intent = Intent::proposal(&command, GRANT, owner, "HUMAN", body.clone())?;
        self.write(async |ctx| {
            ctx.lock_command(&command).await?;
            let tx = ctx.sql();
            if let Some(previous) = intent.read(tx).await? {
                let grant = load_grant(tx, input.grant_id.as_str(), false).await?;
                if grant.owner != owner || previous.effect != grant.effect() {
                    return Err(Error::Corrupt);
                }
                return Ok(grant.fingerprint);
            }
            let now = Stamp::now(tx).await?;
            if input.expires_at_unix_ms <= now.unix_ms {
                return Err(Error::Invalid);
            }
            let fingerprint = write_grant(tx, &input, owner, &command, body).await?;
            intent
                .finish(
                    tx,
                    json!({"grant_id":input.grant_id.as_str(),"grant_fingerprint":fingerprint}),
                    &now,
                )
                .await?;
            Ok(fingerprint)
        })
        .await
    }

    /// Stop future calls through a staging grant while retaining Human access to staged input.
    pub async fn revoke(
        &self,
        subject: &AuthenticatedSubject,
        command: CommandId,
        grant_id: &CommandId,
    ) -> Result<()> {
        let body = json!({"grant_id":grant_id.as_str()});
        let intent = Intent::proposal(&command, REVOKE, subject.id(), "HUMAN", body.clone())?;
        self.write(async |ctx| {
            ctx.lock_command(&command).await?;
            let tx = ctx.sql();
            let grant = load_grant(tx, grant_id.as_str(), true).await?;
            if grant.owner != subject.id() {
                return Err(Error::Denied);
            }
            let edge = proposals::revocation(tx, grant_id.as_str()).await?;
            if let Some(previous) = intent.read(tx).await? {
                return if edge.as_deref() == Some(command.as_str()) && previous.effect == body {
                    Ok(())
                } else {
                    Err(Error::Corrupt)
                };
            }
            if edge.is_some() {
                return Err(Error::Conflict);
            }
            tx.execute("INSERT INTO public.factor_proposal_revocation (grant_id, command_id) VALUES ($1::text::uuid, $2::text::uuid)", &[&grant_id.as_str(), &command.as_str()]).await.map_err(records::db)?;
            intent.finish(tx, body, &Stamp::now(tx).await?).await?;
            Ok(())
        }).await
    }

    /// Persist the exact Agent input. No Authoring operation is performed by staging.
    pub async fn stage(
        &self,
        credential: &str,
        command: CommandId,
        input: StageFactorProposal,
    ) -> Result<String> {
        let key = ProposalKey::parse(credential)?;
        self.stage_with_key(&key, None, command, input).await
    }

    pub(crate) async fn stage_scoped(
        &self,
        key: &ProposalKey,
        service: &str,
        command: CommandId,
        input: StageFactorProposal,
    ) -> Result<String> {
        self.stage_with_key(key, Some(service), command, input)
            .await
    }

    async fn stage_with_key(
        &self,
        key: &ProposalKey,
        service: Option<&str>,
        command: CommandId,
        input: StageFactorProposal,
    ) -> Result<String> {
        let body = proposals::stage_body(&input)?;
        self.write(async |ctx| {
            ctx.lock_command(&command).await?;
            let tx = ctx.sql();
            let grant = grant_for_key(tx, key, service, true).await?;
            let intent = Intent::proposal(
                &command,
                STAGE,
                &grant.owner,
                &grant.service,
                json!({"grant":grant.fingerprint,"stage":body}),
            )?;
            let snapshot = proposals::snapshot_body(&grant, &command, &body)?;
            let factor_id = records::text(&snapshot, "factor_id")?;
            let pin = fingerprint(&snapshot)?;
            if let Some(previous) = intent.read(tx).await? {
                let saved = load_snapshot(tx, &pin, &grant.owner).await?;
                if previous.effect != json!({"proposal_fingerprint":pin}) || saved != snapshot {
                    return Err(Error::Corrupt);
                }
                grant.require_active_at(Stamp::now(tx).await?.unix_ms)?;
                return Ok(pin);
            }
            lock_lineage(tx, factor_id).await?;
            let head = verified_head(tx, factor_id, &grant.owner).await?;
            if head.fingerprint != input.expected_proposal_fingerprint {
                return Err(Error::Conflict);
            }
            head.verify_capacity()?;
            load_authoring(tx, factor_id, &grant.owner)
                .await?
                .verify_bases(&snapshot)?;
            write_snapshot(tx, &grant, &snapshot, &pin).await?;
            // 仍持有授权行锁。用同一份服务器受理时间核对到期边界，超期整笔回滚。
            let accepted = Stamp::now(tx).await?;
            grant.require_active_at(accepted.unix_ms)?;
            intent
                .finish(tx, json!({"proposal_fingerprint":pin}), &accepted)
                .await?;
            Ok(pin)
        })
        .await
    }

    /// Save the exact current proposal to Authoring and record its owning Human acceptance.
    pub async fn confirm(
        &self,
        subject: &AuthenticatedSubject,
        command: CommandId,
        proposal_fingerprint: &str,
    ) -> Result<ConfirmedFactor> {
        required_pin(proposal_fingerprint)?;
        let owner = subject.id();
        let intent = Intent::proposal(
            &command,
            CONFIRM,
            owner,
            "HUMAN",
            json!({"proposal_fingerprint":proposal_fingerprint}),
        )?;
        let save_command = records::authoring_child(&command, "save")?;
        let display_command = records::authoring_child(&command, "display")?;
        self.write(async |ctx| {
            ctx.lock_commands([&command, &save_command, &display_command]).await?;
            let tx = ctx.sql();
            if intent.read(tx).await?.is_some() {
                return authoring::read_confirmation(tx, owner, &command).await;
            }
            let snapshot = load_snapshot(tx, proposal_fingerprint, owner).await?;
            let factor_id = records::text(&snapshot, "factor_id")?;
            lock_lineage(tx, factor_id).await?;
            if verified_head(tx, factor_id, owner).await?.fingerprint.as_deref() != Some(proposal_fingerprint) {
                return Err(Error::Conflict);
            }
            verify_absent(tx, "SELECT 1 FROM public.factor_proposal_confirmation WHERE proposal_fingerprint=$1 UNION ALL SELECT 1 FROM public.factor_proposal_withdrawal WHERE proposal_fingerprint=$1", proposal_fingerprint).await?;
            let saved = save_draft(tx, &snapshot, &save_command, &display_command, owner).await?;
            tx.execute("INSERT INTO public.factor_proposal_confirmation (proposal_fingerprint, command_id) VALUES ($1, $2::text::uuid)", &[&proposal_fingerprint, &command.as_str()]).await.map_err(records::db)?;
            intent.finish(tx, json!({"proposal_fingerprint":proposal_fingerprint,"authoring":saved.authoring,"display_authoring":saved.display_authoring}), &Stamp::now(tx).await?).await?;
            load_confirmation(tx, owner, &command).await
        }).await
    }

    /// Resolve a received or lost acknowledgement by its original Human command identity.
    pub async fn observe_confirmation(
        &self,
        subject: &AuthenticatedSubject,
        command: &CommandId,
    ) -> Result<ConfirmedFactor> {
        AuthoritySession::connect(&self.settings)
            .await?
            .control_snapshot(async |ctx| {
                authoring::read_confirmation(ctx.sql(), subject.id(), command).await
            })
            .await
    }

    /// Publish the exact confirmed draft as an immutable revision under a separate Human command.
    pub async fn publish_confirmed(
        &self,
        subject: &AuthenticatedSubject,
        command: CommandId,
        confirmed: &ConfirmedFactor,
    ) -> Result<PublishedFactor> {
        if confirmed.owner != subject.id() {
            return Err(Error::Denied);
        }
        self.write(async |ctx| {
            ctx.lock_command(&command).await?;
            let tx = ctx.sql();
            if load_confirmation(tx, subject.id(), &confirmed.command_id).await? != *confirmed {
                return Err(Error::Corrupt);
            }
            let published = Publish::new(&command, confirmed)?;
            if let Some(previous) = published.intent.read(tx).await? {
                return read_publication(tx, &published, &previous).await;
            }
            lock_lineage(tx, &confirmed.factor_id).await?;
            publish(tx, &published).await
        })
        .await
    }
    /// Resolve publication by its original command and independently verified confirmation.
    pub async fn observe_publication(
        &self,
        subject: &AuthenticatedSubject,
        command: &CommandId,
        confirmed: &ConfirmedFactor,
    ) -> Result<PublishedFactor> {
        AuthoritySession::connect(&self.settings)
            .await?
            .control_snapshot(async |ctx| {
                load_publication(ctx.sql(), subject, command, confirmed).await
            })
            .await
    }
}

async fn load_publication(
    tx: &Transaction<'_>,
    subject: &AuthenticatedSubject,
    command: &CommandId,
    confirmed: &ConfirmedFactor,
) -> Result<PublishedFactor> {
    if confirmed.owner != subject.id() {
        return Err(Error::Denied);
    }
    if load_confirmation(tx, subject.id(), &confirmed.command_id).await? != *confirmed {
        return Err(Error::Corrupt);
    }
    publication_for_confirmation(tx, command, confirmed).await
}

/// Resolve both immutable commands in the caller's control snapshot. A
/// confirmation supplied by another request still goes through load_publication.
pub(crate) async fn load_confirmed_publication(
    tx: &Transaction<'_>,
    subject: &AuthenticatedSubject,
    confirmation: &CommandId,
    publication: &CommandId,
) -> Result<PublishedFactor> {
    let confirmed = load_confirmation(tx, subject.id(), confirmation).await?;
    publication_for_confirmation(tx, publication, &confirmed).await
}

async fn publication_for_confirmation(
    tx: &Transaction<'_>,
    command: &CommandId,
    confirmed: &ConfirmedFactor,
) -> Result<PublishedFactor> {
    let publish = Publish::new(command, confirmed)?;
    let original = publish
        .intent
        .read(tx)
        .await?
        .ok_or(Error::MissingEvidence)?;
    read_publication(tx, &publish, &original).await
}
