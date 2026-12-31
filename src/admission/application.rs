//! 有限作业的应用操作。身份和授权来自受信调用上下文，传输层只处理帧与交付。
use super::{
    AdmissionError, AdmissionOperator, AuthenticatedSubject, CommandId, RunCommandKind,
    admission_error, exact_fields,
};
use crate::{
    memory::{MemoryCharge, MemoryManager, MemoryReservation},
    publication,
    storage::ControlWriter,
};
use onlyalpha_json::{Value, json};
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Operation {
    Observe,
    Update,
    CancelPreparation,
    Cancel,
    Snapshot,
    Statistics,
    CompareResearch,
    PublishedReport,
    Member,
}
impl Operation {
    pub(crate) fn parse(op: &str, writable: bool) -> Result<Self, AdmissionError> {
        match op {
            "discover_runtime"
            | "read_market_bars"
            | "list_market_data"
            | "inspect_factor"
            | "inspect_strategy"
            | "list_factors"
            | "list_strategies"
            | "observe_run"
            | "preflight_research"
            | "preflight_backtest"
            | "observe_factor_ready"
            | "observe_research_preparation"
            | "observe_backtest_preparation"
            | "read_backtest_preparation"
            | "observe_research_novelty" => Ok(Self::Observe),
            "read_run" => Ok(Self::Snapshot),
            "read_statistics" => Ok(Self::Statistics),
            "compare_strategy_research" => Ok(Self::CompareResearch),
            "research_analysis"
            | "research_correlations"
            | "research_decay"
            | "research_blend"
            | "observe_research_blend"
            | "inspect_research_blend"
            | "research_blend_history"
            | "list_research_blends"
            | "compare_strategy_blend"
            | "compare_research"
            | "research_history"
            | "backtest_details"
            | "backtest_trades"
            | "backtest_signals"
            | "backtest_curve"
            | "compare_backtests"
            | "backtest_history"
            | "backtest_analysis"
            | "backtest_positions"
            | "backtest_daily"
            | "backtest_research"
            | "backtest_comparison" => Ok(Self::PublishedReport),
            "read_member" => Ok(Self::Member),
            "cancel_research" | "cancel_backtest" if writable => Ok(Self::Cancel),
            "cancel_backtest_preparation" if writable => Ok(Self::CancelPreparation),
            "prepare_research"
            | "issue_research_novelty"
            | "save_research_blend"
            | "admit_research"
            | "prepare_backtest"
            | "advance_backtest_preparation"
            | "admit_backtest"
                if writable =>
            {
                Ok(Self::Update)
            }
            _ => Err(AdmissionError::Denied),
        }
    }
}

pub(crate) struct Application {
    operator: AdmissionOperator,
    subject: AuthenticatedSubject,
    reports: MemoryManager,
}

type ResultBody = Result<(Value, Option<MemoryReservation>), Value>;

// 版本差异和带逐条条件的分页响应可能大于输入帧。预留原值及编码、传输副本直至交付。
pub(crate) fn report_response(manager: &MemoryManager, op: &str, value: Value) -> ResultBody {
    if !matches!(
        op,
        "compare_strategy_revisions"
            | "list_strategy_drafts"
            | "backtest_comparison"
            | "compare_backtests"
            | "backtest_signals"
            | "backtest_positions"
            | "backtest_analysis"
    ) {
        return Ok((value, None));
    }
    let bytes = onlyalpha_json::compact_len(&value);
    let budget = || read_error(publication::Error::BudgetExceeded);
    let transfer = bytes.checked_mul(2).ok_or_else(budget)?;
    let hold = manager
        .try_reserve(MemoryCharge {
            workspace: bytes,
            transfer,
            candidate: 0,
        })
        .map_err(|_| budget())?;
    Ok((value, Some(hold)))
}

