//! 原 Run 的领取、续租、发布资格和恢复。只有确认提交后才签发 Claim。

use std::{
    fmt,
    time::{Duration, Instant, SystemTime},
};

use onlyalpha_json::{Value, parse_record};
use tokio_postgres::{Row, Transaction, error::SqlState};

use super::{
    AuthoritySession, AuthorityTransaction, StorageError,
    admission::{backtest_run_id, canonical, research_run_id},
};
use crate::{
    admission::{AdmissionError, AuthenticatedSubject, CommandId, RunCommandKind},
    runtime_generation::{self, ExecutionHold, VerifiedExecution},
    storage::uuid4,
};

pub(crate) const BINDING_LIMIT: usize = 256 * 1024;
type Result<T> = std::result::Result<T, Error>;

#[derive(Debug)]
pub(crate) enum Error {
    Storage(StorageError),
    Runtime(runtime_generation::Error),
    Unresolved,
    Missing,
    Mismatch,
    PublicationUnverified,
    Lost,
    Denied,
    OutsideScope,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Storage(error) => error.fmt(f),
            Self::Runtime(error) => error.fmt(f),
            Self::Unresolved => f.write_str("原作业仍被锁定，执行权未决"),
            Self::Missing => f.write_str("缺少原作业证据"),
            Self::Mismatch => f.write_str("原作业、授权或执行记录不一致"),
            Self::PublicationUnverified => f.write_str("已有发布记录，尚未完成正式结果复核"),
            Self::Lost => f.write_str("原尝试已失去执行权"),
            Self::Denied => f.write_str("没有该作业的操作权限"),
            Self::OutsideScope => f.write_str("待办队列与诊断映像授权不符，停止写入"),
        }
    }
}

impl From<StorageError> for Error {
    fn from(error: StorageError) -> Self {
        Self::Storage(error)
    }
}

impl From<runtime_generation::Error> for Error {
    fn from(error: runtime_generation::Error) -> Self {
        Self::Runtime(error)
    }
}

impl From<tokio_postgres::Error> for Error {
    fn from(error: tokio_postgres::Error) -> Self {
        match error.code() {
            Some(&SqlState::INSUFFICIENT_PRIVILEGE) => StorageError::Denied.into(),
            Some(&SqlState::UNIQUE_VIOLATION) => Self::Mismatch,
            _ => StorageError::Unavailable.into(),
        }
    }
}

impl From<Error> for AdmissionError {
    fn from(error: Error) -> Self {
        match error {
            Error::Storage(e) => e.into(),
            Error::Runtime(e) => e.into(),
            Error::Missing => Self::MissingEvidence,
            Error::Mismatch => Self::Corrupt,
            Error::Denied => Self::Denied,
            Error::Lost | Error::OutsideScope => Self::Conflict,
            Error::Unresolved | Error::PublicationUnverified => Self::Unavailable,
        }
    }
}

// Even if a SQL timeout was rolled back cleanly, the scheduler must never
// resume writing on that session. A definitive loss fences just its Attempt.
fn checked<T>(session: &AuthoritySession, outcome: Result<T>) -> Result<T> {
    if matches!(outcome, Err(Error::Storage(_))) {
        session.revoke();
    }
    outcome
}

fn random_id() -> Result<CommandId> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|_| StorageError::Unavailable)?;
    bytes[6] = bytes[6] & 15 | 64;
    bytes[8] = bytes[8] & 63 | 128;
    let hex = format!("{:032x}", u128::from_be_bytes(bytes));
    CommandId::parse(&format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    ))
    .map_err(|_| Error::Mismatch)
}

pub(crate) fn new_worker() -> Result<String> {
    Ok(random_id()?.as_str().to_owned())
}

/// A locator for reopening the original grant and inputs. Confers no ownership.
#[derive(Clone, PartialEq)]
pub(crate) struct Candidate {
    pub(crate) backtest_profile: Option<String>,
    pub(crate) minute_source: Option<Value>,
    pub(crate) kind: RunCommandKind,
    pub(crate) owner: String,
    pub(crate) command_id: CommandId,
    pub(crate) run_id: CommandId,
    pub(crate) generation: String,
    pub(crate) original_binding: Value,
    pub(crate) specification_fingerprint: String,
    pub(crate) admission_fingerprint: String,
    pub(crate) binding_fingerprint: String,
    pub(crate) authorization_fingerprint: String,
    pub(crate) revision: i64,
}

pub(crate) struct Claim {
    original: Candidate,
    backend: (i32, String),
    active: Active,
    valid_until: Instant,
}

impl Claim {
    pub(crate) fn kind(&self) -> RunCommandKind {
        self.original.kind
    }
    pub(crate) fn fence(&self) -> i64 {
        self.active.fence
    }
    pub(crate) fn command_id(&self) -> &CommandId {
        &self.original.command_id
    }

