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

/// 仅用于核对研究的原发布和生效参数，不携带研究正文或授予回测资格。
#[derive(Clone)]
pub(crate) struct ResearchComparison {
    pub(crate) factor: Value,
    pub(crate) graph: String,
    pub(crate) parameters: String,
}

pub(crate) async fn research_comparison(
    subject: &AuthenticatedSubject,
    run: &CommandId,
    fingerprint: &str,
    manager: &MemoryManager,
) -> Result<ResearchComparison> {
    let (published, _, _reservation) = pinned(
        subject,
        RunCommandKind::Research,
        run,
        fingerprint,
        "calculation_values",
        manager,
    )
    .await?;
    comparison_identity(&published.binding)
}

pub(crate) async fn read_signals(
    subject: &AuthenticatedSubject,
    run: &CommandId,
    fingerprint: &str,
    manager: &MemoryManager,
    compare_parameters: Option<&PostgresSettings>,
) -> Result<(super::Signals, CommandId, MemoryReservation)> {
    let (published, _, mut held) = pinned(
        subject,
        RunCommandKind::Research,
        run,
        fingerprint,
        "calculation_values",
        manager,
    )
    .await?;
    let mut signals = super::study::describe(
        &published.binding,
        &published.members,
        &published.fingerprint,
    )?;
    if let Some(settings) = compare_parameters {
        signals.effective_parameters =
            Some(crate::storage::research_parameters(settings, &published.binding).await?);
    }
    let attempt = published.attempt;
    drop((published.members, published.binding));
    // 释放原文及传输空间，保留一份头部预算覆盖定点观测和来源清单。
    held.resize(MemoryCharge::workspace(HEADER_BYTES))
        .map_err(|_| Error::BudgetExceeded)?;
    Ok((signals, attempt, held))
}

pub(crate) async fn read_study(
    subject: &AuthenticatedSubject,
    run: &CommandId,
    fingerprint: &str,
    manager: &MemoryManager,
    timestamps: &std::collections::BTreeSet<i64>,
) -> Result<(super::Study, CommandId)> {
    let (published, _, _reservation) = pinned(
        subject,
        RunCommandKind::Research,
        run,
        fingerprint,
        "calculation_values",
        manager,
    )
    .await?;
    Ok((
        super::study::project(&published.binding, &published.members, timestamps)?,
        published.attempt,
    ))
}

pub(crate) fn comparison_identity(binding: &Value) -> Result<ResearchComparison> {
    let [candidate] = super::array(&binding["factor_bindings"])? else {
        return Err(Error::Integrity);
    };
    let authoring = &binding["authoring_generation"];
    let factor = &authoring["factor"];
    // 只保留 research_factor_record 的六项身份，拒绝缺项及夹带正文的记录。
    if binding["kind"] != "RESEARCH"
        || !factor.as_object().is_some_and(|fields| fields.len() == 6)
        || !crate::factor_confirmation::valid_factor_id(super::text(&factor["factor_id"])?)
        || ![
            "proposal_fingerprint",
            "revision_fingerprint",
            "source_sha256",
        ]
        .iter()
        .all(|&key| factor[key].as_str().is_some_and(pin))
        || !["confirmation_command_id", "publication_command_id"]
            .iter()
            .all(|&key| {
                factor[key]
                    .as_str()
                    .is_some_and(|id| CommandId::parse(id).is_ok())
            })
        || factor["confirmation_command_id"] == factor["publication_command_id"]
        || factor["revision_fingerprint"] != candidate["revision"]
        || authoring["ready"]["parameters_fingerprint"] != candidate["parameters"]
    {
        return Err(Error::Integrity);
    }
    let digest = |key: &str| {
        candidate[key]
            .as_str()
            .filter(|s| pin(s))
            .map(str::to_owned)
            .ok_or(Error::Integrity)
    };
    Ok(ResearchComparison {
        factor: factor.clone(),
        graph: digest("expression_fingerprint")?,
        parameters: digest("parameters")?,
    })
}

