//! Read-only attribution and position-cycle analysis over verified backtests.

mod assembly;
mod daily_comparison_window;
mod evidence;
mod factor_archive;
mod position_cycles;
mod published_index;
mod sources;

use onlyalpha_analytics::{
    AnalyticsError, AttributionCut, AttributionFactorDefinition, AttributionFactorExposure,
    AttributionFactorModel, AttributionFactorReturn, AttributionPeriod, FactorAttributionAmounts,
    HoldingsAttributionReport, IndustryGroup, StrategyAttributionReport,
};
use onlyalpha_domain::numeric::OnlyDecimal;
use std::{collections::BTreeMap, fmt};

pub use assembly::analyze_backtest_attribution;
pub use daily_comparison_window::VerifiedDailyComparisonWindow;
pub use factor_archive::*;
pub use position_cycles::*;
pub use published_index::*;
pub use sources::*;

/// Frozen selections supplied to the trusted readers. Missing selections leave
/// the corresponding metrics unavailable.
#[derive(Clone, Debug, Default)]
pub struct BacktestAttributionSources {
    pub asset_returns: Option<SourcePin>,
    pub cash_return: Option<SourcePin>,
    pub industry: Option<SourcePin>,
    pub benchmark: Option<SourcePin>,
    pub strategy: Option<SourcePin>,
    pub factor_model: Option<SourcePin>,
    pub factor_exposures: Option<SourcePin>,
    pub factor_returns: Option<SourcePin>,
}

#[derive(Clone, Debug)]
pub struct BacktestAttributionRequest {
    pub cutoff: SourceCutoff,
    pub sources: BacktestAttributionSources,
    pub strategy_requires_formal_reconciliation: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BacktestAttributionError {
    InvalidCutoff,
    CutoffIssue(SourceIssue),
    SourceContextMismatch(SourceKind),
    OwnerCalculation(AnalyticsError),
}

impl fmt::Display for BacktestAttributionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidCutoff => f.write_str("invalid or inconsistent attribution cutoff"),
            Self::CutoffIssue(reason) => {
                write!(f, "invalid attribution cutoff evidence: {reason:?}")
            }
            Self::SourceContextMismatch(kind) => {
                write!(f, "attribution source context mismatch: {kind:?}")
            }
            Self::OwnerCalculation(error) => {
                write!(f, "invalid verified backtest projection: {error}")
            }
        }
    }
}

impl std::error::Error for BacktestAttributionError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AttributionView<T> {
    Available(T),
    SourceIssue(SourceIssue),
    CalculationError(AnalyticsError),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AttributionSourceEvidence {
    Consumed(SourcePin),
    ConsumedWithOmissions {
        selection: SourcePin,
        rows: Vec<AttributionSourceRowOmission>,
    },
    Omitted {
        selection: SourcePin,
        rows: Vec<AttributionSourceRowOmission>,
    },
    Issue {
        selection: Option<SourcePin>,
        reason: SourceIssue,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttributionSourceRowOmission {
    pub source_ref: String,
    pub reason: SourceIssue,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BacktestCutEvidence {
    pub cut: AttributionCut,
    pub market_identity: String,
    pub bar_source: String,
    pub bar_source_sequence: u64,
    pub execution_prefix: u64,
    pub account_sequence: u64,
    pub account_checkpoint: String,
    pub position_sequence: u64,
    pub position_checkpoint: String,
    pub valuation_source_ref: Option<String>,
    pub ledger_sequence: u64,
    pub ledger_checkpoint: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BacktestHoldingsAttribution {
    pub report: HoldingsAttributionReport,
    /// An invalid classification or group reference can leave holdings and
    /// actual net return available while rejecting the industry calculation.
    pub industry_error: Option<AnalyticsError>,
    pub industry_reference_issues: BTreeMap<IndustryGroup, SourceIssue>,
    pub benchmark_cash_issue: Option<SourceIssue>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BacktestAttributionFee {
    pub source_ref: String,
    pub event: onlyalpha_analytics::CycleEventKey,
    pub execution_prefix: u64,
    pub transaction: String,
    pub trade: String,
    pub fee_instruction: String,
    pub charges: OnlyDecimal,
    pub rebates: OnlyDecimal,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BacktestFactorContribution {
    pub factor: AttributionFactorDefinition,
    pub exposure: FactorAttributionAmounts,
    pub contribution: FactorAttributionAmounts,
    pub factor_return: Option<AttributionFactorReturn>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BacktestFactorAttribution {
    pub calculation_version: &'static str,
    pub model: AttributionFactorModel,
    pub exposures: Vec<AttributionFactorExposure>,
    pub rows: Vec<BacktestFactorContribution>,
    pub static_return: FactorAttributionAmounts,
    pub model_residual: FactorAttributionAmounts,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BacktestAttributionReport {
    pub run_fingerprint: String,
    pub execution_fingerprint: String,
    pub input_pin: String,
    pub calendar_fingerprint: String,
    pub period: AttributionPeriod,
    pub start: BacktestCutEvidence,
    pub end: BacktestCutEvidence,
    pub fees: Vec<BacktestAttributionFee>,
    pub cutoff: SourceCutoff,
    pub sources: BTreeMap<SourceKind, AttributionSourceEvidence>,
    pub absolute_holdings: BacktestHoldingsAttribution,
    pub relative_holdings: AttributionView<BacktestHoldingsAttribution>,
    pub strategy: AttributionView<StrategyAttributionReport>,
    pub absolute_factor: AttributionView<BacktestFactorAttribution>,
    pub relative_factor: AttributionView<BacktestFactorAttribution>,
}

#[cfg(test)]
#[path = "tests/public_projection.rs"]
mod public_projection;