    pub(crate) fn run_id(&self) -> &CommandId {
        &self.original.run_id
    }
    pub(crate) fn attempt_id(&self) -> &CommandId {
        &self.active.id
    }
    pub(crate) fn worker(&self) -> &str {
        &self.active.worker
    }
    pub(crate) fn number(&self) -> i32 {
        self.active.number
    }
    pub(crate) fn valid_until(&self) -> Instant {
        self.valid_until
    }
    pub(crate) fn binding_fingerprint(&self) -> &str {
        &self.original.binding_fingerprint
    }
    pub(super) fn owner(&self) -> &str {
        &self.original.owner
    }
    pub(crate) fn generation(&self) -> &str {
        &self.original.generation
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ownership {
    Active,
    CancelRequested,
    Stopped(Stopped),
    Lost,
}

mod claim_sql;
mod history;
pub(super) mod success;
pub(super) fn tables(kind: RunCommandKind) -> (&'static str, &'static str) {
    claim_sql::tables(kind)
}
use history::{Active, Lease};
pub(crate) use history::{Failure, MAX_ATTEMPTS, Stopped, advances_heartbeat, retryable};

mod lease;
mod queue;
mod renewal;
use lease::CLOCK;
pub(crate) use queue::{Scan, candidates, check_pending, check_scope};
use renewal::{EXPIRED_LEASE, Eligibility};

async fn read_binding(
    tx: &Transaction<'_>,
    kind: RunCommandKind,
    id: &CommandId,
) -> Result<Option<Row>> {
    Ok(tx
        .query_opt(
            "SELECT binding_fingerprint,payload,namespace_id::text,owner_id,
            specification_fingerprint,admission_fingerprint
         FROM public.job_frozen_binding WHERE job_kind=$2 AND run_id=$1::text::uuid",
            &[&id.as_str(), &tables(kind).1],
        )
        .await?)
}

fn original_error(error: AdmissionError) -> Error {
    match error {
        AdmissionError::MissingEvidence => Error::Missing,
        AdmissionError::Configuration(_)
        | AdmissionError::Unavailable
        | AdmissionError::OutcomeUnknown => Error::Storage(StorageError::Unavailable),
        _ => Error::Mismatch,
    }
}

async fn check_research_preparation(
    authority: &AuthorityTransaction<'_, '_>,
    candidate: &Candidate,
) -> Result<()> {
    let subject = AuthenticatedSubject::from_authenticated_identity(&candidate.owner)
        .map_err(original_error)?;
    let namespace = authority.semantic_store();
    let preparation = crate::storage::read_preparation_record(
        authority.sql(),
        &subject,
        namespace,
        &candidate.command_id,
        candidate.kind,
    )
    .await
    .map_err(original_error)?;
    runtime_generation::diagnostic::request(
        namespace,
        &candidate.owner,
        candidate.kind,
        &preparation.id,
        &candidate.command_id,
    )?;
    let work = &candidate.original_binding;
    if preparation.state != "READY"
        || work["work_id"] != candidate.run_id.as_str()
        || work["actor"] != candidate.owner
        || work["generation_fingerprint"] != candidate.generation
        || work["reason"] != "research"
        || preparation.outputs["runtime_work_binding"] != candidate.original_binding
        || preparation.accepted["input"]["preparation_command_id"] != preparation.id
        || preparation.accepted["input"]["runtime_generation_fingerprint"] != candidate.generation
        || preparation.outputs["specification"]["runtime_generation_fingerprint"]
            != candidate.generation
    {
        return Err(Error::Mismatch);
    }
    // 复用受理回执对原准备全文、授权、规范和冻结绑定的关联校验。
    let receipt = crate::storage::admission_receipt(
        authority,
        &subject,
        &candidate.command_id,
        candidate.kind,
        &preparation.accepted,
        &preparation.outputs,
        None,
    )
    .await
    .map_err(original_error)?
    .ok_or(Error::Missing)?;
    if receipt["run_id"] != candidate.run_id.as_str()
        || receipt["specification_fingerprint"] != candidate.specification_fingerprint
        || receipt["binding_fingerprint"] != candidate.binding_fingerprint
    {
        return Err(Error::Mismatch);
    }
    Ok(())
}

async fn original(
    authority: &AuthorityTransaction<'_, '_>,
    kind: RunCommandKind,
    id: &CommandId,
    binding: Row,
) -> Result<Candidate> {
    let digest: &str = binding.get(0);
    let body: &str = binding.get(1);
    let frozen = parse_record(body.as_bytes(), BINDING_LIMIT).map_err(|_| Error::Mismatch)?;
    let namespace = authority.semantic_store();
    let owner: &str = binding.get(3);
    let specification: &str = binding.get(4);
    let admission: &str = binding.get(5);
    let generation = frozen["runtime_generation"]
        .as_str()
        .ok_or(Error::Missing)?;
    let (canonical_body, fingerprint) = canonical(&frozen).map_err(|_| Error::Mismatch)?;
    if fingerprint != digest
        || canonical_body != body
        || binding.get::<_, &str>(2) != namespace
        || frozen["kind"] != tables(kind).1
        || frozen["scope"]["run_id"] != id.as_str()
        || frozen["scope"]["namespace"] != namespace
        || frozen["scope"]["owner"] != owner
        || frozen["specification_fingerprint"] != specification
    {
        return Err(Error::Mismatch);
    }
    runtime_generation::diagnostic::work(owner, kind, id.as_str())?;
    if kind == RunCommandKind::Backtest {
        let candidate = crate::admission::verify_backtest_candidate(authority.sql(), id, &frozen)
            .await
            .map_err(original_error)?;
        if candidate.kind != kind
            || candidate.run_id != *id
            || candidate.owner != owner
            || candidate.binding_fingerprint != digest
            || candidate.specification_fingerprint != specification
            || candidate.admission_fingerprint != admission
            || candidate.authorization_fingerprint != admission
            || candidate.generation != generation
            || candidate.original_binding != frozen["runtime_work_binding"]
            || backtest_run_id(&candidate.command_id) != id.as_str()
        {
            return Err(Error::Mismatch);
        }
        // verify_backtest_candidate 已从 READY/CONFIRMED 原准备重建并核对整个绑定。
        if runtime_generation::diagnostic::ENABLED {
            runtime_generation::diagnostic::request(
                namespace,
                owner,
                kind,
                frozen["preparation_command_id"]
                    .as_str()
                    .ok_or(Error::Mismatch)?,
                &candidate.command_id,
            )?;
        }
        return Ok(candidate);
    }
    let row = authority.sql().query_opt(
        "SELECT a.command_id::text,a.fingerprint,r.revision,
            r.origin_kind='GENERAL' AND r.specification_schema_version=6
            AND r.specification_fingerprint=$2 AND r.admission_resolution_fingerprint=$3
            AND encode(sha256(convert_to(r.specification_payload,'UTF8')),'hex')=$2
            AND r.specification_payload::jsonb->>'runtime_generation_fingerprint'=$4
            AND a.payload::jsonb->>'actor_id'=$5 AND a.payload::jsonb->>'semantic_store_id'=$6
            AND a.payload::jsonb->>'command_id'=a.command_id::text AND a.payload::jsonb->>'run_id'=r.run_id::text
            AND a.payload::jsonb->>'command_fingerprint'=c.command_fingerprint
            AND a.payload::jsonb->>'specification_fingerprint'=$2
            AND a.payload::jsonb->>'novelty_admission_fingerprint'=$3
            AND a.payload::jsonb->'prepared_inputs'->'frozen_binding'=$7::text::jsonb
            AND c.command_kind='CREATE_RESEARCH_RUN' AND c.outcome_kind='RESEARCH_RUN'
            AND c.outcome_id=r.run_id::text AND c.accepted_at=r.queued_at
            AND n.admission_fingerprint=$3 AND n.runtime_work_id=r.run_id::text
         FROM public.research_run r JOIN public.research_factor_study_authorization a USING(run_id)
         JOIN public.research_novelty_admission n USING(run_id,command_id)
         JOIN public.product_command_admission d USING(command_id,command_fingerprint)
         JOIN public.product_command_receipt c USING(command_id,command_fingerprint,command_kind)
         WHERE r.run_id=$1::text::uuid",
        &[&id.as_str(),&specification,&admission,&generation,&owner,&namespace,&body]
    ).await?.ok_or(Error::Missing)?;
    let command_id = CommandId::parse(row.get(0)).map_err(|_| Error::Mismatch)?;
    if row.get::<_, Option<bool>>(3) != Some(true) || research_run_id(&command_id) != id.as_str() {
        return Err(Error::Mismatch);
    }
    let candidate = Candidate {
        backtest_profile: None,
        minute_source: None,
        kind,
        owner: owner.into(),
        command_id,
        run_id: id.clone(),
        generation: generation.into(),
        original_binding: frozen["runtime_work_binding"].clone(),
        specification_fingerprint: specification.into(),
        admission_fingerprint: admission.into(),
        binding_fingerprint: digest.into(),
        authorization_fingerprint: row.get(1),
        revision: row.get(2),
    };
    if runtime_generation::diagnostic::ENABLED {
        check_research_preparation(authority, &candidate).await?;
    }
    Ok(candidate)
}

fn read_lease(row: &Row) -> Result<Lease> {
    Ok(Lease {
        claimed: row.try_get("claimed_at")?,
        heartbeat: row.try_get("last_heartbeat_at")?,
        expires: row.try_get("lease_expires_at")?,
    })
}

fn attempt_record(a: &Row) -> Result<history::Record<'_>> {
    if !uuid4(a.try_get(1)?)
        || !uuid4(a.try_get(0)?)
        || a.try_get::<_, Option<bool>>(5)? != Some(true)
    {
        return Err(Error::Mismatch);
    }
    Ok(history::Record {
        number: a.try_get(2)?,
        state: a.try_get(3)?,
        code: a.try_get(4)?,
        fence: a.try_get(6)?,
        phase: a.try_get("failure_phase")?,
        detail: a.try_get("failure_detail")?,
        lease: read_lease(a)?,
        finished: a.try_get("finished_at")?,
    })
}

/// This value never leaves the transaction that locked both sets of rows.
struct ConfirmedUnpublished {
    run: Candidate,
    state: String,
    tries: i32,
    last_fence: i64,
    active: Option<Active>,
}

/// Exact observation uses NOWAIT. Heartbeats may wait within the shorter
/// original lock timeout and must check the database clock after that wait.
async fn unpublished(
    authority: &AuthorityTransaction<'_, '_>,
    kind: RunCommandKind,
    id: &CommandId,
    wait: bool,
) -> Result<ConfirmedUnpublished> {
    let locked = inspect_unpublished(authority, kind, id, wait).await?;
    if locked.state == "FAILED" {
        return Err(Error::Lost);
    }
    Ok(locked)
}

async fn inspect_unpublished(
    authority: &AuthorityTransaction<'_, '_>,
    kind: RunCommandKind,
    id: &CommandId,
    wait: bool,
) -> Result<ConfirmedUnpublished> {
    let tx = authority.sql();
    let (_, job) = tables(kind);
    let (row, attempts) = renewal::lock(tx, kind, id.as_str(), wait)
        .await
        .map_err(|e| {
            if !wait && e.code() == Some(&SqlState::LOCK_NOT_AVAILABLE) {
                Error::Unresolved
            } else {
                e.into()
            }
        })?
        .ok_or(Error::Missing)?;
    // The original Run lock survives SET LOCAL ROLE and restoration. A manifest
    // alone cannot prove a winner. Only a full publication read may do that.
    let (binding, published, members) = authority.job_publisher(async |tx| {
        let facts = tx.query_one(
            "SELECT EXISTS(SELECT FROM public.job_publication WHERE job_kind=$2 AND run_id=$1::text::uuid),
                    EXISTS(SELECT FROM public.job_result_member WHERE job_kind=$2 AND run_id=$1::text::uuid)",
             &[&id.as_str(),&job]).await?;
        Ok::<_,Error>((read_binding(tx,kind,id).await?,facts.get::<_,bool>(0),facts.get::<_,bool>(1)))
    }).await?;
    if published {
        return Err(Error::PublicationUnverified);
    }
    if members
        || row.get::<_, Option<bool>>(2) != Some(true)
        || attempts.len() > MAX_ATTEMPTS as usize
    {
        return Err(Error::Mismatch);
    }
    let run = original(authority, kind, id, binding.ok_or(Error::Missing)?).await?;
    let state: String = row.get(0);
    let revision: i64 = row.get(1);
    if run.revision != revision || state == "COMPLETED" {
        return Err(Error::Mismatch);
    }
    let tries = attempts.len() as i32;
    check_revision(kind, &state, revision, row.try_get(3)?, tries)?;
    let mut active = None;
    let mut previous = None;
    for a in &attempts {
        let record = attempt_record(a)?;
        if !record.valid(kind, &state, tries, previous.as_ref()) {
            return Err(Error::Mismatch);
        }
        if record.state == "ACTIVE" {
            active = Some(Active {
                id: CommandId::parse(a.try_get(0)?).map_err(|_| Error::Mismatch)?,
                worker: a.try_get(1)?,
                number: record.number,
                fence: record.fence,
                lease: record.lease,
            });
        }
        previous = Some(record);
    }
    Ok(ConfirmedUnpublished {
        run,
        state,
        tries,
        last_fence: previous.map_or(0, |a| a.fence),
        active,
    })
}

/// 研究接管只增加尝试号。回测还会推进 Run 修订并登记最后一次尝试。
pub(super) fn check_revision(
    kind: RunCommandKind,
    state: &str,
    revision: i64,
    last: Option<i32>,
    tries: i32,
) -> Result<()> {
    if !(0..=MAX_ATTEMPTS).contains(&tries) {
        return Err(Error::Mismatch);
    }
    let version = match kind {
        RunCommandKind::Research => revision,
        RunCommandKind::Backtest if last == Some(tries) => revision
            .checked_sub(i64::from((tries - 1).max(0)))
            .ok_or(Error::Mismatch)?,
        _ => return Err(Error::Mismatch),
    };
    match (state, version, tries) {
        ("QUEUED", 0, 0)
        | ("RUNNING", 1, 1..)
        | ("CANCEL_REQUESTED", 2, 1..)
        | ("CANCELLED", 1, 0)
        | ("CANCELLED", 3, 1..)
        | ("FAILED" | "COMPLETED", 2, 1..) => Ok(()),
        _ => Err(Error::Mismatch),
    }
}

impl ConfirmedUnpublished {
    // 在 Run 锁内从 CONFIRMED 原件重新取得来源。按签发顺序取得共享授权锁，
    // 防止装配期间的撤权被旧候选覆盖。失败和取消收尾不再使用计算授权。
    async fn require_execution_grants(
        &self,
        authority: &AuthorityTransaction<'_, '_>,
    ) -> Result<()> {
        let Some(source) = &self.run.minute_source else {
            return Ok(());
        };
        let owner = AuthenticatedSubject::from_authenticated_identity(&self.run.owner)
            .map_err(original_error)?;
        crate::market_source::references::check_run_source_access(authority, &owner, source)
            .await
            .map_err(|error| match error {
                AdmissionError::Denied => Error::Denied,
                other => original_error(other),
            })
    }