pub(crate) async fn read_statistics(
    subject: &AuthenticatedSubject,
    run: &CommandId,
    fingerprint: &str,
    manager: &MemoryManager,
) -> Result<(Value, MemoryReservation)> {
    let report = read_backtest(subject, run, fingerprint, manager).await?;
    Ok((report.statistics, report.reservation))
}

// 只能由固定发布的完整冷读构造。持有预留直到所需的业务字段已从原件提取完毕。
pub(crate) struct BacktestRead {
    pub(crate) statistics: Value,
    pub(crate) binding: Value,
    members: Vec<super::Member>,
    reservation: MemoryReservation,
}

impl BacktestRead {
    fn projection(&self) -> Result<MemoryReservation> {
        self.reservation
            .reserve_workspace(0)
            .map_err(|_| Error::BudgetExceeded)
    }
    pub(crate) fn trace(&self, manager: &MemoryManager) -> Result<super::Trace> {
        super::Trace::read(&self.members, &self.statistics, manager)
    }
    pub(crate) fn into_headers(self) -> (Value, Value) {
        (self.binding, self.statistics)
    }
    pub(crate) fn positions(&self, offset: usize, limit: usize) -> Result<Value> {
        super::analysis::position_report(
            self.projection()?,
            &self.members,
            &self.statistics,
            offset,
            limit,
        )
    }

    pub(crate) fn daily(&self, offset: usize, limit: usize) -> Result<Value> {
        super::daily::report(&self.members, &self.statistics, offset, limit)
    }

    pub(crate) fn signal_report(&self, filter: &str, offset: usize, limit: usize) -> Result<Value> {
        super::signals::report(
            self.projection()?,
            &self.members,
            &self.statistics,
            filter,
            offset,
            limit,
        )
    }

    pub(crate) fn signals(&self, range: std::ops::Range<usize>) -> Result<Vec<Value>> {
        super::signals::rows(
            &self.members,
            &self.statistics,
            range,
            super::signals::Projection::Joint,
        )
    }

    pub(crate) fn analysis(&self, offset: usize, limit: usize) -> Result<Value> {
        super::analysis::analyze(
            self.projection()?,
            &self.members,
            &self.statistics,
            offset,
            limit,
        )
    }

    pub(crate) fn curve_risk(&self, after: usize, limit: usize) -> Result<super::CurveRisk> {
        super::curve::scan(&self.members, &self.statistics, after, limit)
    }

    pub(crate) fn rows(&self, trades: bool, range: std::ops::Range<usize>) -> Result<Vec<Value>> {
        super::pages::rows(&self.members, &self.statistics, trades, range)
    }

    pub(crate) fn dataset(&self) -> Result<String> {
        dataset_pin(&self.members, &self.statistics)
    }
}

// 只从已完整复核的成员借用片段。分钟 dataset 还绑定市场规则和永续参考行情的全部封印。
// 整份 input_fingerprint 含 Run 和策略身份，不能作为跨 Run 的行情比较键。
pub(super) fn dataset_pin(members: &[super::Member], statistics: &Value) -> Result<String> {
    let evidence = super::fields(super::content(members, "causal_evidence")?, 5)?;
    let body = super::required(&evidence, "body")?;
    let digest = if statistics.get("profile").is_some() {
        let cause = super::fields(body, 3)?;
        let input = onlyalpha_json::record_fields(super::required(&cause, "input")?, 32)
            .map_err(|_| Error::Integrity)?;
        let binding = super::parse(super::required(&input, "binding")?)?;
        if binding["strategy_revision"] != statistics["strategy_revision_fingerprint"]
            || binding["release"] != statistics["release_manifest_fingerprint"]
        {
            return Err(Error::Integrity);
        }
        binding["dataset"].clone()
    } else {
        let proof = super::fields(body, 8)?;
        super::parse(super::required(&proof, "run")?)?["input_pin"].clone()
    };
    digest
        .as_str()
        .filter(|v| pin(v))
        .map(str::to_owned)
        .ok_or(Error::Integrity)
}