impl Application {
    async fn query(&self, body: &Value, operation: Operation) -> ResultBody {
        let (kind, run) = query_identity(body, operation).map_err(admission_error)?;
        if operation == Operation::Snapshot {
            publication::snapshot(&self.subject, kind, &run)
                .await
                .map(|result| (result, None))
                .map_err(read_error)
        } else if operation == Operation::Statistics {
            if kind != RunCommandKind::Backtest {
                return Err(admission_error(AdmissionError::Invalid));
            }
            let fingerprint = body["publication_fingerprint"]
                .as_str()
                .ok_or_else(|| admission_error(AdmissionError::Invalid))?;
            publication::read_statistics(&self.subject, &run, fingerprint, &self.reports)
                .await
                .map(|(value, hold)| (value, Some(hold)))
                .map_err(read_error)
        } else {
            let field = |name: &str| {
                body[name]
                    .as_str()
                    .ok_or_else(|| admission_error(AdmissionError::Invalid))
            };
            publication::read_member(
                &self.subject,
                kind,
                &run,
                field("publication_fingerprint")?,
                field("key")?,
                &self.reports,
            )
            .await
            .map(|(result, hold)| (result, Some(hold)))
            .map_err(read_error)
        }
    }

    pub(crate) fn open(
        subject: &AuthenticatedSubject,
        writer: ControlWriter,
    ) -> Result<Self, AdmissionError> {
        let service = super::AdmissionService::from_env_with_writer(Arc::new(writer))?;
        Self::shared(subject, Arc::new(service), publication::report_manager())
    }

    pub(crate) fn shared(
        subject: &AuthenticatedSubject,
        service: Arc<super::AdmissionService>,
        reports: MemoryManager,
    ) -> Result<Self, AdmissionError> {
        Ok(Self {
            operator: AdmissionOperator::with_service(subject.clone(), service)?,
            subject: subject.clone(),
            reports,
        })
    }

    pub(crate) async fn close(&self) -> Result<(), AdmissionError> {
        self.operator.close().await
    }

    pub(crate) async fn author(
        &self,
        actor: super::authoring::Actor<'_>,
        op: &str,
        body: &Value,
    ) -> ResultBody {
        if let super::authoring::Actor::StrategyAuthor = actor {
            let action = actor.check(op).map_err(admission_error)?;
            return self
                .operator
                .product_strategy(op, body, action == Operation::Update, &self.reports)
                .await
                .and_then(|v| report_response(&self.reports, op, v));
        }
        if let super::authoring::Actor::BuildRequester = actor {
            let action = actor.check(op).map_err(admission_error)?;
            return self
                .operator
                .product_build(body, action == Operation::Update)
                .await
                .map(|value| (value, None));
        }
        self.operator
            .author(actor, op, body)
            .await
            .map(|value| (value, None))
            .map_err(admission_error)
    }

    pub(crate) async fn execute(&self, op: &str, body: &Value, writable: bool) -> ResultBody {
        let operation = Operation::parse(op, writable).map_err(admission_error)?;
        if matches!(
            op,
            "prepare_research"
                | "preflight_research"
                | "admit_research"
                | "issue_research_novelty"
                | "observe_research_novelty"
        ) && !self.subject.allows_research_sources(&body["sources"])
        {
            return Err(admission_error(AdmissionError::Denied));
        }
        match operation {
            Operation::Update | Operation::PublishedReport
                if matches!(
                    op,
                    "save_research_blend"
                        | "observe_research_blend"
                        | "inspect_research_blend"
                        | "research_blend_history"
                        | "list_research_blends"
                ) =>
            {
                self.operator
                    .blend_revision(op, body, &self.reports)
                    .await
                    .map(|value| (value, None))
            }
            Operation::PublishedReport => self
                .operator
                .published_report(op, body, &self.reports)
                .await
                .and_then(|v| report_response(&self.reports, op, v)),
            Operation::CompareResearch => self
                .operator
                .compare_strategy_research(body, &self.reports)
                .await
                .map(|value| (value, None)),
            Operation::Snapshot | Operation::Member | Operation::Statistics => {
                self.query(body, operation).await
            }
            Operation::Observe | Operation::Update | Operation::CancelPreparation => self
                .operator
                .dispatch(op, body)
                .await
                .map(|value| (value, None)),
            // 取消已受理作业要交给监督循环，与正在运行的尝试同步。
            Operation::Cancel => Err(admission_error(AdmissionError::Denied)),
        }
    }
}