    async fn hold(&self, tx: &Transaction<'_>, proof: &VerifiedExecution) -> Result<ExecutionHold> {
        proof.verify_identity(
            self.run.kind,
            &self.run.run_id,
            &self.run.owner,
            &self.run.generation,
            &self.run.original_binding,
        )?;
        // Run/Attempt history triggers update this row. Take it before the
        // filesystem barrier, not inside a trigger after acquiring the barrier.
        tx.query_opt("SELECT singleton FROM public.research_source_history_frontier WHERE singleton FOR UPDATE",&[])
            .await?.ok_or(Error::Missing)?;
        Ok(proof.hold()?)
    }

    async fn expire(&mut self, tx: &Transaction<'_>) -> Result<()> {
        let Some(active) = &self.active else {
            return Ok(());
        };
        let (table, _) = tables(self.run.kind);
        let (phase, code, detail) = history::EXPIRED;
        let run = self.run.run_id.as_str();
        let id = active.id.as_str();
        let mut args: Vec<&(dyn tokio_postgres::types::ToSql + Sync)> = vec![
            &run,
            &id,
            &active.worker,
            &active.number,
            &active.fence,
            &code,
            &detail,
        ];
        let (failure_phase, fence) = match self.run.kind {
            RunCommandKind::Research => {
                args.push(&phase);
                ("failure_phase=$8,", "attempt_number::bigint")
            }
            RunCommandKind::Backtest => ("", "fencing_token"),
        };
        let changed = tx
            .execute(
                &format!(
                    "WITH t AS MATERIALIZED (SELECT clock_timestamp() AS at)
             UPDATE public.{table}_attempt a SET state='EXPIRED',finished_at=t.at,
               {failure_phase}failure_code=$6,failure_detail=$7
             FROM t WHERE run_id=$1::text::uuid AND attempt_id=$2::text::uuid
               AND worker_instance_id=$3::text::uuid AND attempt_number=$4 AND state='ACTIVE'
               AND {fence}=$5 AND {EXPIRED_LEASE}"
                ),
                &args,
            )
            .await?;
        if changed == 1 {
            self.active = None;
        }
        Ok(())
    }

