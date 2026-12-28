//! 常驻宿主的授权查询。任务状态不触碰报告，只有完整冷读才能交付指定原件。
use super::{BACKTEST, DESCRIPTOR_LIMIT, Error, RESEARCH, ROW_BYTES, Result, pin};
use crate::{
    admission::{AuthenticatedSubject, CommandId, RunCommandKind},
    memory::{MemoryCharge, MemoryManager, MemoryReservation},
    storage::{AuthoritySession, PostgresSettings, attempt::BINDING_LIMIT, publication as pg},
};
use onlyalpha_json::{Value, json};

// 规格和准入各 8 MiB，清单 1 MiB，另有冻结绑定和四份描述符。
const HEADER_BYTES: usize = (17 << 20) + BINDING_LIMIT + 4 * DESCRIPTOR_LIMIT;
const ENVELOPE: usize = 2 * DESCRIPTOR_LIMIT + (64 << 10);

pub(crate) fn report_frame() -> usize {
    crate::memory::logical_limit()
}

pub(crate) fn report_manager() -> MemoryManager {
    MemoryManager::new(report_frame()).expect("报告容量为正")
}

// 先保护有固定上限的头部。原件长度只取自同一已授权快照内的实际物理行。
pub(crate) fn reserve_report(manager: &MemoryManager) -> Result<MemoryReservation> {
    manager
        .try_reserve(MemoryCharge::workspace(2 * HEADER_BYTES))
        .map_err(|_| Error::BudgetExceeded)
}

pub(crate) fn charge_report(
    held: &mut MemoryReservation,
    bytes: usize,
    physical: usize,
    member: usize,
) -> Result<()> {
    if physical > ROW_BYTES || physical > member || member > bytes {
        return Err(Error::BudgetExceeded);
    }
    let workspace = bytes
        .checked_add(HEADER_BYTES)
        .and_then(|n| n.checked_mul(2))
        .ok_or(Error::BudgetExceeded)?;
    // 原文已经过规范 JSON 编码。再次作为字符串交付时至多翻倍，另计描述符和外层回执。
    let transfer = member
        .checked_mul(2)
        .and_then(|n| n.checked_add(ENVELOPE))
        .and_then(|n| n.checked_add(physical))
        .ok_or(Error::BudgetExceeded)?;
    held.resize(MemoryCharge {
        workspace,
        transfer,
        candidate: 0,
    })
    .map_err(|_| Error::BudgetExceeded)
}

pub(crate) async fn snapshot(
    subject: &AuthenticatedSubject,
    kind: RunCommandKind,
    run: &CommandId,
) -> Result<Value> {
    let settings = PostgresSettings::from_env().map_err(|_| Error::Unavailable)?;
    Ok(pg::snapshot(&settings, subject, kind, run).await?)
}

pub(crate) async fn read_member(
    subject: &AuthenticatedSubject,
    kind: RunCommandKind,
    run: &CommandId,
    fingerprint: &str,
    key: &str,
    manager: &MemoryManager,
) -> Result<(Value, MemoryReservation)> {
    let (published, index, reservation) =
        pinned(subject, kind, run, fingerprint, key, manager).await?;
    Ok((member_response(published, index), reservation))
}

pub(crate) async fn read_statistics(
    subject: &AuthenticatedSubject,
    run: &CommandId,
    fingerprint: &str,
    manager: &MemoryManager,
) -> Result<(Value, MemoryReservation)> {
    let (published, _, reservation) = pinned(
        subject,
        RunCommandKind::Backtest,
        run,
        fingerprint,
        "economic_result",
        manager,
    )
    .await?;
    let mut result = published.statistics.ok_or(Error::Integrity)?;
    result["run_id"] = run.as_str().into();
    result["attempt_id"] = published.attempt.as_str().into();
    result["publication_fingerprint"] = published.fingerprint.into();
    result["schema_version"] = 1.into();
    if result.get("market").is_none() {
        result["market"] = "BINANCE_SPOT".into();
        result["funding"] = "NOT_APPLICABLE".into();
        result["margin"] = "NOT_APPLICABLE".into();
    }
    Ok((result, reservation))
}

