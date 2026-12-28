//! 对已求值的因子和研究标签作截面统计及单标的时序关联分析（ADR 0082、0119、0147）。
mod decay;
mod diagnostics;
mod family;
mod folds;
mod forward_return;
mod grid;
mod inference;
mod input;
mod math;
mod panel_binding;
mod plan;
mod redundancy;
mod report_inference;
mod research;
mod research_view;
mod summary;
pub mod time_series;
mod view;

pub use decay::{DecayPoint, DecayStatistics, IcDecayReport};
pub use diagnostics::{
    DiagnosticStatus, DiagnosticValue, FactorDiagnostics, FactorDiagnosticsRow, FactorWeightPolicy,
    MembershipTurnover, QuantileMonotonicity, QuantileReturn, ReturnDiagnostics,
    ReturnDiagnosticsRow, TopKTurnover, WeightedReturn,
};
pub use family::{
    FamilyDependence, HypothesisInputs, HypothesisOverlapSource, InferenceEvidence,
    MultipleTestingMethod, ResearchHypothesis, ResearchMeasure, SearchCoverage, TestFamilyMember,
    TestFamilyPlan, TestFamilyReport, TestWindow,
};
pub use folds::{
    FoldAccessTrace, FoldComparison, FoldConfirmation, FoldEvaluationAccess, FoldEvidence,
    FoldEvidenceSubject, FoldReport, FoldSampleCounts, FoldSampleStatus, FoldStatisticRow,
    FoldWindowReport, IncrementalContribution, IncrementalReport, IncrementalRow, WalkForwardFold,
    WalkForwardPlan, WalkForwardReport,
};
pub use forward_return::{ForwardReturnDefinition, ForwardReturnEvidence, ForwardReturnPanel};
pub use grid::ExpectedGrid;
pub use inference::{
    BootstrapDiagnostics, DsrEffectiveTrials, DsrInput, DsrResult, DsrReturnObservation,
    DsrReturnSeries, DsrSampling, DsrSharpeTrial, DsrStatus, DsrTrialCoverage, DsrTrialHistory,
    InferenceAlternative, InferenceInterval, InferenceIntervalStatus, InferenceMethod,
    InferencePlan, InferenceResult, InferenceStatus, deflated_sharpe_ratio,
};
pub use input::{
    EvaluationAxis, EvaluationInput, FactorSeriesRef, SeriesRef, TargetSeriesRef, column_digest,
};
pub use math::{MissingCounts, SeriesStatistics, SignStatistics, StatisticRow, StatisticStatus};
use onlyalpha_domain::{identifiers::OnlyInstrumentId, time::OnlyTimestamp};
use onlyalpha_execution::Error;
use onlyalpha_operators::algebra::Decimal;
pub use panel_binding::{panel_content_digest, panel_with_membership_digest};
pub use plan::StatisticsPlan;
pub use redundancy::{InsufficientFactorPair, RedundancyPlan, RedundancyReport};
pub use research::{
    DiagnosticsPlan, ForwardReturnBasis, ResearchDiagnostics, ResearchEvaluationEvidence,
    ResearchOptions, ReturnComparison, TargetDependencyEvidence,
};
pub use research_view::FoldViewWindow;
use sha2::{Digest, Sha256};
pub use summary::{
    CoverageSummary, SliceMeanStatistics, SliceStatistics, StabilitySummary, TimeSlice,
};
pub use view::ComparisonRef;