fn query_identity(
    body: &Value,
    operation: Operation,
) -> Result<(RunCommandKind, CommandId), AdmissionError> {
    let fields: &[&str] = if operation == Operation::Snapshot {
        &["kind", "run_id"]
    } else if operation == Operation::Statistics {
        &["kind", "run_id", "publication_fingerprint"]
    } else {
        &["kind", "run_id", "publication_fingerprint", "key"]
    };
    exact_fields(body, fields)?;
    let kind = match body["kind"].as_str() {
        Some("RESEARCH") => RunCommandKind::Research,
        Some("BACKTEST") => RunCommandKind::Backtest,
        _ => return Err(AdmissionError::Invalid),
    };
    let run = CommandId::parse(body["run_id"].as_str().ok_or(AdmissionError::Invalid)?)?;
    Ok((kind, run))
}

pub(super) fn read_error(error: publication::Error) -> Value {
    use publication::Error::*;
    let code = match error {
        Denied => "DENIED",
        MissingEvidence => "MISSING_EVIDENCE",
        Integrity => "INTEGRITY",
        Mismatch => "MISMATCH",
        BudgetExceeded => "BUDGET_EXCEEDED",
        Unavailable | OwnershipLost => "UNAVAILABLE",
        OutcomeUnknown => "OUTCOME_UNKNOWN",
        Conflict => "CONFLICT",
    };
    json!({"code":code})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trusted_pipe_excludes_deployment_and_preserves_observation_scope() {
        for op in [
            "list_market_data",
            "read_market_bars",
            "list_factors",
            "list_strategies",
            "inspect_factor",
            "inspect_strategy",
            "preflight_research",
            "preflight_backtest",
        ] {
            assert_eq!(Operation::parse(op, false), Ok(Operation::Observe));
            assert_eq!(Operation::parse(op, true), Ok(Operation::Observe));
        }
        for op in [
            "register_data_source",
            "build_factor",
            "issue_backtest_release",
            "dispatch",
        ] {
            assert_eq!(Operation::parse(op, true), Err(AdmissionError::Denied));
        }
        for op in [
            "admit_backtest",
            "cancel_research",
            "cancel_backtest_preparation",
            "advance_backtest_preparation",
            "issue_research_novelty",
            "save_research_blend",
        ] {
            assert_eq!(Operation::parse(op, false), Err(AdmissionError::Denied));
            assert!(Operation::parse(op, true).is_ok());
        }
        assert_eq!(Operation::parse("read_run", false), Ok(Operation::Snapshot));
        for op in [
            "research_analysis",
            "research_correlations",
            "research_decay",
            "research_blend",
            "inspect_research_blend",
            "observe_research_blend",
            "research_blend_history",
            "compare_strategy_blend",
            "compare_research",
            "research_history",
            "backtest_details",
            "backtest_trades",
            "backtest_signals",
            "backtest_curve",
            "compare_backtests",
            "backtest_history",
            "backtest_analysis",
            "backtest_positions",
            "backtest_daily",
            "backtest_research",
            "backtest_comparison",
        ] {
            for writable in [false, true] {
                assert_eq!(
                    Operation::parse(op, writable),
                    Ok(Operation::PublishedReport)
                );
            }
        }
        assert_eq!(
            Operation::parse("compare_strategy_research", false),
            Ok(Operation::CompareResearch)
        );
        for writable in [false, true] {
            for operation in [
                "observe_private_strategy_draft",
                "save_private_strategy_draft",
                "publish_private_strategy_revision",
            ] {
                assert_eq!(
                    Operation::parse(operation, writable),
                    Err(AdmissionError::Denied)
                );
            }
        }
        assert_eq!(
            Operation::parse("read_member", false),
            Ok(Operation::Member)
        );
    }

    #[test]
    fn exact_run_queries_reject_an_owner_override_and_unpinned_reports() {
        let mut body = json!({"kind":"RESEARCH","run_id":"e89cb1c8-a82a-49a8-9489-123252d14726"});
        assert!(query_identity(&body, Operation::Snapshot).is_ok());
        assert!(query_identity(&body, Operation::Member).is_err());
        body["publication_fingerprint"] = json!("0".repeat(64));
        body["key"] = json!("statistics");
        assert!(query_identity(&body, Operation::Member).is_ok());
        body["owner"] = json!("another");
        assert!(query_identity(&body, Operation::Member).is_err());
        assert!(query_identity(&body, Operation::Snapshot).is_err());
    }
}