    // Terminal updates require both the locked unpublished revision and an
    // empty ACTIVE set, including after a just-fenced expiry or failure.
    async fn finish(&self, tx: &Transaction<'_>, failure: Option<Failure>) -> Result<()> {
        let (table, _) = tables(self.run.kind);
        let (state, phase, code, detail) = match self.state.as_str() {
            "CANCEL_REQUESTED" | "QUEUED" if failure.is_none() => ("CANCELLED", None, None, None),
            "RUNNING" => {
                let (phase, code, detail) = match failure {
                    Some(f) if !retryable(f.reason().1) => f.for_job(self.run.kind),
                    _ if self.tries == MAX_ATTEMPTS => (
                        "OPERATIONAL",
                        "ATTEMPT_LIMIT_EXHAUSTED",
                        match self.run.kind {
                            RunCommandKind::Research => "研究作业已用尽尝试次数",
                            RunCommandKind::Backtest => "回测作业已用尽尝试次数",
                        },
                    ),
                    _ => return Err(Error::Mismatch),
                };
                ("FAILED", Some(phase), Some(code), Some(detail))
            }
            _ => return Err(Error::Mismatch),
        };
        let changed = tx.execute(
            &format!("UPDATE public.{table} r SET revision=r.revision+1,state=$4,finished_at=$5,
              failure_phase=$6,failure_code=$7,failure_detail=$8
             WHERE r.run_id=$1::text::uuid AND r.revision=$2 AND r.state=$3
               AND NOT EXISTS (SELECT FROM public.{table}_attempt a WHERE a.run_id=r.run_id AND a.state='ACTIVE')"),
             &[&self.run.run_id.as_str(),&self.run.revision,&self.state,&state,
               &SystemTime::now(),&phase,&code,&detail]).await?;
        if changed != 1 {
            return Err(Error::Lost);
        }
        Ok(())
    }
}

fn deadline(began: Instant, micros: i64) -> Result<Instant> {
    let remaining = u64::try_from(micros).map_err(|_| StorageError::Unavailable)?;
    if u128::from(remaining) > Lease::TERM.as_micros() {
        return Err(Error::Mismatch);
    }
    let until = began + Duration::from_micros(remaining);
    if until <= Instant::now() {
        return Err(StorageError::Unavailable.into());
    }
    Ok(until)
}

pub(crate) async fn claim(
    session: &mut AuthoritySession,
    selected: &Candidate,
    proof: &VerifiedExecution,
    worker: &str,
    #[cfg(feature = "worker-launch-diagnostic")] slot: usize,
    execution: Option<(&str, &str)>,
    draining: &mut crate::worker::Shutdown,
) -> Result<Option<Claim>> {
    if !uuid4(worker)
        || execution.is_some_and(|(specification, admission)| {
            selected.specification_fingerprint != specification
                || selected.admission_fingerprint != admission
        })
    {
        return Err(Error::Mismatch);
    }
    let began = Instant::now();
    let attempt_id = random_id()?;
    let outcome = session.durable_claim(draining, async |authority| {
        let tx = authority.sql();
        let (table,_)=tables(selected.kind);
        let eligible=queue::eligible(selected.kind);
        // Lock only the current preverified entry. With A busy, an unqualified
        // LIMIT 1 SKIP LOCKED could take B and discard it while comparing A.
        let row = tx.query_opt(
            &format!("SELECT r.run_id::text FROM public.{table} r WHERE {eligible} AND r.run_id=$2::text::uuid
                FOR UPDATE OF r SKIP LOCKED"),
            &[&selected.generation, &selected.run_id.as_str()],
        ).await?;
        let Some(row) = row else {
            // Never infer absence of an Attempt or publication from a skipped
            // row. A confirmed cancellation before the lock needs no dispatch.
            let observed = tx.query_opt(
                &format!("SELECT state,revision FROM public.{table} WHERE run_id=$1::text::uuid"),
                &[&selected.run_id.as_str()],
            ).await?.ok_or(Error::Missing)?;
            if observed.get::<_,i64>(1)!=selected.revision
                && observed.get::<_,&str>(0)=="CANCELLED" {
                return Ok::<_,Error>(None);
            }
            return Err(Error::Unresolved);
        };
        let locked_id = CommandId::parse(row.get(0)).map_err(|_| Error::Mismatch)?;
        if locked_id != selected.run_id {
            return Err(Error::Mismatch);
        }
        let mut locked = unpublished(authority,selected.kind,&locked_id,false).await?;
        if locked.run!=*selected {
            let mut updated = selected.clone();
            updated.revision = locked.run.revision;
            if updated!=locked.run {return Err(Error::Mismatch)}
            // 原控制会话可能在本页装配期间提交取消。只接受同一原件的这一步
            // 修订，且只能进入下方的取消收尾，不能拿旧修订派发。
            if locked.state!="CANCEL_REQUESTED"
                || selected.revision.checked_add(1)!=Some(locked.run.revision) {
                return Err(Error::Unresolved);
            }
        }
        let executing = locked.state != "CANCEL_REQUESTED";
        let check = if executing {
            runtime_generation::diagnostic::QueueCheck::Execute { run: &locked.run.run_id }
        } else {
            runtime_generation::diagnostic::QueueCheck::Observe
        };
        queue::check_pending(authority, &selected.generation, check).await?;
        if runtime_generation::diagnostic::ENABLED && executing && locked.tries != 0 {
            return Err(Error::OutsideScope);
        }
        #[cfg(feature = "worker-launch-diagnostic")]
        if executing {
            runtime_generation::diagnostic::launch_action(
                locked.run.kind, &locked.run.run_id, &locked.run.command_id, locked.tries + 1, slot,
            )?;
        }
        if executing && locked.tries < MAX_ATTEMPTS {
            locked.require_execution_grants(authority).await?;
        }
        let hold = locked.hold(tx,proof).await?;
        locked.expire(tx).await?;
        if locked.active.is_some() {return Ok(Some((None,hold)))}
        if locked.state=="CANCEL_REQUESTED" || locked.tries==MAX_ATTEMPTS {
            locked.finish(tx,None).await?;
            return Ok(Some((None,hold)));
        }
        // A scheduler hint can skip loading compute input. It never permits
        // execution or substitutes for locked publication and expiry checks.
        if execution.is_none() {return Err(Error::Mismatch)}
        let run = selected.run_id.as_str();
        let number = locked.tries + 1;
        let fence=locked.last_fence.checked_add(1).ok_or(Error::Mismatch)?;
        if selected.kind==RunCommandKind::Backtest {
            let changed=tx.execute(
                "UPDATE public.backtest_run SET state='RUNNING',revision=revision+1,
                    started_at=COALESCE(started_at,$3),last_attempt_number=last_attempt_number+1
                 WHERE run_id=$1::text::uuid AND revision=$2 AND last_attempt_number=$4 AND state=$5",
                &[&run,&locked.run.revision,&SystemTime::now(),&locked.tries,&locked.state]).await?;
            if changed!=1 {return Err(Error::Lost)}
            locked.run.revision+=1;
        } else if locked.state=="QUEUED" {
            let changed = tx.execute(
                "UPDATE public.research_run SET state='RUNNING',revision=revision+1,started_at=$3
                 WHERE run_id=$1::text::uuid AND revision=$2 AND state='QUEUED'",
                &[&run,&locked.run.revision,&SystemTime::now()]).await?;
            if changed!=1 {return Err(Error::Lost)}
            locked.run.revision+=1;
        }
        let row = tx.query_opt(
            &claim_sql::insert(selected.kind),
            &[&attempt_id.as_str(),&run,&number,&worker,&locked.run.revision,&fence]).await?.ok_or(Error::Lost)?;
        let lease = read_lease(&row)?;
        if !lease.initial() { return Err(Error::Mismatch); }
        let valid_until = deadline(began, row.try_get(0)?)?;
        let active = Active { id: attempt_id, worker: worker.into(), number, fence, lease };
        Ok(Some((Some(Claim {
            original: locked.run,
            backend: authority.backend().clone(),
            active,
            valid_until,
        }),hold)))
    }).await;
    let Some((Some(claim), _hold)) = checked(session, outcome)? else {
        return Ok(None);
    };
    if claim.valid_until <= Instant::now() {
        session.revoke();
        return Err(StorageError::Unavailable.into());
    }
    Ok(Some(claim))
}

enum Operation {
    Check,
    Renew,
    Finish(Stopped),
}

async fn own(
    session: &mut AuthoritySession,
    claim: &mut Claim,
    proof: &VerifiedExecution,
    operation: Operation,
) -> Result<Ownership> {
    let began = Instant::now();
    let outcome = session.durable(async |authority| {
        if authority.backend()!=&claim.backend { return Err(Error::Lost); }
        let tx = authority.sql();
        let (table,_)=tables(claim.kind());
        let locked = unpublished(authority,claim.kind(),claim.run_id(),true).await?;
        queue::check_scope(authority,&claim.original.generation).await?;
        let cancelling = locked.state=="CANCEL_REQUESTED";
        let mut expected = claim.original.clone();
        if cancelling {expected.revision+=1;}
        if locked.run != expected || !claim.active.matches_locked(locked.active.as_ref()) {
            return Err(Error::Lost)
        }
        // 派发和交接都要取当前授权。续租、取消和失败收尾沿用原持权检查。
        if !cancelling && matches!(operation, Operation::Check) {
            locked.require_execution_grants(authority).await?;
        }
        let hold = locked.hold(tx,proof).await?;
        let identity = lease::Identity {
            kind: claim.kind(),
            run: claim.run_id().as_str(),
            attempt: claim.attempt_id().as_str(),
            worker: claim.worker(),
            number: claim.number(),
            revision: locked.run.revision,
            state: &locked.state,
            fence: claim.fence(),
        };
        let args = &identity.args();
        let ownership = identity.ownership();
        let mut lease = claim.active.lease;
        let mut until = claim.valid_until;
        let result = match operation {
            Operation::Check | Operation::Renew => {
                let renewing = matches!(operation,Operation::Renew) && !cancelling;
                let sql = if renewing {
                    if identity.eligibility(tx).await?.1 == Eligibility::Lost {
                        return Err(Error::Lost);
                    }
                    format!("{CLOCK} UPDATE public.{table}_attempt a
                        SET last_heartbeat_at=t.at,lease_expires_at=t.at+interval '120 seconds'
                        FROM t WHERE {ownership} AND a.last_heartbeat_at<t.at
                        RETURNING floor(extract(epoch FROM a.lease_expires_at-clock_timestamp())*1000000)::bigint,
                                  a.claimed_at,a.last_heartbeat_at,a.lease_expires_at")
                } else {
                    format!("{CLOCK} SELECT floor(extract(epoch FROM a.lease_expires_at-t.at)*1000000)::bigint
                        FROM public.{table}_attempt a CROSS JOIN t WHERE {ownership}")
                };
                let row = tx.query_opt(&sql,args).await?.ok_or(Error::Lost)?;
                if cancelling {
                    Ownership::CancelRequested
                } else {
                    let observed = deadline(began,row.try_get(0)?)?;
                    if renewing {
                        lease = read_lease(&row)?;
                        if !claim.active.lease.renewed_by(lease) { return Err(Error::Lost); }
                        until = observed;
                    } else {
                        // 只读检查没有续租，不能把较晚的观察当成新的派发期限。
                        until = until.min(observed);
                    }
                    Ownership::Active
                }
            }
            Operation::Finish(reported) => {
                let stopped = reported.resolve(&locked.state).ok_or(Error::Lost)?;
                let (state,failure,phase,code,detail) = match stopped {
                    Stopped::Cancelled => ("CANCELLED",None,None,None,None),
                    Stopped::Failed(f) => {
                        let (phase,code,detail) = f.for_job(claim.kind());
                        ("FAILED",Some(f),Some(phase),Some(code),Some(detail))
                    }
                };
                let mut args=args.to_vec();
                args.extend_from_slice(&[&state,&code,&detail]);
                let phase_column=match claim.kind() {
                    RunCommandKind::Research=>{args.push(&phase);",failure_phase=$11"},
                    RunCommandKind::Backtest=>"",
                };
                let changed = tx.execute(&format!("{CLOCK} UPDATE public.{table}_attempt a
                    SET state=$8,finished_at=t.at,failure_code=$9,failure_detail=$10{phase_column}
                    FROM t WHERE {ownership}"),&args).await?;
                if changed!=1 {return Err(Error::Lost)}
                if stopped.finishes_run(locked.tries) {
                    locked.finish(tx,failure).await?;
                }
                Ownership::Stopped(stopped)
            }
        };
        Ok::<_,Error>((result,hold,lease,until))
    }).await;
    match checked(session, outcome) {
        Ok((Ownership::Active, _hold, lease, until)) => {
            if until <= Instant::now() {
                session.revoke();
                return Err(StorageError::Unavailable.into());
            }
            // 已核实原事务提交和会话恢复。丢回执时绝不推进本地租约。
            claim.active.lease = lease;
            claim.valid_until = until;
            Ok(Ownership::Active)
        }
        Ok((result, ..)) => Ok(result),
        Err(Error::Lost) if matches!(operation, Operation::Renew | Operation::Check) => {
            Ok(Ownership::Lost)
        }
        Err(error) => Err(error),
    }
}

pub(crate) async fn check(
    session: &mut AuthoritySession,
    claim: &mut Claim,
    proof: &VerifiedExecution,
) -> Result<Ownership> {
    own(session, claim, proof, Operation::Check).await
}

pub(crate) async fn renew(
    session: &mut AuthoritySession,
    claim: &mut Claim,
    proof: &VerifiedExecution,
) -> Result<Ownership> {
    own(session, claim, proof, Operation::Renew).await
}

pub(crate) async fn finish_stopped(
    session: &mut AuthoritySession,
    claim: &mut Claim,
    proof: &VerifiedExecution,
    reported: Stopped,
) -> Result<Stopped> {
    match own(session, claim, proof, Operation::Finish(reported)).await? {
        Ownership::Stopped(committed) => Ok(committed),
        _ => Err(Error::Lost),
    }
}

/// Natural Run cancellation, without a new idempotency key (ADR 0104).
/// Verify the historical grant independent of executable or market availability.
pub(crate) async fn request_cancel(
    session: &mut AuthoritySession,
    subject: &AuthenticatedSubject,
    command: &CommandId,
    kind: RunCommandKind,
) -> Result<()> {
    let run = match kind {
        RunCommandKind::Research => research_run_id(command),
        RunCommandKind::Backtest => backtest_run_id(command),
    };
    let id = CommandId::parse(&run).map_err(|_| Error::Mismatch)?;
    let outcome = session.durable(async |authority| {
        let tx = authority.sql();
        let (table,_)=tables(kind);
        let params: &[&(dyn tokio_postgres::types::ToSql + Sync)] =
            &[&command.as_str(), &id.as_str(), &subject.id()];
        let authorized = match kind {
            RunCommandKind::Research => {
                // 同一主体的不同 HTTP 凭据可有不同来源范围。只使用原受理授权，
                // 在判断能否取消前核对修订，避免向无权调用方透露发布状态。
                let row = tx.query_opt(
                    "SELECT (payload::jsonb->'request'->'sources')::text
                     FROM public.research_factor_study_authorization
                     WHERE command_id=$1::text::uuid AND run_id=$2::text::uuid
                       AND payload::jsonb->>'actor_id'=$3",
                    params,
                ).await?.ok_or(Error::Denied)?;
                subject.allows_stored_research_sources(row.try_get(0)?)
            }
            RunCommandKind::Backtest => tx.query_one(
                "SELECT EXISTS (SELECT FROM public.backtest_run r
              JOIN public.product_command_receipt c ON c.outcome_id=r.run_id::text AND c.accepted_at=r.queued_at
              JOIN public.research_preparation p ON p.command_id::text=r.admission_resolution_payload->>'preparation_command_id'
              WHERE c.command_id=$1::text::uuid AND c.command_kind='CREATE_BACKTEST_RUN' AND c.outcome_kind='BACKTEST_RUN'
                AND r.run_id=$2::text::uuid AND r.admission_resolution_schema_version=3
                AND r.admission_resolution_payload->>'owner'=$3 AND r.admission_resolution_payload->>'command_id'=$1
                AND p.owner=$3 AND p.preparation_kind='BACKTEST_PREPARATION' AND p.state='READY'
                AND p.accepted_payload::jsonb->'input'->>'backtest_command_id'=$1)",
                params,
            ).await?.try_get(0)?,
        };
        if !authorized {
            return Err(Error::Denied);
        }
        // 已授权的原命令在持锁后见到发布记录，即失去取消资格。这里仅拒绝修改，
        // 不向调用方证明发布成功，完整结果仍由独立 reader 查证。
        let locked = match unpublished(authority,kind,&id,false).await {
            Err(Error::PublicationUnverified) => return Err(Error::Lost),
            other => other?,
        };
        if locked.run.owner!=subject.id() || locked.run.command_id!=*command {return Err(Error::Denied)}
        queue::check_scope(authority, &locked.run.generation).await?;
        match locked.state.as_str() {
            "QUEUED" => locked.finish(tx,None).await,
            "CANCEL_REQUESTED"|"CANCELLED" => Ok(()),
            "RUNNING" => {
                let changed=tx.execute(
                    &format!("UPDATE public.{table} SET state='CANCEL_REQUESTED',revision=revision+1,cancel_requested_at=$3
                     WHERE run_id=$1::text::uuid AND revision=$2 AND state='RUNNING'"),
                    &[&id.as_str(),&locked.run.revision,&SystemTime::now()]).await?;
                if changed!=1 {return Err(Error::Lost)}
                Ok(())
            }
            _=> Err(Error::Lost),
        }
    }).await;
    checked(session, outcome)
}

#[cfg(test)]
mod tests {
    use super::{
        Duration, RunCommandKind, SystemTime,
        history::{Lease, Record},
    };

    #[test]
    fn winner_is_last_and_finishes_strictly_before_lease_expiry() {
        let at = SystemTime::UNIX_EPOCH;
        let mut winner = Record {
            number: 1,
            fence: 1,
            lease: Lease {
                claimed: at,
                heartbeat: at,
                expires: at + Lease::TERM,
            },
            finished: Some(at + Duration::from_secs(1)),
            state: "SUCCEEDED",
            phase: None,
            code: None,
            detail: None,
        };
        for kind in [RunCommandKind::Research, RunCommandKind::Backtest] {
            assert!(winner.valid(kind, "COMPLETED", 1, None));
            assert!(!winner.valid(kind, "RUNNING", 1, None));
            assert!(!winner.valid(kind, "COMPLETED", 2, None));
        }
        winner.finished = Some(winner.lease.expires);
        assert!(!winner.valid(RunCommandKind::Research, "COMPLETED", 1, None));
    }
}