async fn pinned(
    subject: &AuthenticatedSubject,
    kind: RunCommandKind,
    run: &CommandId,
    fingerprint: &str,
    key: &str,
    manager: &MemoryManager,
) -> Result<(pg::Published, usize, MemoryReservation)> {
    let roles = match kind {
        RunCommandKind::Research => RESEARCH,
        RunCommandKind::Backtest => BACKTEST,
    };
    if !pin(fingerprint) || !roles.contains(&key) {
        return Err(Error::Mismatch);
    }
    let reservation = reserve_report(manager)?;
    let settings = PostgresSettings::from_env().map_err(|_| Error::Unavailable)?;
    pg::snapshot(&settings, subject, kind, run).await?;
    let reader = AuthoritySession::connect_reader(&settings).await?;
    let (published, reservation) =
        pg::read_retaining(reader, subject, kind, run, reservation).await?;
    if kind == RunCommandKind::Backtest {
        // 在耗时的独立复核后再次确认现货来源授权。
        pg::snapshot(&settings, subject, kind, run).await?;
    }
    let index = check_member(&published, kind, run, fingerprint, key)?;
    Ok((published, index, reservation))
}

fn check_member(
    published: &pg::Published,
    kind: RunCommandKind,
    run: &CommandId,
    fingerprint: &str,
    key: &str,
) -> Result<usize> {
    let job = match kind {
        RunCommandKind::Research => "RESEARCH",
        RunCommandKind::Backtest => "BACKTEST",
    };
    if published.binding["kind"] != job
        || published.binding["scope"]["run_id"] != run.as_str()
        || published.fingerprint != fingerprint
    {
        return Err(Error::Mismatch);
    }
    published
        .members
        .iter()
        .position(|m| m.key == key)
        .ok_or(Error::Mismatch)
}

