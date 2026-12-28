//! 持原 Run 与 Attempt 锁判定发布资格。已完成的记录必须交给完整读者复核。
use super::{
    AuthorityTransaction, Claim, CommandId, Error, ExecutionHold, Result, RunCommandKind,
    SystemTime, Transaction, VerifiedExecution, attempt_record, lease, queue, renewal, unpublished,
};

pub(in crate::storage::postgres) enum Locked {
    Replay,
    CancelRequested,
    Publish(ExecutionHold),
}

pub(in crate::storage::postgres) async fn lock(
    authority: &AuthorityTransaction<'_, '_>,
    claim: &Claim,
    proof: &VerifiedExecution,
) -> Result<Locked> {
    // 已发布分支也只能由持原 Claim 的同一会话进入。重连后的观察走 reader。
    if authority.backend() != &claim.backend {
        return Err(Error::Lost);
    }
    let locked = match unpublished(authority, claim.kind(), claim.run_id(), true).await {
        Err(Error::PublicationUnverified) => return Ok(Locked::Replay),
        other => other?,
    };
    if !claim.active.matches_locked(locked.active.as_ref()) {
        return Err(Error::Lost);
    }
    let cancelling = locked.state == "CANCEL_REQUESTED";
    let mut expected = claim.original.clone();
    if cancelling {
        expected.revision += 1;
    }
    if locked.run != expected {
        return Err(Error::Lost);
    }
    queue::check_scope(authority, &claim.original.generation).await?;
    if cancelling {
        return Ok(Locked::CancelRequested);
    }
    locked.require_execution_grants(authority).await?;
    let tx = authority.sql();
    let hold = locked.hold(tx, proof).await?;
    if identity(claim).eligibility(tx).await?.1 == renewal::Eligibility::Lost {
        return Err(Error::Lost);
    }
    Ok(Locked::Publish(hold))
}

fn identity(claim: &Claim) -> lease::Identity<'_> {
    lease::Identity {
        kind: claim.kind(),
        run: claim.run_id().as_str(),
        attempt: claim.attempt_id().as_str(),
        worker: claim.worker(),
        number: claim.number(),
        revision: claim.original.revision,
        state: "RUNNING",
        fence: claim.fence(),
    }
}

pub(in crate::storage::postgres) async fn finish(
    tx: &Transaction<'_>,
    claim: &Claim,
) -> Result<(SystemTime, i64)> {
    let identity = identity(claim);
    let row = tx
        .query_opt(&identity.finish_sql(), &identity.args())
        .await?
        .ok_or(Error::Lost)?;
    Ok((row.try_get(0)?, identity.revision))
}

#[derive(PartialEq, Eq)]
pub(in crate::storage::postgres) struct AttemptIdentity {
    pub attempt: CommandId,
    pub worker: String,
    pub number: i32,
    pub fence: i64,
}

impl AttemptIdentity {
    pub(in crate::storage::postgres) async fn verify_winner(
        &self,
        tx: &Transaction<'_>,
        kind: RunCommandKind,
        run: &CommandId,
    ) -> Result<()> {
        let Some((latest, state)) = latest_attempt(tx, kind, run, "COMPLETED").await? else {
            return Err(Error::Mismatch);
        };
        if state != "SUCCEEDED" || &latest != self {
            return Err(Error::Mismatch);
        }
        Ok(())
    }
}

/// 最多三次合法尝试，多取一行以发现超额历史。查到最近一次尝试不代表它已获胜。
pub(in crate::storage::postgres) async fn latest_attempt(
    tx: &Transaction<'_>,
    kind: RunCommandKind,
    run: &CommandId,
    state: &str,
) -> Result<Option<(AttemptIdentity, String)>> {
    let rows = tx
        .query(&renewal::attempt_select(kind), &[&run.as_str()])
        .await?;
    let mut previous = None;
    for row in &rows {
        let record = attempt_record(row)?;
        if !record.valid(kind, state, rows.len() as i32, previous.as_ref()) {
            return Err(Error::Mismatch);
        }
        previous = Some(record);
    }
    let (Some(row), Some(record)) = (rows.last(), previous) else {
        return Ok(None);
    };
    Ok(Some((
        AttemptIdentity {
            attempt: CommandId::parse(row.try_get(0)?).map_err(|_| Error::Mismatch)?,
            worker: row.try_get(1)?,
            number: record.number,
            fence: record.fence,
        },
        record.state.to_owned(),
    )))
}

pub(in crate::storage::postgres) async fn inspect(
    authority: &AuthorityTransaction<'_, '_>,
    owner: &str,
    kind: RunCommandKind,
    run: &CommandId,
) -> Result<Option<(String, i64, String)>> {
    match super::inspect_unpublished(authority, kind, run, false).await {
        Ok(record) if record.run.owner == owner => Ok(Some((
            record.run.binding_fingerprint,
            record.run.revision,
            record.state,
        ))),
        Ok(_) => Err(Error::Denied),
        Err(Error::PublicationUnverified) => Ok(None),
        Err(error) => Err(error),
    }
}
