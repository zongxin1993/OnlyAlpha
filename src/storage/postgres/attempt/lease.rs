//! 发布和续租共用的 Attempt 身份、原租约持权条件及成功收尾语句。

use super::{RunCommandKind, tables};
use tokio_postgres::types::ToSql;

pub(super) const CLOCK: &str = "WITH t AS MATERIALIZED (SELECT clock_timestamp() AS at)";
// 两条路径均使用锁后取到的数据库时刻。截止点属于过期一侧。
pub(super) const LIVE_LEASE: &str = "a.last_heartbeat_at<=t.at AND a.lease_expires_at>t.at";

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
}