fn member_response(mut published: pg::Published, index: usize) -> Value {
    let member = published.members.swap_remove(index);
    let mut response = json!({
        "run_id":published.binding["scope"]["run_id"], "kind":published.binding["kind"],
        "publication_fingerprint":published.fingerprint, "attempt_id":published.attempt.as_str(),
        "key":member.key,
    });
    // 原文可能是一整条经济轨迹，移动现有字节，避免构造第二棵 JSON 树或重算数值。
    response["descriptor"] = Value::String(member.descriptor);
    response["content"] = Value::String(member.content);
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::publication::research_candidate;

    const RUN: &str = "0458000f-9248-4bfd-8bfb-96e2c7e9dc36";
    const ATTEMPT: &str = "634293c9-1b31-4466-b567-319b4de067b4";

    #[tokio::test]
    async fn invalid_member_requests_fail_before_reserving_or_opening_a_session() {
        use RunCommandKind::{Backtest, Research};

        let manager = MemoryManager::new(2 * HEADER_BYTES).unwrap();
        let _held = reserve_report(&manager).unwrap();
        let subject = AuthenticatedSubject::from_authenticated_identity("owner").unwrap();
        let run = CommandId::parse(RUN).unwrap();
        let pin = "a".repeat(64);
        for (kind, key, fingerprint, expected) in [
            (Research, "close_curve", &pin, Error::Mismatch),
            (Backtest, "statistics", &pin, Error::Mismatch),
            (Research, "../statistics", &pin, Error::Mismatch),
            (
                Backtest,
                "causal_evidence",
                &"a".repeat(63),
                Error::Mismatch,
            ),
            (
                Research,
                "research_report",
                &"A".repeat(64),
                Error::Mismatch,
            ),
            (
                Backtest,
                "execution_facts",
                &"g".repeat(64),
                Error::Mismatch,
            ),
            (Research, "statistics", &pin, Error::BudgetExceeded),
            (Backtest, "close_curve", &pin, Error::BudgetExceeded),
        ] {
            let error = read_member(&subject, kind, &run, fingerprint, key, &manager)
                .await
                .err();
            assert_eq!(error, Some(expected), "{kind:?} {key} {fingerprint}");
        }
    }

    #[test]
    fn exact_member_returns_the_original_bytes_and_rejects_other_scopes() {
        let (binding, prepared) = research_candidate(&"a".repeat(64));
        let run = CommandId::parse(RUN).unwrap();
        let attempt = CommandId::parse(ATTEMPT).unwrap();
        let expected = prepared
            .members
            .iter()
            .find(|m| m.key == "statistics")
            .unwrap();
        let raw = expected.content.clone();
        let descriptor = expected.descriptor.clone();
        let published = pg::Published {
            statistics: None,
            binding,
            members: prepared.members,
            fingerprint: "b".repeat(64),
            attempt: attempt.clone(),
        };
        let pin = published.fingerprint.clone();
        let lookup =
            |kind, run, fingerprint, key| check_member(&published, kind, run, fingerprint, key);
        let kind = RunCommandKind::Research;
        for (kind, run, fingerprint, key) in [
            (kind, &run, "different", "statistics"),
            (kind, &run, &pin, "../statistics"),
            (kind, &run, &pin, "execution_facts"),
            (kind, &attempt, &pin, "statistics"),
            (RunCommandKind::Backtest, &run, &pin, "statistics"),
        ] {
            assert_eq!(lookup(kind, run, fingerprint, key), Err(Error::Mismatch));
        }
        let index = lookup(kind, &run, &pin, "statistics").unwrap();
        let response = member_response(published, index);
        assert_eq!(
            response,
            json!({
                "run_id":RUN, "kind":"RESEARCH", "publication_fingerprint":pin,
                "attempt_id":ATTEMPT, "key":"statistics", "content":raw, "descriptor":descriptor,
            })
        );
    }

    #[test]
    fn cold_read_accounts_for_physical_rows_replay_and_escaped_response() {
        let manager = MemoryManager::new(128 << 20).unwrap();
        let mut held = reserve_report(&manager).unwrap();
        assert_eq!(manager.usage().reserved.workspace, 2 * HEADER_BYTES);
        charge_report(&mut held, 8 << 20, 1 << 20, 3 << 20).unwrap();
        let previous = manager.usage();
        assert_eq!(previous.reserved.workspace, 2 * (HEADER_BYTES + (8 << 20)));
        assert_eq!(previous.reserved.transfer, (7 << 20) + ENVELOPE);
        for (size, physical, largest) in [
            (64 << 20, 4 << 20, 16 << 20),
            (usize::MAX, 1, 1),
            (10, 3, 2),
            (10, 1, 11),
        ] {
            assert!(matches!(
                charge_report(&mut held, size, physical, largest),
                Err(Error::BudgetExceeded)
            ));
            assert_eq!(manager.usage(), previous);
        }
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn multi_segment_result_fits_default_without_allocating_the_bodies() {
        let manager = MemoryManager::new(crate::memory::DEFAULT_BYTES).unwrap();
        let mut held = reserve_report(&manager).unwrap();
        let sizes = [264_821_455usize, 320_818_331, 333_171_279, 763_362_071];
        let total = sizes.iter().sum::<usize>();
        let largest = sizes[3];
        charge_report(&mut held, total, 4 << 20, largest).unwrap();
        assert_eq!(
            manager.usage().reserved.total().unwrap(),
            2 * (HEADER_BYTES + total + largest) + (4 << 20) + ENVELOPE
        );
        assert!(charge_report(&mut held, total, ROW_BYTES + 1, largest).is_err());
        drop(held);
        assert_eq!(manager.usage().reserved, MemoryCharge::default());
    }

    #[test]
    fn report_capacity_is_held_until_delivery_or_abandonment() {
        let manager = MemoryManager::new(2 * HEADER_BYTES).unwrap();
        let held = reserve_report(&manager).unwrap();
        assert!(matches!(
            reserve_report(&manager),
            Err(Error::BudgetExceeded)
        ));
        drop(held);
        let _next = reserve_report(&manager).unwrap();
    }
}