pub(crate) async fn read_backtest(
    subject: &AuthenticatedSubject,
    run: &CommandId,
    fingerprint: &str,
    manager: &MemoryManager,
) -> Result<BacktestRead> {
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
    Ok(BacktestRead {
        statistics: result,
        binding: published.binding,
        members: published.members,
        reservation,
    })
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

    #[test]
    fn comparison_uses_the_replayed_dataset_not_the_run_or_definition() {
        let dataset = "b".repeat(64);
        let revision = "a".repeat(64);
        let release = "c".repeat(64);
        let member = |body: &Value| super::super::Member {
            key: "causal_evidence".into(),
            descriptor: String::new(),
            content: json!({"body":body,"join":{},"binding":{},"members":[],"axis":{}}).to_string(),
        };
        let mut stats = json!({"profile":crate::runtime_generation::MINUTE_USDM_PROFILE,
            "strategy_revision_fingerprint":revision,"release_manifest_fingerprint":release});
        let original = member(
            &json!({"contract":"ONLYALPHA_MINUTE_CAUSAL_V2","evidence":{},
            "input":{"binding":{"release":release,"strategy_revision":revision,"dataset":dataset}}}),
        );
        let members = [original];
        assert_eq!(dataset_pin(&members, &stats).unwrap(), dataset);
        stats["strategy_revision_fingerprint"] = json!("d".repeat(64));
        assert_eq!(dataset_pin(&members, &stats), Err(Error::Integrity));
        let next = member(
            &json!({"run":{"input_pin":dataset},"execution_binding":{},"account_checkpoint":{},
            "protocol":{},"source":{},"baseline":{},"protocol_records":[],"equity_points":[]}),
        );
        assert_eq!(dataset_pin(&[next], &json!({})).unwrap(), dataset);
        assert_eq!(dataset_pin(&[], &stats), Err(Error::MissingEvidence));
    }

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
        for (fingerprint, expected) in [
            ("invalid", Error::Mismatch),
            (pin.as_str(), Error::BudgetExceeded),
        ] {
            let error = research_comparison(&subject, &run, fingerprint, &manager)
                .await
                .err();
            assert_eq!(error, Some(expected));
        }
    }

    #[test]
    fn research_comparison_keeps_the_original_publication_graph_and_effective_parameters() {
        let published =
            crate::factor_confirmation::PublishedFactor::test_publication("mean", "private source");
        let factor = crate::runtime_generation::research_factor_record(&published);
        let graph = "b".repeat(64);
        let parameters = "c".repeat(64);
        let binding = json!({
            "kind":"RESEARCH",
            "authoring_generation":{"factor":factor,"ready":{"parameters_fingerprint":parameters}},
            "factor_bindings":[{"revision":factor["revision_fingerprint"],
                "expression_fingerprint":graph,"parameters":parameters,"expression":"private expression"}],
            "market":{"manifest":"private market"}
        });
        let actual = comparison_identity(&binding).unwrap();
        assert_eq!(actual.factor, factor);
        assert_eq!(actual.graph, graph);
        assert_eq!(actual.parameters, parameters);

        let rejected = |changed: Value| {
            assert!(matches!(
                comparison_identity(&changed),
                Err(Error::Integrity)
            ));
        };
        for (key, value) in [
            ("kind", json!("BACKTEST")),
            ("factor_bindings", json!([])),
            (
                "factor_bindings",
                json!([binding["factor_bindings"][0], binding["factor_bindings"][0]]),
            ),
        ] {
            let mut changed = binding.clone();
            changed[key] = value;
            rejected(changed);
        }
        for (key, value) in [
            ("factor_id", Value::Null),
            ("factor_id", json!("private.factor.!!")),
            ("factor_id", json!("private.factor.Bad")),
            ("source_sha256", json!("invalid")),
            (
                "publication_command_id",
                factor["confirmation_command_id"].clone(),
            ),
            ("confirmation_command_id", json!("invalid")),
            ("source_text", json!("private source")),
        ] {
            let mut changed = binding.clone();
            changed["authoring_generation"]["factor"][key] = value;
            rejected(changed);
        }
        for (key, value) in [
            ("revision", json!("f".repeat(64))),
            ("parameters", json!("e".repeat(64))),
            ("expression_fingerprint", json!("invalid")),
        ] {
            let mut changed = binding.clone();
            changed["factor_bindings"][0][key] = value;
            rejected(changed);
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
