//! 同一原 Run 的完整发布、锁内观察与独立快照读取。
use super::{
    AuthoritySession, PostgresSettings, StorageError,
    admission::canonical,
    attempt::{
        self, Claim,
        success::{self, AttemptIdentity, Locked},
    },
};
use crate::{
    admission::{AuthenticatedSubject, CommandId, RunCommandKind},
    memory::MemoryReservation,
    publication::{self, Member, Prepared, References},
    runtime_generation::VerifiedExecution,
    storage::sha256_hex,
};
use onlyalpha_json::{Value, json, parse_record};
use std::fmt;
use tokio_postgres::{Transaction, error::SqlState};

mod blocks;
mod readback;
mod status;
#[cfg(test)]
pub(crate) use status::history::assert_research_history;
pub(crate) use status::{
    history::{history, research_history, validate_history_query, validate_research_history_query},
    research_publication_visible, snapshot,
};
mod sql;
use attempt::tables;
use readback::Scope;
#[cfg(test)]
mod tests;

pub(crate) struct Published {
    pub(crate) statistics: Option<Value>,
    pub(crate) members: Vec<Member>,
    pub(crate) fingerprint: String,
    pub(crate) binding: Value,
    pub(crate) attempt: CommandId,
}

pub(crate) struct ConfirmedUnpublished {
    pub(crate) binding_fingerprint: String,
    pub(crate) revision: i64,
    pub(crate) state: String,
}

pub(crate) enum Observation<T = Published> {
    Published(T),
    Unpublished(ConfirmedUnpublished),
    Unresolved,
}

pub(crate) enum Outcome {
    Published(String),
    AlreadyPublished(String),
    CancelRequested,
    OwnershipLost,
}

#[derive(Debug)]
pub(crate) enum Error {
    Storage(StorageError),
    Conflict,
    MissingEvidence,
    NotPublished,
    Mismatch,
    Integrity,
    Denied,
    BudgetExceeded,
    OwnershipLost,
    Unresolved,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Storage(error) => return error.fmt(f),
            Self::Conflict => "原获胜尝试的结果与正式发布冲突",
            Self::MissingEvidence => "缺少原作业或正式结果",
            Self::NotPublished => "当前快照中原作业尚无正式发布",
            Self::Mismatch => "结果身份与原作业不一致",
            Self::Integrity => "发布内容或执行历史不完整",
            Self::Denied => "无权访问该作业结果",
            Self::BudgetExceeded => "正式结果超出读取或发布预算",
            Self::OwnershipLost => "原尝试已失去执行权",
            Self::Unresolved => "原作业仍未决",
        })
    }
}

impl From<StorageError> for Error {
    fn from(value: StorageError) -> Self {
        Self::Storage(value)
    }
}

impl From<tokio_postgres::Error> for Error {
    fn from(value: tokio_postgres::Error) -> Self {
        match value.code() {
            Some(&SqlState::INSUFFICIENT_PRIVILEGE) => Self::Denied,
            Some(&SqlState::CHECK_VIOLATION | &SqlState::RAISE_EXCEPTION) => Self::Integrity,
            Some(&SqlState::UNIQUE_VIOLATION) => Self::Conflict,
            _ => Self::Storage(StorageError::Unavailable),
        }
    }
}

impl From<attempt::Error> for Error {
    fn from(value: attempt::Error) -> Self {
        match value {
            attempt::Error::Storage(e) => Self::Storage(e),
            attempt::Error::Unresolved => Self::Unresolved,
            attempt::Error::Missing => Self::MissingEvidence,
            attempt::Error::Denied | attempt::Error::OutsideScope => Self::Denied,
            attempt::Error::Lost => Self::OwnershipLost,
            attempt::Error::Runtime(_) => Self::Storage(StorageError::Unavailable),
            attempt::Error::Mismatch | attempt::Error::PublicationUnverified => Self::Integrity,
        }
    }
}

type Result<T> = std::result::Result<T, Error>;