pub type Cell = Option<Decimal>;
fn error(code: &str) -> Error {
    Error(code.to_owned())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SeriesBinding {
    pub name: String,
    pub fingerprint: String,
    pub values_digest: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResearchComparison {
    pub factor_index: usize,
    pub target_index: usize,
    pub rows: Vec<StatisticRow>,
    pub ic_statistics: SeriesStatistics,
    pub rank_ic_statistics: SeriesStatistics,
    pub coverage: CoverageSummary,
    pub stability: Option<StabilitySummary>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PairStatus {
    Valid,
    InsufficientObservations,
    ZeroVarianceFirstFactor,
    ZeroVarianceSecondFactor,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FactorPairRow {
    pub sample_count: usize,
    pub status: PairStatus,
    pub correlation: Cell,
    pub rank_correlation: Cell,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FactorPairComparison {
    pub first_index: usize,
    pub second_index: usize,
    pub rows: Vec<FactorPairRow>,
    pub correlation: SeriesStatistics,
    pub rank_correlation: SeriesStatistics,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FactorReport {
    snapshot: String,
    content_digest: String,
    observation_selection_digest: Option<String>,
    instruments: Vec<OnlyInstrumentId>,
    timestamps: Vec<OnlyTimestamp>,
    warmup: usize,
    minimum_observations: usize,
    factors: Vec<SeriesBinding>,
    targets: Vec<SeriesBinding>,
    comparisons: Vec<ResearchComparison>,
    pairs: Vec<FactorPairComparison>,
    slices: Vec<TimeSlice>,
    slice_plan_digest: String,
    research: ResearchDiagnostics,
}

impl FactorReport {
    pub fn snapshot(&self) -> &str {
        &self.snapshot
    }
    pub fn content_digest(&self) -> &str {
        &self.content_digest
    }
    /// 摘要绑定同一面板上的逐时点统计样本选择。
    pub fn observation_selection_digest(&self) -> Option<&str> {
        self.observation_selection_digest.as_deref()
    }
    pub fn instruments(&self) -> &[OnlyInstrumentId] {
        &self.instruments
    }
    pub fn timestamps(&self) -> &[OnlyTimestamp] {
        &self.timestamps
    }
    pub fn warmup(&self) -> usize {
        self.warmup
    }
    pub fn minimum_observations(&self) -> usize {
        self.minimum_observations
    }
    pub fn factors(&self) -> &[SeriesBinding] {
        &self.factors
    }
    pub fn targets(&self) -> &[SeriesBinding] {
        &self.targets
    }
    pub fn comparisons(&self) -> &[ResearchComparison] {
        &self.comparisons
    }
    pub fn pairs(&self) -> &[FactorPairComparison] {
        &self.pairs
    }
    pub fn slices(&self) -> &[TimeSlice] {
        &self.slices
    }
    pub fn research(&self) -> &ResearchDiagnostics {
        &self.research
    }
}

fn compare<'a>(
    a: SeriesRef<'a>,
    b: SeriesRef<'a>,
    minimum: usize,
    selection: Option<&'a [Vec<bool>]>,
) -> impl Iterator<Item = Result<StatisticRow, Error>> + 'a {
    (a.axis.warmup..a.axis.timestamps.len()).map(move |t| {
        let mut pairs = Vec::new();
        let mut missing = MissingCounts::default();
        for (instrument, (first, second)) in a.values.iter().zip(b.values).enumerate() {
            if selection.is_some_and(|selection| !selection[t][instrument]) {
                continue;
            }
            match (&first[t], &second[t]) {
                (Some(x), Some(y)) => pairs.push((x, y)),
                (None, Some(_)) => missing.missing_factor_only += 1,
                (Some(_), None) => missing.missing_target_only += 1,
                (None, None) => missing.missing_both += 1,
            }
        }
        math::row(pairs, missing, minimum)
    })
}

fn effects(rows: &[StatisticRow]) -> Result<(SeriesStatistics, SeriesStatistics), Error> {
    Ok((
        math::summarize(rows.iter().map(|r| r.ic.clone()))?,
        math::summarize(rows.iter().map(|r| r.rank_ic.clone()))?,
    ))
}

impl TryFrom<StatisticRow> for FactorPairRow {
    type Error = Error;
    fn try_from(row: StatisticRow) -> Result<Self, Error> {
        let status = match row.status {
            StatisticStatus::Valid => PairStatus::Valid,
            StatisticStatus::InsufficientObservations => PairStatus::InsufficientObservations,
            StatisticStatus::ZeroVarianceFeature => PairStatus::ZeroVarianceFirstFactor,
            StatisticStatus::ZeroVarianceTarget => PairStatus::ZeroVarianceSecondFactor,
            _ => return Err(error("RESEARCH_STATISTIC_ROW_STATUS")),
        };
        Ok(Self {
            sample_count: row.sample_count,
            status,
            correlation: row.ic,
            rank_correlation: row.rank_ic,
        })
    }
}

pub fn evaluate(input: EvaluationInput<'_>, plan: &StatisticsPlan) -> Result<FactorReport, Error> {
    evaluate_with_evidence(input, plan, None, ResearchEvaluationEvidence::default())
}

/// 逐时点选择进入统计的标的。每行按输入轴排列，未选标的不计入缺测。
pub fn evaluate_selected<'a>(
    input: EvaluationInput<'a>,
    plan: &StatisticsPlan,
    selection: &'a [Vec<bool>],
) -> Result<FactorReport, Error> {
    evaluate_with_evidence(
        input,
        plan,
        Some(selection),
        ResearchEvaluationEvidence::default(),
    )
}

/// 对冻结面板求值，并校验扩展研究统计引用的收益、标签依赖和样本外证据。
pub fn evaluate_with_evidence<'a>(
    input: EvaluationInput<'a>,
    plan: &StatisticsPlan,
    selection: Option<&'a [Vec<bool>]>,
    evidence: ResearchEvaluationEvidence<'_>,
) -> Result<FactorReport, Error> {
    let axis = input.axis;
    let minimum = input.minimum_observations;
    if minimum < 2 {
        return Err(error("RESEARCH_PLAN_INVALID"));
    }
    plan.check_budget(
        axis.instruments.len(),
        axis.timestamps.len(),
        axis.warmup,
        input.factors.len(),
        input.targets.len(),
    )?;
    axis.validate()?;
    let observation_selection_digest = if let Some(selection) = selection {
        if selection.len() != axis.timestamps.len()
            || selection
                .iter()
                .any(|row| row.len() != axis.instruments.len())
        {
            return Err(error("RESEARCH_STATISTICS_SELECTION_AXIS"));
        }
        let mut hash = Sha256::new();
        hash.update(b"onlyalpha.research.observation-selection.v1\0");
        hash.update(axis.snapshot);
        hash.update(axis.content_digest);
        for row in selection {
            hash.update(
                row.iter()
                    .map(|&included| u8::from(included))
                    .collect::<Vec<_>>(),
            );
        }
        Some(input::finish_digest(hash))
    } else {
        None
    };
    let factors = input::bind(axis, input.factors.iter().map(|r| r.0))?;
    let targets = input::bind(axis, input.targets.iter().map(|r| r.0))?;
    let selected = plan.resolve_pairs(&factors)?;
    let mut comparisons = Vec::with_capacity(factors.len() * targets.len());
    for (factor_index, factor) in input.factors.iter().enumerate() {
        for (target_index, target) in input.targets.iter().enumerate() {
            let rows =
                compare(factor.0, target.0, minimum, selection).collect::<Result<Vec<_>, _>>()?;
            let (ic_statistics, rank_ic_statistics) = effects(&rows)?;
            let coverage = summary::coverage(&rows)?;
            let stability = if plan.slices().is_empty() {
                None
            } else {
                Some(summary::stability(
                    &axis.timestamps[axis.warmup..],
                    &rows,
                    plan.slices(),
                )?)
            };
            comparisons.push(ResearchComparison {
                factor_index,
                target_index,
                rows,
                ic_statistics,
                rank_ic_statistics,
                coverage,
                stability,
            });
        }
    }
    let mut pairs = Vec::with_capacity(selected.len());
    for (first_index, second_index) in selected {
        let rows = compare(
            input.factors[first_index].0,
            input.factors[second_index].0,
            minimum,
            selection,
        )
        .map(|row| FactorPairRow::try_from(row?))
        .collect::<Result<Vec<_>, Error>>()?;
        let correlation = math::summarize(rows.iter().map(|r| r.correlation.clone()))?;
        let rank_correlation = math::summarize(rows.iter().map(|r| r.rank_correlation.clone()))?;
        pairs.push(FactorPairComparison {
            first_index,
            second_index,
            rows,
            correlation,
            rank_correlation,
        });
    }
    let research = research::evaluate_research(
        input,
        plan,
        selection,
        observation_selection_digest.as_deref(),
        evidence,
        research::ResearchBindings {
            factors: &factors,
            targets: &targets,
            pairs: &pairs,
        },
    )?;
    Ok(FactorReport {
        snapshot: axis.snapshot.into(),
        content_digest: axis.content_digest.into(),
        observation_selection_digest,
        instruments: axis.instruments.to_vec(),
        timestamps: axis.timestamps.to_vec(),
        warmup: axis.warmup,
        minimum_observations: minimum,
        factors,
        targets,
        comparisons,
        pairs,
        slices: plan.slices().to_vec(),
        slice_plan_digest: view::slice_plan_digest(plan.slices()),
        research,
    })
}

#[cfg(test)]
#[path = "tests/bindings.rs"]
mod binding_tests;

#[cfg(test)]
#[path = "tests/research_diagnostics.rs"]
mod research_diagnostics_tests;

#[cfg(test)]
#[path = "tests/dependency_binding.rs"]
mod target_dependency_tests;
