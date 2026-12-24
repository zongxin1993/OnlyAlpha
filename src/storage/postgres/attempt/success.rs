//! 持原 Run 与 Attempt 锁判定发布资格。已完成的记录必须交给完整读者复核。
use super::{
    AuthorityTransaction, CLOCK, Claim, CommandId, Error, ExecutionHold, Result, RunCommandKind,
    SystemTime, Transaction, VerifiedExecution, attempt_record, queue, renewal, tables,
    unpublished,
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
    let locked = match unpublished(authority, claim.kind(), claim.run_id(), true).await {
        Err(Error::PublicationUnverified) => return Ok(Locked::Replay),
        other => other?,
    };
    if authority.backend() != &claim.backend || !claim.active.matches_locked(locked.active.as_ref())
    {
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
    let tx = authority.sql();
    let hold = locked.hold(tx, proof).await?;
    if identity(claim).eligibility(tx).await?.1 == renewal::Eligibility::Lost {
        return Err(Error::Lost);
    }
    Ok(Locked::Publish(hold))
}

fn identity(claim: &Claim) -> renewal::Identity<'_> {
    renewal::Identity {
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
    let (table, _) = tables(claim.kind());
    let identity = identity(claim);
    let ownership = identity.ownership();
    let row = tx
        .query_opt(
            &format!(
                "{CLOCK} UPDATE public.{table}_attempt a SET state='SUCCEEDED',finished_at=t.at
            FROM t WHERE {ownership} RETURNING a.finished_at"
            ),
            &identity.args(),
        )
        .await?
        .ok_or(Error::Lost)?;
    Ok((row.try_get(0)?, identity.revision))
}

pub(in crate::storage::postgres) struct Winner {
    pub attempt: CommandId,
    pub worker: String,
    pub number: i32,
    pub fence: i64,
}

impl Winner {
    pub(in crate::storage::postgres) fn matches(&self, claim: &Claim) -> bool {
        self.attempt == *claim.attempt_id()
            && self.worker == claim.worker()
            && self.number == claim.number()
            && self.fence == claim.fence()
    }

    pub(in crate::storage::postgres) async fn verify(
        &self,
        tx: &Transaction<'_>,
        kind: RunCommandKind,
        run: &CommandId,
    ) -> Result<()> {
        let rows = tx
            .query(&renewal::attempt_select(kind), &[&run.as_str()])
            .await?;
        if rows.len() as i32 != self.number || rows.is_empty() {
            return Err(Error::Mismatch);
        }
        let mut previous = None;
        for row in &rows {
            let record = attempt_record(row)?;
            if !record.valid(kind, "COMPLETED", self.number, previous.as_ref()) {
                return Err(Error::Mismatch);
            }
            if record.number == self.number
                && (record.state != "SUCCEEDED"
                    || record.fence != self.fence
                    || row.try_get::<_, &str>(0)? != self.attempt.as_str()
                    || row.try_get::<_, &str>(1)? != self.worker)
            {
                return Err(Error::Mismatch);
            }
            previous = Some(record);
        }
        Ok(())
    }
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