pub(crate) struct Inventory {
    manifest: String,
    fingerprint: String,
    digests: Vec<String>,
    layouts: Vec<blocks::Layout>,
    causal: String,
}

impl Inventory {
    #[cfg(test)]
    pub(crate) fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    pub(crate) fn storage_bytes(
        &self,
        largest: usize,
    ) -> std::result::Result<(usize, usize), publication::Error> {
        let mut metadata = 0usize;
        let mut frame = 0usize;
        for layout in &self.layouts {
            let index = layout.header("").len();
            metadata = metadata
                .checked_add(index)
                .and_then(|n| n.checked_add(layout.count() as usize * std::mem::size_of::<usize>()))
                .ok_or(publication::Error::BudgetExceeded)?;
            frame = frame.max(index);
        }
        Ok((
            metadata,
            frame.max(if metadata == 0 {
                largest
            } else {
                blocks::BLOCK
            }),
        ))
    }
}

/// 在进入单写会话前完成大正文摘要。索引按候选顺序对应，清单按键排序。
pub(crate) fn inventory(binding: &str, members: &[Member]) -> Result<Inventory> {
    if members.len() != 4 {
        return Err(Error::Integrity);
    }
    publication::member_bytes(members.iter().map(|m| m.content.len()))
        .map_err(|_| Error::BudgetExceeded)?;
    let mut digests = Vec::with_capacity(4);
    let mut descriptors = Vec::with_capacity(4);
    let backtest = members.iter().any(|m| m.key == "execution_facts");
    let mut layouts = Vec::with_capacity(4);
    let mut causal = None;
    for member in members {
        if member.descriptor.len() > publication::DESCRIPTOR_LIMIT || member.key.len() > 512 {
            return Err(Error::BudgetExceeded);
        }
        let descriptor = parse_record(member.descriptor.as_bytes(), publication::DESCRIPTOR_LIMIT)
            .map_err(|_| Error::Integrity)?;
        let (body, descriptor_digest) = canonical(&descriptor).map_err(|_| Error::Integrity)?;
        if member.content.is_empty()
            || body != member.descriptor
            || descriptor["key"] != member.key
            || descriptor["kind"] != member.key.to_ascii_uppercase()
        {
            return Err(Error::Integrity);
        }
        let layout = blocks::Layout::plan(&member.content, backtest)?;
        let digest = sha256_hex(layout.header(&member.content).as_bytes());
        layouts.push(layout);
        if member.key == "causal_evidence" {
            causal = Some(digest.clone());
        }
        descriptors.push(json!({
            "key":member.key, "descriptor_fingerprint":descriptor_digest, "content_fingerprint":digest
        }));
        digests.push(digest);
    }
    descriptors.sort_unstable_by(|a, b| a["key"].as_str().cmp(&b["key"].as_str()));
    let (manifest, fingerprint) = manifest(binding, descriptors)?;
    Ok(Inventory {
        manifest,
        fingerprint,
        digests,
        layouts,
        causal: causal.ok_or(Error::Integrity)?,
    })
}

/// 生产、冷读、研究历史均按字节序核对同一份清单。
pub(crate) fn manifest(
    binding_fingerprint: &str,
    descriptors: Vec<Value>,
) -> Result<(String, String)> {
    if descriptors.len() != 4
        || descriptors
            .windows(2)
            .any(|items| items[0]["key"].as_str() >= items[1]["key"].as_str())
        || descriptors.iter().any(|item| {
            item["key"].as_str().is_none_or(str::is_empty)
                || !["descriptor_fingerprint", "content_fingerprint"]
                    .into_iter()
                    .all(|key| {
                        item[key]
                            .as_str()
                            .is_some_and(onlyalpha_wasm_host::is_valid_sha256_hex)
                    })
                || item.as_object().is_none_or(|fields| fields.len() != 3)
        })
        || !onlyalpha_wasm_host::is_valid_sha256_hex(binding_fingerprint)
    {
        return Err(Error::Integrity);
    }
    let pair = canonical(&json!({"contract":"PG_JOB_RESULT_V1",
        "binding_fingerprint": binding_fingerprint, "members": descriptors}))
    .map_err(|_| Error::Integrity)?;
    if pair.0.len() > 1024 * 1024 {
        return Err(Error::BudgetExceeded);
    }
    Ok(pair)
}

