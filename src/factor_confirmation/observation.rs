//! 确认前只读查回原提案。当前编辑基线单列，不改变原提案或回执。
use super::{
    AuthenticatedSubject, CommandId, Error, FactorConfirmationService, GRANT, ProposalKey, REVOKE,
    Result, STAGE, authoring, grant_for_key, load_grant, load_snapshot,
    proposals::{self, Grant},
    records::{self, OperationOwner, read_operation, text},
};
use crate::storage::AuthoritySession;
use onlyalpha_json::{Value, json};
use tokio_postgres::Transaction;

// 长提案链复核过程中可能发生撤权。离开原快照后，按当前数据库时间再检查一次。
async fn recheck_access(
    connection: &mut AuthoritySession,
    key: &ProposalKey,
    service: &str,
    fingerprint: &str,
) -> Result<()> {
    connection
        .observe(async |ctx| {
            let current = grant_for_key(ctx.sql(), key, Some(service), false).await?;
            if current.fingerprint != fingerprint {
                return Err(Error::Denied);
            }
            Ok(())
        })
        .await
}

// 原命令还未证明归属时，不能让调用方区分未知 ID、其他主体的 ID 和无权的命令。
// 取得原回执后的关联证据缺失则保留 MissingEvidence。
fn owned<T>(operation: Result<Option<T>>) -> Result<T> {
    match operation {
        Ok(Some(record)) => Ok(record),
        Ok(None) | Err(Error::MissingEvidence) => Err(Error::Denied),
        Err(error) => Err(error),
    }
}

#[test]
fn unproven_command_ids_do_not_disclose_existence() {
    for result in [Ok(None), Err(Error::MissingEvidence), Err(Error::Denied)] {
        assert_eq!(owned::<u8>(result), Err(Error::Denied));
    }
    assert_eq!(owned(Ok(Some(1))), Ok(1));
    assert_eq!(
        owned::<u8>(Err(Error::Unavailable)),
        Err(Error::Unavailable)
    );
}

impl FactorConfirmationService {
    pub(crate) async fn edit_bases(
        &self,
        key: &ProposalKey,
        service: &str,
        session: &CommandId,
    ) -> Result<Value> {
        let mut connection = AuthoritySession::connect(&self.settings).await?;
        let (result, fingerprint) = connection
            .control_snapshot(async |ctx| {
                let tx = ctx.sql();
                let grant = grant_for_key(tx, key, Some(service), false).await?;
                let id = proposals::factor_id(&grant.owner, &grant.service, session.as_str())?;
                Ok::<_, Error>((
                    authoring::current_bases(tx, &grant.owner, &id).await?,
                    grant.fingerprint,
                ))
            })
            .await?;
        recheck_access(&mut connection, key, service, &fingerprint).await?;
        Ok(result)
    }

    pub(crate) async fn observe_stage(
        &self,
        key: &ProposalKey,
        service: &str,
        command: &CommandId,
    ) -> Result<String> {
        let mut connection = AuthoritySession::connect(&self.settings).await?;
        let (result, fingerprint) = connection
            .control_snapshot(async |ctx| {
                let tx = ctx.sql();
                let grant = grant_for_key(tx, key, Some(service), false).await?;
                let (pin, _) = original_stage(tx, &grant.owner, command, Some(&grant)).await?;
                Ok::<_, Error>((pin, grant.fingerprint))
            })
            .await?;
        recheck_access(&mut connection, key, service, &fingerprint).await?;
        Ok(result)
    }

    pub(crate) async fn review_stage(
        &self,
        subject: &AuthenticatedSubject,
        command: &CommandId,
    ) -> Result<Value> {
        AuthoritySession::connect(&self.settings)
            .await?
            .control_snapshot(async |ctx| {
                let tx = ctx.sql();
                let (pin, mut snapshot) = original_stage(tx, subject.id(), command, None).await?;
                let id = text(&snapshot, "factor_id")?;
                let bases = authoring::current_bases(tx, subject.id(), id).await?;
                snapshot["proposal_fingerprint"] = json!(pin);
                snapshot["current_bases"] = bases;
                Ok(snapshot)
            })
            .await
    }

    pub(crate) async fn observe_grant(
        &self,
        subject: &AuthenticatedSubject,
        command: &CommandId,
        revoked: bool,
    ) -> Result<Value> {
        AuthoritySession::connect(&self.settings)
            .await?
            .control_snapshot(async |ctx| {
                let tx = ctx.sql();
                let owner = subject.id();
                let kind = if revoked { REVOKE } else { GRANT };
                let original = owned(
                    read_operation(tx, OperationOwner::Proposal, command, owner, kind).await,
                )?;
                let id = records::command(&original.request, "grant_id")?;
                let grant = load_grant(tx, id.as_str(), false).await?;
                if grant.owner != owner {
                    return Err(Error::Denied);
                }
                let edge = proposals::revocation(tx, id.as_str()).await?;
                // 观察原授权时如有后续撤销，同样核对撤销的原命令及正式回执。
                if let Some(edge) = &edge {
                    let revocation = CommandId::parse(edge).map_err(|_| Error::Corrupt)?;
                    let body = json!({"grant_id":id.as_str()});
                    let receipt =
                        super::Intent::proposal(&revocation, REVOKE, owner, "HUMAN", body.clone())?
                            .read(tx)
                            .await?
                            .ok_or(Error::MissingEvidence)?;
                    if receipt.effect != body {
                        return Err(Error::Corrupt);
                    }
                }
                grant.receipt(command, revoked, edge.as_deref())
            })
            .await
    }
}

async fn original_stage(
    tx: &Transaction<'_>,
    owner: &str,
    command: &CommandId,
    grant: Option<&Grant>,
) -> Result<(String, Value)> {
    let accepted = owned(read_operation(tx, OperationOwner::Proposal, command, owner, STAGE).await)
        .map_err(|error| match error {
            Error::Conflict if grant.is_some() => Error::Denied,
            other => other,
        })?;
    if let Some(grant) = grant {
        grant.check_stage(&accepted.actor, &accepted.request)?;
    }
    let pin = text(&accepted.effect, "proposal_fingerprint")?;
    // load_snapshot 重建原授权、请求和回执。还须排除查询命令指向另一条有效提案。
    let snapshot = load_snapshot(tx, pin, owner).await?;
    if snapshot["command_id"] != command.as_str() {
        return Err(Error::Corrupt);
    }
    Ok((pin.to_owned(), snapshot))
}
