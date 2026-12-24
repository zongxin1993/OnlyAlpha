//! 每批固定一个上界。游标只向后移动，已跳过、已认领或已失败的 Run 不会在本批重派。
use super::{
    AuthoritySession, Candidate, CommandId, Error, Result, RunCommandKind, SystemTime, checked,
    original, read_binding,
};
use crate::runtime_generation::diagnostic::{self, QueueCheck};

// Scheduling visibility is not expiry evidence. Claim rechecks eligibility
// again on the locked Run and its actual attempts, using a fresh database clock.
const RESEARCH: &str = "r.origin_kind='GENERAL' AND r.specification_schema_version=6
   AND r.state IN ('QUEUED','RUNNING','CANCEL_REQUESTED')
   AND r.specification_payload::jsonb->'study'->'schema_version'='2'::jsonb
   AND r.specification_payload::jsonb->>'runtime_generation_fingerprint'=$1
   AND NOT EXISTS (SELECT FROM public.research_run_attempt a WHERE a.run_id=r.run_id
                   AND a.state='ACTIVE' AND a.lease_expires_at>statement_timestamp())";
const BACKTEST: &str =
    "r.specification_schema_version=4 AND r.admission_resolution_schema_version=3
   AND r.state IN ('QUEUED','RUNNING','CANCEL_REQUESTED')
   AND r.specification_payload->>'runtime_generation_fingerprint'=$1
   AND NOT EXISTS (SELECT FROM public.backtest_run_attempt a WHERE a.run_id=r.run_id
                   AND a.state='ACTIVE' AND a.lease_expires_at>statement_timestamp())";

pub(super) fn eligible(kind: RunCommandKind) -> &'static str {
    match kind {
        RunCommandKind::Research => RESEARCH,
        RunCommandKind::Backtest => BACKTEST,
    }
}

// Numeric tags sort BACKTEST before RESEARCH independently of database collation.
type Key = (SystemTime, i32, String);

pub(crate) struct Scan {
    generation: String,
    upper: Option<Key>,
    after: Option<Key>,
    done: bool,
}

impl Scan {
    pub(crate) fn new(generation: &str) -> Self {
        Self {
            generation: generation.to_owned(),
            upper: None,
            after: None,
            done: false,
        }
    }

    pub(crate) fn exhausted(&self) -> bool {
        self.done
    }
}

pub(crate) async fn check_scope(
    authority: &super::AuthorityTransaction<'_, '_>,
    generation: &str,
) -> Result<()> {
    check_pending(authority, generation, QueueCheck::Observe).await
}

pub(crate) async fn check_pending(
    authority: &super::AuthorityTransaction<'_, '_>,
    generation: &str,
    check: QueueCheck<'_>,
) -> Result<()> {
    if !diagnostic::ENABLED {
        return Ok(());
    }
    match verify_pending(authority, generation, check).await {
        Err(error @ Error::Storage(_)) => Err(error),
        Err(_) => Err(Error::OutsideScope),
        Ok(()) => Ok(()),
    }
}

// 诊断必须检查整个非终态集合，不能复用已按代次、租期、页大小过滤的候选集。
// 最多授权四笔。第五笔即证明越界，不允许忽略后继续作业。
async fn verify_pending(
    authority: &super::AuthorityTransaction<'_, '_>,
    generation: &str,
    check: QueueCheck<'_>,
) -> Result<()> {
    let witness = diagnostic::launch_witness(&check)?;
    let rows = authority
        .sql()
        .query(
            "SELECT q.kind,q.run_id::text,q.state FROM (
            SELECT 'RESEARCH' AS kind,run_id,state,queued_at FROM public.research_run
                WHERE state IN ('QUEUED','RUNNING','CANCEL_REQUESTED')
                    OR (run_id=$1::text::uuid AND state='COMPLETED' AND revision=2)
            UNION ALL
            SELECT 'BACKTEST',run_id,state,queued_at FROM public.backtest_run
                WHERE state IN ('QUEUED','RUNNING','CANCEL_REQUESTED')
         ) q ORDER BY q.queued_at,q.run_id LIMIT 5",
            &[&witness],
        )
        .await?;
    let mut pending = Vec::with_capacity(rows.len());
    for row in &rows {
        let kind = match row.try_get::<_, &str>(0)? {
            "RESEARCH" => RunCommandKind::Research,
            "BACKTEST" => RunCommandKind::Backtest,
            _ => return Err(Error::OutsideScope),
        };
        let id = CommandId::parse(row.try_get(1)?).map_err(|_| Error::OutsideScope)?;
        pending.push((kind, id, row.try_get::<_, &str>(2)?));
    }
    diagnostic::pending(&pending, check)?;
    if pending.is_empty() {
        return Ok(());
    }
    // 仅在读取冻结绑定时临时切换为 Reader，回到 Control 后复核原准备与受理。
    let bindings = authority
        .job_read(async |tx| {
            let mut bindings = Vec::with_capacity(pending.len());
            for (kind, id, state) in &pending {
                if *state == "COMPLETED" {
                    // 仅检查原 A 的首次执行和已落库的发布关联。正式读回另验四份正文。
                    tx.query_opt(
                        "SELECT 1 FROM public.job_publication p
                         JOIN public.research_run r USING (run_id)
                         JOIN public.research_run_attempt a USING (run_id,attempt_id)
                         WHERE p.run_id=$1::text::uuid AND p.job_kind='RESEARCH'
                           AND r.artifact_content_fingerprint=p.publication_fingerprint
                           AND p.attempt_number=1 AND p.fence=1 AND a.attempt_number=1
                           AND p.worker_id=a.worker_instance_id AND a.state='SUCCEEDED'
                           AND r.finished_at>=r.started_at AND r.started_at>=r.queued_at
                           AND a.finished_at>=a.last_heartbeat_at AND a.finished_at<a.lease_expires_at",
                        &[&id.as_str()],
                    )
                    .await?
                    .ok_or(Error::Missing)?;
                }
                bindings.push(read_binding(tx, *kind, id).await?);
            }
            Ok::<_, Error>(bindings)
        })
        .await?;
    for ((kind, id, _), binding) in pending.iter().zip(bindings) {
        let candidate = original(authority, *kind, id, binding.ok_or(Error::Missing)?).await?;
        if candidate.generation != generation {
            return Err(Error::OutsideScope);
        }
    }
    Ok(())
}