pub(crate) async fn read(
    session: AuthoritySession,
    subject: &AuthenticatedSubject,
    kind: RunCommandKind,
    run: &CommandId,
) -> Result<Published> {
    Ok(
        read_retaining(session, subject, kind, run, reserve_reader()?)
            .await?
            .0,
    )
}

// 独立读取和提交确认恢复没有常驻响应队列，二者共享读取额度。
fn reserve_reader() -> Result<MemoryReservation> {
    static READERS: std::sync::LazyLock<crate::memory::MemoryManager> =
        std::sync::LazyLock::new(publication::report_manager);
    publication::reserve_report(&READERS).map_err(|_| Error::BudgetExceeded)
}

/// 读取额度随原件一起移入阻塞验算，等待者退出也不会提前释放。
pub(crate) async fn read_retaining(
    mut session: AuthoritySession,
    subject: &AuthenticatedSubject,
    kind: RunCommandKind,
    run: &CommandId,
    mut retained: MemoryReservation,
) -> Result<(Published, MemoryReservation)> {
    if !session.is_reader() {
        return Err(Error::Denied);
    }
    let captured = session
        .snapshot(async |authority| {
            Scope::new(authority.semantic_store(), subject.id(), kind, run)
                .capture(authority.sql(), &mut retained)
                .await
        })
        .await?;
    drop(session);
    captured.verify_retaining(retained).await
}

/// 仅原写者可作未发布判断。先锁原行，发现发布则在同一事务完整重读。
async fn observe(
    session: &mut AuthoritySession,
    subject: &AuthenticatedSubject,
    kind: RunCommandKind,
    run: &CommandId,
) -> Result<Observation<(readback::Captured, MemoryReservation)>> {
    let result = session
        .durable(async |authority| {
            match success::inspect(authority, subject.id(), kind, run).await? {
                Some((binding_fingerprint, revision, state)) => {
                    Ok(Observation::Unpublished(ConfirmedUnpublished {
                        binding_fingerprint,
                        revision,
                        state,
                    }))
                }
                None => {
                    let scope = Scope::new(authority.semantic_store(), subject.id(), kind, run);
                    let mut held = reserve_reader()?;
                    let stored = authority
                        .job_publisher(async |tx| scope.capture(tx, &mut held).await)
                        .await?;
                    Ok(Observation::Published((stored, held)))
                }
            }
        })
        .await;
    match result {
        Err(Error::Unresolved) => Ok(Observation::Unresolved),
        other => other,
    }
}

/// 原会话已撤销后，重新取得宿主单写锁。不能取得时不签发未发布证明。
pub(crate) async fn recover(
    settings: &PostgresSettings,
    subject: &AuthenticatedSubject,
    kind: RunCommandKind,
    run: &CommandId,
) -> Result<Observation> {
    let mut session = match AuthoritySession::connect_writer(settings).await {
        Ok(session) => session,
        Err(StorageError::WriterAlreadyHeld) => return Ok(Observation::Unresolved),
        Err(error) => return Err(error.into()),
    };
    let observed = observe(&mut session, subject, kind, run).await?;
    session.release_writer().await?;
    Ok(match observed {
        Observation::Published((captured, held)) => {
            Observation::Published(captured.verify_retaining(held).await?.0)
        }
        Observation::Unpublished(fact) => Observation::Unpublished(fact),
        Observation::Unresolved => Observation::Unresolved,
    })
}

