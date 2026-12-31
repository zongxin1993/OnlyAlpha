//! Rust application boundary for binding and observing original finite-job commands.

pub(crate) mod application;
mod blend;
pub(crate) use blend::validate as validate_blend_query;
mod catalog;
pub(crate) mod directory;
mod release;
mod report;
#[cfg(test)]
pub(crate) use report::check_strategy_comparison;
pub(crate) use report::{page_arguments as offset_page_arguments, validate_report_query};
mod research;
pub use operator::AdmissionOperator;
pub use operator::OperatorRequest;
pub(crate) use operator::{admission_error, cancellation_command};
pub(crate) use operator::{authoring, exact_fields};
#[cfg(test)]
pub(crate) use research::check_price_rows;
mod operator;

pub(crate) use research::{
    Execution, ResearchRequest, frozen_binding, novelty_subject_for_run_spec, semantic_root,
    study_for, verify_research_market,
};
mod backtest;
pub use backtest::BacktestPreparationObservation;
pub(crate) use backtest::check_selection as check_backtest_selection;
pub(crate) use backtest::validate_input as validate_backtest_input;
pub(crate) use backtest::{backtest_receipt, verify_backtest_candidate, verify_manual_decision};
pub(crate) use backtest::{execution_axis_rule, result_plan as backtest_result_plan};
mod strategy;
pub(crate) use strategy::{
    strategy_id, strategy_requirements, templates, validate_research_strategy,
    validate_strategy_plan,
};
mod strategy_view;
use onlyalpha_json::Value;
use std::{fmt, ops::AsyncFnOnce, sync::Arc};
pub(crate) use strategy::{
    MOVING_AVERAGE_ENTRY, SPOT_BLEND_ENTRY, SPOT_CONDITIONAL_ENTRY, SPOT_DUAL_ENTRY,
    SPOT_MINUTE_ENTRY, SPOT_THRESHOLD_ENTRY, USDM_BLEND_ENTRY, USDM_CONDITIONAL_ENTRY,
    USDM_DUAL_ENTRY, USDM_MEAN_ENTRY, USDM_MINUTE_ENTRY, USDM_THRESHOLD_ENTRY, blend_value,
    blend_weights, frozen_atr, is_average, is_conditional, is_dual, is_threshold, minute_callback,
    minute_factors, registry_for_executable,
};
pub(crate) use strategy_view::validate_strategy_query;

use crate::storage::{
    AuthoritySession, ControlWriter, PostgresSettings, PreflightError, StorageError,
    observe_original_command, uuid4,
};

// 研究与策略都从原声明绑定参数。只保留展开后的算式会丢失资产图身份。
fn frozen_asset(
    published: &crate::factor_confirmation::PublishedFactor,
    parameters: &Value,
) -> Value {
    onlyalpha_json::json!({"name":published.asset_name(),"source":published.source_text(),
        "parameters":parameters})
}

pub(crate) fn bind_frozen_asset(
    asset: &Value,
) -> Result<onlyalpha_calculation::factor_expr::BoundFactorAsset, AdmissionError> {
    exact_fields(asset, &["name", "source", "parameters"])?;
    let raw = asset["source"]
        .as_str()
        .filter(|raw| raw.len() <= crate::factor_build::SOURCE_LIMIT)
        .ok_or(AdmissionError::Invalid)?;
    let (declared, _) =
        crate::factor_build::DeclaredAsset::read(backtest::text(&asset["name"])?, raw)
            .map_err(|_| AdmissionError::Invalid)?;
    declared
        .bound(
            &crate::factor_confirmation::publication_fields(),
            &operator::parse_parameters(&asset["parameters"])?,
        )
        .map_err(|_| AdmissionError::Invalid)
}

/// 发布端和读取端均按冻结时的角色、轴、行数和数值约定核对描述符。
pub(crate) fn member_schema(role: &str) -> Result<String, AdmissionError> {
    let description = onlyalpha_json::json!({
        "contract":"FINITE_JOB_MEMBER","schema_version":1,"role":role,
        "sequence_fields":["axis","rows"],"root_fields":["body"],"numeric":"OWNING_TYPED_VALUES",
    });
    Ok(crate::storage::canonical(&description)?.1)
}

/// An identity provided by the authenticated host context.
///
/// The Rust host is responsible for authenticating the caller before creating
/// this value. Request bodies must not be used to construct it.
#[derive(Clone)]
pub struct AuthenticatedSubject(String, Option<Arc<std::collections::BTreeSet<String>>>);

impl AuthenticatedSubject {
    pub fn from_authenticated_identity(identity: &str) -> Result<Self, AdmissionError> {
        if identity.is_empty()
            || identity.len() > 512
            || identity.trim() != identity
            || identity.chars().any(char::is_control)
        {
            return Err(AdmissionError::Invalid);
        }
        Ok(Self(identity.to_owned(), None))
    }

