//! 续租前的原行锁与资格判断。只读出锁后的数据库时刻和资格，不能签发或延长执行权。

use super::{RunCommandKind, tables};
use std::time::SystemTime;
use tokio_postgres::{Error, Row, Transaction, types::ToSql};

pub(super) fn attempt_lock_sql(kind: RunCommandKind, wait: bool) -> String {
    let suffix = if wait {
        " FOR UPDATE"
    } else {
        " FOR UPDATE NOWAIT"
    };
    format!("{}{suffix}", attempt_select(kind))
}

pub(super) fn attempt_select(kind: RunCommandKind) -> String {
    let (table, _) = tables(kind);
    let (fence, phase) = match kind {
        RunCommandKind::Research => ("attempt_number::bigint", "failure_phase"),
        RunCommandKind::Backtest => ("fencing_token", "NULL::text"),
    };
    format!(
        "SELECT attempt_id::text,worker_instance_id::text,attempt_number,state,failure_code,
             isfinite(claimed_at) AND isfinite(last_heartbeat_at) AND isfinite(lease_expires_at)
             AND (finished_at IS NULL OR isfinite(finished_at)),{fence} AS fence,
             {phase} AS failure_phase,failure_detail,claimed_at,finished_at,last_heartbeat_at,lease_expires_at
         FROM public.{table}_attempt WHERE run_id=$1::text::uuid
         ORDER BY attempt_number LIMIT 4"
    )
}

pub(super) async fn lock(
    tx: &Transaction<'_>,
    kind: RunCommandKind,
    run: &str,
    wait: bool,
) -> Result<Option<(Row, Vec<Row>)>, Error> {
    let (table, _) = tables(kind);
    let suffix = if wait { "" } else { " NOWAIT" };
    let (empty, last) = match kind {
        RunCommandKind::Research => (
            "research_result_fingerprint IS NULL AND artifact_content_fingerprint IS NULL
             AND cardinality(calculation_execution_evidence_fingerprints)=0",
            "NULL::int",
        ),
        RunCommandKind::Backtest => (
            "evidence_fingerprint IS NULL AND result_fingerprint IS NULL AND determinism_fingerprint IS NULL",
            "last_attempt_number",
        ),
    };
    let Some(row) = tx
        .query_opt(
            &format!(
                "SELECT state,revision,{empty},{last}
                 FROM public.{table} WHERE run_id=$1::text::uuid FOR UPDATE{suffix}"
            ),
            &[&run],
        )
        .await?
    else {
        return Ok(None);
    };
    let attempts = tx.query(&attempt_lock_sql(kind, wait), &[&run]).await?;
    Ok(Some((row, attempts)))
}

pub(super) const CLOCK: &str = "WITH t AS MATERIALIZED (SELECT clock_timestamp() AS at)";
// 两条路径均使用锁后取到的数据库时刻。截止点属于过期一侧。
pub(super) const LIVE_LEASE: &str = "a.last_heartbeat_at<=t.at AND a.lease_expires_at>t.at";
pub(super) const EXPIRED_LEASE: &str = "a.lease_expires_at<=t.at";

pub(super) struct Identity<'a> {
    pub(super) kind: RunCommandKind,
    pub(super) run: &'a str,
    pub(super) attempt: &'a str,
    pub(super) worker: &'a str,
    pub(super) number: i32,
    pub(super) revision: i64,
    pub(super) state: &'a str,
    pub(super) fence: i64,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Eligibility {
    Active,
    Lost,
}

impl Identity<'_> {
    pub(super) fn args(&self) -> [&(dyn ToSql + Sync); 7] {
        [
            &self.run,
            &self.attempt,
            &self.worker,
            &self.number,
            &self.revision,
            &self.state,
            &self.fence,
        ]
    }

    pub(super) fn ownership(&self) -> String {
        let (table, _) = tables(self.kind);
        let fence = match self.kind {
            RunCommandKind::Research => "a.attempt_number::bigint",
            RunCommandKind::Backtest => "a.fencing_token",
        };
        format!(
            "a.run_id=$1::text::uuid AND a.attempt_id=$2::text::uuid
            AND a.worker_instance_id=$3::text::uuid AND a.attempt_number=$4 AND a.state='ACTIVE'
            AND {fence}=$7 AND {LIVE_LEASE}
            AND EXISTS (SELECT FROM public.{table} r WHERE r.run_id=a.run_id AND r.revision=$5 AND r.state=$6)"
        )
    }

    pub(super) fn finish_sql(&self) -> String {
        let (table, _) = tables(self.kind);
        let ownership = self.ownership();
        format!(
            "{CLOCK} UPDATE public.{table}_attempt a SET state='SUCCEEDED',finished_at=t.at
            FROM t WHERE {ownership} RETURNING a.finished_at"
        )
    }

    // 单独取时，避免把锁前求值的时间传入锁后的判断。实际 UPDATE 还会重新取时。
    pub(super) async fn eligibility(
        &self,
        tx: &Transaction<'_>,
    ) -> Result<(SystemTime, Eligibility), Error> {
        let (table, _) = tables(self.kind);
        let ownership = self.ownership();
        let row = tx
            .query_one(
                &format!(
                    "{CLOCK} SELECT t.at,EXISTS(
                        SELECT FROM public.{table}_attempt a WHERE {ownership}
                          AND $6='RUNNING' AND a.last_heartbeat_at<t.at
                     ) FROM t"
                ),
                &self.args(),
            )
            .await?;
        let decision = if row.try_get::<_, bool>(1)? {
            Eligibility::Active
        } else {
            Eligibility::Lost
        };
        Ok((row.try_get(0)?, decision))
    }
}