pub(crate) async fn publish(
    session: &mut AuthoritySession,
    claim: &Claim,
    proof: &VerifiedExecution,
    prepared: &Prepared,
) -> Result<Outcome> {
    if prepared.binding_fingerprint != claim.binding_fingerprint()
        || prepared.attempt != claim.attempt_id().as_str()
        || !readback::joined(
            &prepared.join,
            claim.run_id(),
            claim.generation(),
            claim.attempt_id(),
            claim.worker(),
            claim.number(),
            claim.fence(),
        )
    {
        return Err(Error::Mismatch);
    }
    let result = session
        .durable(async |authority| {
            let locked = success::lock(authority, claim, proof).await?;
            let hold = match locked {
                Locked::CancelRequested => return Ok((Outcome::CancelRequested, None)),
                Locked::Replay => None,
                Locked::Publish(hold) => Some(hold),
            };
            let scope = Scope::new(
                authority.semantic_store(),
                claim.owner(),
                claim.kind(),
                claim.run_id(),
            );
            let result = authority
                .job_publisher(async |tx| {
                    if hold.is_some() {
                        insert(tx, claim, prepared).await?;
                        tx.batch_execute("SET CONSTRAINTS ALL IMMEDIATE").await?;
                    }
                    scope.verify_candidate(tx, prepared).await?;
                    let digest = prepared.inventory.fingerprint.clone();
                    Ok::<_, Error>(if hold.is_some() {
                        Outcome::Published(digest)
                    } else {
                        Outcome::AlreadyPublished(digest)
                    })
                })
                .await?;
            // 保持 Generation 的生命周期锁，直到真实提交和角色恢复均已确认。
            Ok::<_, Error>((result, hold))
        })
        .await;
    match result {
        Ok((outcome, _held)) => Ok(outcome),
        Err(Error::OwnershipLost) => Ok(Outcome::OwnershipLost),
        Err(error) => Err(error),
    }
}

async fn insert(tx: &Transaction<'_>, claim: &Claim, prepared: &Prepared) -> Result<()> {
    let (_, job) = attempt::tables(claim.kind());
    let run = claim.run_id().as_str();
    let inventory = &prepared.inventory;
    for ((member, digest), layout) in prepared
        .members
        .iter()
        .zip(&inventory.digests)
        .zip(&inventory.layouts)
    {
        let header = (0i32, layout.header(&member.content), digest.as_str());
        for (index, body, pin) in std::iter::once(header).chain(layout.blocks(&member.content)) {
            tx.execute(
                sql::INSERT_MEMBER,
                &[
                    &job,
                    &run,
                    &member.key,
                    &member.descriptor,
                    &body,
                    &pin,
                    &index,
                    &layout.count(),
                ],
            )
            .await?;
        }
    }
    tx.execute(
        sql::INSERT_PUBLICATION,
        &[
            &job,
            &run,
            &claim.attempt_id().as_str(),
            &claim.worker(),
            &claim.number(),
            &claim.fence(),
            &claim.binding_fingerprint(),
            &inventory.fingerprint,
            &inventory.manifest,
        ],
    )
    .await?;
    let (attempt_finished, revision) = success::finish(tx, claim).await?;
    // Run 使用业务时钟，Attempt 使用锁后的数据库租约时钟。两者只按原身份关联。
    let finished = std::time::SystemTime::now();
    let (first, second) = match (claim.kind(), &prepared.references) {
        (RunCommandKind::Research, References::Research { scientific }) => {
            (scientific, &inventory.causal)
        }
        (
            RunCommandKind::Backtest,
            References::Backtest {
                evidence,
                determinism,
                ..
            },
        ) => (evidence, determinism),
        _ => return Err(Error::Mismatch),
    };
    let changed = tx
        .execute(
            &sql::finish_run(claim.kind()),
            &[
                &run,
                &revision,
                &finished,
                &inventory.fingerprint,
                first,
                second,
                &claim.attempt_id().as_str(),
                &attempt_finished,
            ],
        )
        .await?;
    if changed != 1 {
        return Err(Error::OwnershipLost);
    }
    Ok(())
}