    // 管道延用既有业务授权。HTTP 凭据另有限定的研究行情修订集合，空集拒绝全部。
    pub(crate) fn with_research_sources(
        mut self,
        pins: std::collections::BTreeSet<String>,
    ) -> Self {
        self.1 = Some(Arc::new(pins));
        self
    }

    pub(crate) fn allows_research(&self, revision: Option<&str>) -> bool {
        self.1
            .as_ref()
            .is_none_or(|set| revision.is_some_and(|pin| set.contains(pin)))
    }

    // 准备、受理、回执、结果及取消都按原清单逐段核对，不把组合摘要当成授权。
    pub(crate) fn allows_research_sources(&self, sources: &Value) -> bool {
        sources.as_array().is_some_and(|rows| {
            !rows.is_empty()
                && rows.iter().all(|row| {
                    row["source_revision_fingerprint"]
                        .as_str()
                        .is_some_and(|pin| {
                            onlyalpha_wasm_host::is_valid_sha256_hex(pin)
                                && self.allows_research(Some(pin))
                        })
                })
        })
    }

    pub(crate) fn allows_stored_research_sources(&self, raw: Option<&str>) -> bool {
        raw.and_then(|text| onlyalpha_json::parse_record(text.as_bytes(), 8 << 20).ok())
            .is_some_and(|sources| self.allows_research_sources(&sources))
    }

    pub(crate) fn requires_source_check(&self) -> bool {
        self.1.is_some()
    }

    pub(crate) fn research_sources(&self) -> Option<&std::collections::BTreeSet<String>> {
        self.1.as_deref()
    }

    pub(crate) fn id(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CommandId(String);

impl CommandId {
    pub fn parse(value: &str) -> Result<Self, AdmissionError> {
        if !uuid4(value) {
            return Err(AdmissionError::Invalid);
        }
        Ok(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RunCommandKind {
    Research,
    Backtest,
}

#[derive(Debug, Eq, PartialEq)]
pub enum AdmissionObservation {
    Accepted { receipt: Value },
    NotAccepted { observed_at_unix_ms: i64 },
    Unresolved,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AdmissionError {
    Invalid,
    Configuration(PreflightError),
    Denied,
    Conflict,
    MissingEvidence,
    InputBudgetExceeded,
    NoveltyExtensionMissing,
    Corrupt,
    Unavailable,
    OutcomeUnknown,
}

impl fmt::Display for AdmissionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid => f.write_str("命令身份或主体无效"),
            Self::Configuration(error) => error.fmt(f),
            Self::Denied => f.write_str("当前主体无权读取原命令"),
            Self::Conflict => f.write_str("命令身份或冻结输入与原记录冲突"),
            Self::MissingEvidence => f.write_str("缺少原命令的完整受理证据"),
            Self::InputBudgetExceeded => f.write_str("研究输入超出读取预算"),
            Self::NoveltyExtensionMissing => f.write_str("缺少当前 Qualification 来源扩展"),
            Self::Corrupt => f.write_str("原命令的持久事实不一致"),
            Self::Unavailable => f.write_str("暂时无法核验原命令"),
            Self::OutcomeUnknown => f.write_str("原命令提交结果未知"),
        }
    }
}

impl std::error::Error for AdmissionError {}

pub struct AdmissionService {
    pub(crate) settings: PostgresSettings,
    writer: Arc<ControlWriter>,
    preparations: backtest::Supervisors,
}

impl AdmissionService {
    pub fn from_env() -> Result<Self, AdmissionError> {
        Self::from_env_with_writer(Arc::default())
    }

    pub(crate) fn from_env_with_writer(writer: Arc<ControlWriter>) -> Result<Self, AdmissionError> {
        Ok(Self {
            settings: PostgresSettings::from_env().map_err(AdmissionError::Configuration)?,
            writer,
            preparations: Default::default(),
        })
    }

    /// Observe one exact original command on a fresh authority connection.
    ///
    /// Inspect the original preparation for this subject and command. A
    /// verified preparation without proof of the original Run is incomplete.
    pub async fn observe(
        &self,
        subject: &AuthenticatedSubject,
        command_id: CommandId,
        kind: RunCommandKind,
    ) -> Result<AdmissionObservation, AdmissionError> {
        observe_original_command(&self.settings, subject, command_id, kind).await
    }

    pub(crate) async fn with_writer<T>(
        &self,
        operation: impl AsyncFnOnce(&mut AuthoritySession) -> Result<T, AdmissionError>,
    ) -> Result<T, AdmissionError> {
        self.writer.run(&self.settings, operation).await
    }

    pub(crate) async fn close(&self) -> Result<(), AdmissionError> {
        let released = self.writer.close().await;
        self.preparations.drain().await?;
        released.map_err(Into::into)
    }
}

impl From<StorageError> for AdmissionError {
    fn from(error: StorageError) -> Self {
        match error {
            StorageError::OutcomeUnknown => Self::OutcomeUnknown,
            StorageError::CommitRejected => Self::Conflict,
            StorageError::Denied => Self::Denied,
            _ => Self::Unavailable,
        }
    }
}
