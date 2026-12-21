//! 认领和续租使用同一组封闭表名。这里只生成语句，不持有连接或签发执行权。
use super::RunCommandKind;

pub(super) fn tables(kind: RunCommandKind) -> (&'static str, &'static str) {
    match kind {
        RunCommandKind::Research => ("research_run", "RESEARCH"),
        RunCommandKind::Backtest => ("backtest_run", "BACKTEST"),
    }
}

pub(super) fn insert(kind: RunCommandKind) -> String {
    let (table, _) = tables(kind);
    let (column, extra) = match kind {
        RunCommandKind::Research => ("", ""),
        RunCommandKind::Backtest => (",fencing_token", ",$6::bigint"),
    };
    format!(
        "WITH t AS MATERIALIZED (SELECT clock_timestamp() AS at)
             INSERT INTO public.{table}_attempt(attempt_id,run_id,attempt_number,state,worker_instance_id,
                claimed_at,last_heartbeat_at,lease_expires_at{column})
             SELECT $1::text::uuid,r.run_id,$3,'ACTIVE',$4::text::uuid,t.at,t.at,t.at+interval '120 seconds'{extra}
             FROM public.{table} r CROSS JOIN t
             WHERE r.run_id=$2::text::uuid AND r.revision=$5 AND r.state='RUNNING'
               AND $6::bigint>0
               AND NOT EXISTS (SELECT FROM public.{table}_attempt a WHERE a.run_id=r.run_id
                   AND (a.state='ACTIVE' OR a.finished_at IS NULL OR a.finished_at>t.at))
             RETURNING floor(extract(epoch FROM lease_expires_at-clock_timestamp())*1000000)::bigint,
                       claimed_at,last_heartbeat_at,lease_expires_at"
    )
}