pub(crate) async fn candidates(
    session: &mut AuthoritySession,
    scan: &mut Scan,
    capacity: usize,
) -> Result<Vec<(CommandId, Result<(Candidate, bool)>)>> {
    if !(1..=2).contains(&capacity) {
        return Err(Error::Mismatch);
    }
    if scan.done {
        return Ok(Vec::new());
    }
    let sql = format!(
        "WITH pending_jobs AS NOT MATERIALIZED (
            SELECT r.queued_at,0 AS kind,r.run_id,
                r.state='CANCEL_REQUESTED' OR r.last_attempt_number >= $9 AS finish_only
            FROM public.backtest_run r WHERE {BACKTEST}
            UNION ALL
            SELECT r.queued_at,1 AS kind,r.run_id,
                r.state='CANCEL_REQUESTED' OR EXISTS(
                    SELECT FROM public.research_run_attempt a WHERE a.run_id=r.run_id AND a.attempt_number >= $9)
            FROM public.research_run r WHERE {RESEARCH}
         ), bound AS (
            (SELECT queued_at,kind,run_id FROM pending_jobs WHERE $2::timestamptz IS NULL
             ORDER BY queued_at DESC,kind DESC,run_id DESC LIMIT 1)
            UNION ALL
            SELECT $2,$3::integer,$4::text::uuid WHERE $2 IS NOT NULL
         )
         SELECT j.queued_at,j.kind,j.run_id::text,b.queued_at,b.kind,b.run_id::text,j.finish_only
         FROM pending_jobs j CROSS JOIN bound b
         WHERE (j.queued_at,j.kind,j.run_id) <= (b.queued_at,b.kind,b.run_id)
           AND ($5::timestamptz IS NULL OR (j.queued_at,j.kind,j.run_id)>($5,$6::integer,$7::text::uuid))
         ORDER BY j.queued_at,j.kind,j.run_id LIMIT $8"
    );
    let upper = scan.upper.as_ref();
    let after = scan.after.as_ref();
    let result = session
        .observe(async |authority| {
            check_scope(authority, &scan.generation).await?;
            let rows = authority
                .sql()
                .query(
                    &sql,
                    &[
                        &scan.generation,
                        &upper.map(|k| k.0),
                        &upper.map(|k| k.1),
                        &upper.map(|k| k.2.as_str()),
                        &after.map(|k| k.0),
                        &after.map(|k| k.1),
                        &after.map(|k| k.2.as_str()),
                        &(capacity as i64),
                        &super::MAX_ATTEMPTS,
                    ],
                )
                .await?;
            let mut items = Vec::with_capacity(rows.len());
            let mut next = None;
            for row in rows {
                let key: Key = (row.try_get(0)?, row.try_get(1)?, row.try_get(2)?);
                let bound: Key = (row.try_get(3)?, row.try_get(4)?, row.try_get(5)?);
                if key > bound
                    || after.is_some_and(|k| k >= &key)
                    || upper.is_some_and(|k| k != &bound)
                {
                    return Err(Error::Mismatch);
                }
                let kind = match key.1 {
                    0 => RunCommandKind::Backtest,
                    1 => RunCommandKind::Research,
                    _ => return Err(Error::Mismatch),
                };
                let id = CommandId::parse(&key.2).map_err(|_| Error::Mismatch)?;
                let binding = authority
                    .job_read(async |tx| read_binding(tx, kind, &id).await)
                    .await?;
                let locator = match binding {
                    Some(binding) => original(authority, kind, &id, binding).await,
                    None => Err(Error::Missing),
                };
                let item = match locator {
                    Ok(candidate) if candidate.generation == scan.generation => {
                        Ok((candidate, row.try_get(6)?))
                    }
                    Ok(_) => Err(Error::Mismatch),
                    Err(error @ (Error::Missing | Error::Mismatch | Error::Unresolved)) => {
                        Err(error)
                    }
                    Err(error) => return Err(error),
                };
                items.push((id, item));
                next = Some((key, bound));
            }
            Ok((items, next))
        })
        .await;
    let (items, next) = checked(session, result)?;
    if let Some((key, bound)) = next {
        scan.done = items.len() < capacity || key == bound;
        scan.after = Some(key);
        scan.upper = Some(bound);
    } else {
        scan.done = true;
    }
    Ok(items)
}
