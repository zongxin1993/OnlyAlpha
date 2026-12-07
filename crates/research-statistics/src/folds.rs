//! 显式时间折、标签清除及冻结预测的配对增量统计。
use super::{
    Cell, Error, EvaluationAxis, EvaluationInput, MissingCounts, SeriesBinding, SeriesRef,
    SeriesStatistics, StatisticRow, TimeSlice, error, input, math,
};
use bigdecimal::num_bigint::BigInt;
use onlyalpha_domain::time::OnlyTimestamp;
use onlyalpha_operators::algebra::{MAX_CELLS, MAX_WINDOW_WORK};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, ops::Range};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WalkForwardFold {
    pub development: TimeSlice,
    pub evaluation: TimeSlice,
    pub minimum_gap_ns: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct IncrementalContribution {
    pub baseline: String,
    pub enhanced: String,
    pub target: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WalkForwardPlan {
    folds: Vec<WalkForwardFold>,
    increments: Vec<IncrementalContribution>,
    digest: String,
}

impl WalkForwardPlan {
    /// 评估窗口必须按时间升序且互不重叠，开发窗口可以扩张或滚动。
    pub fn new(
        folds: Vec<WalkForwardFold>,
        mut increments: Vec<IncrementalContribution>,
    ) -> Result<Self, Error> {
        if folds.len() > MAX_CELLS || increments.len() > MAX_CELLS {
            return Err(error("RESEARCH_RESOURCE_BUDGET"));
        }
        if folds.is_empty()
            || folds.iter().any(|fold| {
                !valid_window(fold.development)
                    || !valid_window(fold.evaluation)
                    || fold.development.end_ns + i128::from(fold.minimum_gap_ns)
                        > i128::from(fold.evaluation.start_ns)
            })
            || folds
                .windows(2)
                .any(|pair| pair[0].evaluation.end_ns > i128::from(pair[1].evaluation.start_ns))
        {
            return Err(error("RESEARCH_FOLD_INTERVAL"));
        }
        if increments.iter().any(|request| {
            request.baseline == request.enhanced
                || [&request.baseline, &request.enhanced, &request.target]
                    .into_iter()
                    .any(|name| !input::valid_name(name))
        }) {
            return Err(error("RESEARCH_INCREMENTAL_PLAN"));
        }
        increments.sort_unstable();
        if increments.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(error("RESEARCH_INCREMENTAL_PLAN"));
        }
        let mut hash = Sha256::new();
        hash.update(b"onlyalpha.research.walk-forward.v1\0");
        hash.update((folds.len() as u64).to_be_bytes());
        for fold in &folds {
            for window in [fold.development, fold.evaluation] {
                hash.update(window.start_ns.to_be_bytes());
                hash.update(window.end_ns.to_be_bytes());
            }
            hash.update(fold.minimum_gap_ns.to_be_bytes());
        }
        hash.update((increments.len() as u64).to_be_bytes());
        for request in &increments {
            for name in [&request.baseline, &request.enhanced, &request.target] {
                hash.update((name.len() as u64).to_be_bytes());
                hash.update(name.as_bytes());
            }
        }
        Ok(Self {
            folds,
            increments,
            digest: input::finish_digest(hash),
        })
    }

    pub fn folds(&self) -> &[WalkForwardFold] {
        &self.folds
    }

    pub fn increments(&self) -> &[IncrementalContribution] {
        &self.increments
    }

    pub fn digest(&self) -> &str {
        &self.digest
    }

    pub fn check_budget(
        &self,
        instruments: usize,
        periods: usize,
        factors: usize,
        targets: usize,
    ) -> Result<(), Error> {
        if targets == 0 {
            return Err(error("RESEARCH_FOLD_TARGET"));
        }
        // 两个窗口均可能覆盖整个面板，增量对照每期计算两组相关。
        let comparisons = factors.saturating_mul(targets);
        let work_rows = self.folds.len().saturating_mul(
            comparisons
                .saturating_add(self.increments.len())
                .saturating_mul(2),
        );
        let result_rows = work_rows.saturating_mul(periods);
        let sorting_cost = (usize::BITS - instruments.leading_zeros()) as usize;
        if result_rows
            .saturating_mul(16)
            .saturating_add(work_rows.saturating_mul(44))
            > MAX_CELLS
            || result_rows
                .saturating_mul(instruments)
                .saturating_mul(sorting_cost)
                > MAX_WINDOW_WORK
        {
            return Err(error("RESEARCH_RESOURCE_BUDGET"));
        }
        Ok(())
    }
}

fn valid_window(window: TimeSlice) -> bool {
    i128::from(window.start_ns) < window.end_ns && window.end_ns <= i128::from(i64::MAX) + 1
}

/// 对应实际绑定的研究序列。指纹与值摘要直接取自已求值的冻结列。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FoldEvidenceSubject {
    Comparison {
        factor: SeriesBinding,
        target: SeriesBinding,
    },
    Incremental {
        baseline: SeriesBinding,
        enhanced: SeriesBinding,
        target: SeriesBinding,
    },
}

/// 由样本保护方从同一条有序访问轨迹提供。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoldEvaluationAccess {
    pub sequence: u64,
    pub run_digest: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoldAccessTrace {
    pub authority_digest: String,
    pub trace_digest: String,
    pub freeze_sequence: u64,
    pub first_evaluation: FoldEvaluationAccess,
    pub current_evaluation: FoldEvaluationAccess,
    pub evaluation_access_count: u64,
}

/// 上游负责证据真实性、历史访问完整性及预测冻结记录。这里只校验范围、绑定和顺序。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoldEvidence {
    pub fold_index: usize,
    pub walk_forward_plan_digest: String,
    pub statistics_plan_digest: String,
    pub family_digest: String,
    pub panel_snapshot: String,
    pub panel_content_digest: String,
    pub selection_digest: Option<String>,
    pub development_window: TimeSlice,
    pub evaluation_window: TimeSlice,
    pub development_data: TimeSlice,
    pub subject: FoldEvidenceSubject,
    pub access: FoldAccessTrace,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FoldConfirmation {
    EvidenceMissing,
    AccessedBeforeFreeze,
    EvaluationReused,
    EvidenceConsistent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FoldSampleStatus {
    Included,
    Warmup,
    MissingTargetDependency,
    TargetOutsideAxis,
    TargetCrossesBoundary,
    TargetHorizonUnavailable,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FoldSampleCounts {
    pub included: usize,
    pub warmup: usize,
    pub missing_target_dependency: usize,
    pub target_outside_axis: usize,
    pub target_crosses_boundary: usize,
    pub target_horizon_unavailable: usize,
}

impl FoldSampleCounts {
    fn add(&mut self, status: FoldSampleStatus) {
        let count = match status {
            FoldSampleStatus::Included => &mut self.included,
            FoldSampleStatus::Warmup => &mut self.warmup,
            FoldSampleStatus::MissingTargetDependency => &mut self.missing_target_dependency,
            FoldSampleStatus::TargetOutsideAxis => &mut self.target_outside_axis,
            FoldSampleStatus::TargetCrossesBoundary => &mut self.target_crosses_boundary,
            FoldSampleStatus::TargetHorizonUnavailable => &mut self.target_horizon_unavailable,
        };
        *count += 1;
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoldStatisticRow {
    pub timestamp: OnlyTimestamp,
    pub eligibility: FoldSampleStatus,
    pub statistic: Option<StatisticRow>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoldWindowReport {
    pub rows: Vec<FoldStatisticRow>,
    pub sample_counts: FoldSampleCounts,
    pub ic: SeriesStatistics,
    pub rank_ic: SeriesStatistics,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoldComparison {
    pub factor_index: usize,
    pub target_index: usize,
    pub confirmation: FoldConfirmation,
    pub access_trace: Option<FoldAccessTrace>,
    pub development: FoldWindowReport,
    pub evaluation: FoldWindowReport,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IncrementalRow {
    pub timestamp: OnlyTimestamp,
    pub eligibility: FoldSampleStatus,
    pub baseline: Option<StatisticRow>,
    pub enhanced: Option<StatisticRow>,
    /// 缺失计数按各自列独立统计。同一个标的可以同时缺失多列。
    pub missing_baseline: usize,
    pub missing_enhanced: usize,
    pub missing_target: usize,
    pub delta_ic: Cell,
    pub delta_rank_ic: Cell,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IncrementalReport {
    pub baseline_index: usize,
    pub enhanced_index: usize,
    pub target_index: usize,
    pub confirmation: FoldConfirmation,
    pub access_trace: Option<FoldAccessTrace>,
    pub rows: Vec<IncrementalRow>,
    pub sample_counts: FoldSampleCounts,
    pub delta_ic: SeriesStatistics,
    pub delta_rank_ic: SeriesStatistics,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoldReport {
    pub fold: WalkForwardFold,
    pub comparisons: Vec<FoldComparison>,
    pub increments: Vec<IncrementalReport>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WalkForwardReport {
    pub plan_digest: String,
    pub statistics_plan_digest: String,
    pub family_digest: Option<String>,
    pub folds: Vec<FoldReport>,
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct FoldTargetDependency<'a> {
    pub max_lookahead: Option<usize>,
    /// 定长收益起止时点与预期网格一致的行。无此约束的通用标签为 None。
    pub horizon_rows: Option<&'a [bool]>,
}

pub(super) struct FoldEvaluationContext<'a> {
    pub targets: &'a [FoldTargetDependency<'a>],
    pub evidence: &'a [FoldEvidence],
    pub statistics_plan_digest: &'a str,
    pub family_digest: Option<&'a str>,
    pub selection_digest: Option<&'a str>,
    pub evaluation_run: Option<&'a str>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct IncrementalIndices {
    baseline: usize,
    enhanced: usize,
    target: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum SubjectIndices {
    Comparison { factor: usize, target: usize },
    Incremental(IncrementalIndices),
}

struct EvidenceIndexes<'a> {
    factors: BTreeMap<&'a str, (usize, &'a SeriesBinding)>,
    targets: BTreeMap<&'a str, (usize, &'a SeriesBinding)>,
}

impl<'a> EvidenceIndexes<'a> {
    fn new(factors: &'a [SeriesBinding], targets: &'a [SeriesBinding]) -> Self {
        let index = |bindings: &'a [SeriesBinding]| {
            bindings
                .iter()
                .enumerate()
                .map(|(index, item)| (item.name.as_str(), (index, item)))
                .collect()
        };
        Self {
            factors: index(factors),
            targets: index(targets),
        }
    }

    fn incremental_indices(
        &self,
        baseline: &str,
        enhanced: &str,
        target: &str,
    ) -> Option<IncrementalIndices> {
        Some(IncrementalIndices {
            baseline: self.factors.get(baseline)?.0,
            enhanced: self.factors.get(enhanced)?.0,
            target: self.targets.get(target)?.0,
        })
    }

    fn evidence_indices(&self, subject: &FoldEvidenceSubject) -> Option<SubjectIndices> {
        let exact = |bindings: &BTreeMap<&str, (usize, &SeriesBinding)>,
                     claimed: &SeriesBinding| {
            let &(index, actual) = bindings.get(claimed.name.as_str())?;
            (actual == claimed).then_some(index)
        };
        Some(match subject {
            FoldEvidenceSubject::Comparison { factor, target } => SubjectIndices::Comparison {
                factor: exact(&self.factors, factor)?,
                target: exact(&self.targets, target)?,
            },
            FoldEvidenceSubject::Incremental {
                baseline,
                enhanced,
                target,
            } => SubjectIndices::Incremental(IncrementalIndices {
                baseline: exact(&self.factors, baseline)?,
                enhanced: exact(&self.factors, enhanced)?,
                target: exact(&self.targets, target)?,
            }),
        })
    }
}

fn valid_digest(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn validate_access(trace: &FoldAccessTrace) -> Result<FoldConfirmation, Error> {
    let first = &trace.first_evaluation;
    let current = &trace.current_evaluation;
    let same_access = first == current;
    if ![
        &trace.authority_digest,
        &trace.trace_digest,
        &first.run_digest,
        &current.run_digest,
    ]
    .into_iter()
    .all(|digest| valid_digest(digest))
        || current.sequence < first.sequence
        || (same_access != (current.sequence == first.sequence))
        || (same_access != (current.run_digest == first.run_digest))
        || trace.evaluation_access_count == 0
        || (trace.evaluation_access_count == 1 && !same_access)
    {
        return Err(error("RESEARCH_FOLD_ACCESS_TRACE"));
    }
    Ok(if trace.freeze_sequence >= first.sequence {
        FoldConfirmation::AccessedBeforeFreeze
    } else if trace.evaluation_access_count != 1 {
        FoldConfirmation::EvaluationReused
    } else {
        FoldConfirmation::EvidenceConsistent
    })
}

#[derive(Clone, Copy)]
struct AcceptedEvidence<'a> {
    confirmation: FoldConfirmation,
    trace: &'a FoldAccessTrace,
}

fn index_evidence<'a>(
    axis: EvaluationAxis<'_>,
    plan: &WalkForwardPlan,
    context: &FoldEvaluationContext<'a>,
    indexes: &EvidenceIndexes<'_>,
    increments: &[IncrementalIndices],
) -> Result<BTreeMap<(usize, SubjectIndices), AcceptedEvidence<'a>>, Error> {
    let mut evidence = BTreeMap::new();
    if context.evidence.len() > MAX_CELLS {
        return Err(error("RESEARCH_RESOURCE_BUDGET"));
    }
    for claim in context.evidence {
        let binding_error = || error("RESEARCH_FOLD_EVIDENCE_BINDING");
        let fold = plan.folds.get(claim.fold_index).ok_or_else(binding_error)?;
        let subject = indexes
            .evidence_indices(&claim.subject)
            .ok_or_else(binding_error)?;
        if claim.panel_snapshot != axis.snapshot
            || claim.panel_content_digest != axis.content_digest
            || claim.walk_forward_plan_digest != plan.digest
            || claim.statistics_plan_digest != context.statistics_plan_digest
            || Some(claim.family_digest.as_str()) != context.family_digest
            || claim.selection_digest.as_deref() != context.selection_digest
            || claim.development_window != fold.development
            || claim.evaluation_window != fold.evaluation
            || Some(claim.access.current_evaluation.run_digest.as_str()) != context.evaluation_run
            || matches!(subject, SubjectIndices::Incremental(index) if increments.binary_search(&index).is_err())
        {
            return Err(binding_error());
        }
        if !valid_window(claim.development_data)
            || claim.development_data.start_ns < fold.development.start_ns
            || claim.development_data.end_ns > fold.development.end_ns
        {
            return Err(error("RESEARCH_FOLD_EVIDENCE_SCOPE"));
        }
        let accepted = AcceptedEvidence {
            confirmation: validate_access(&claim.access)?,
            trace: &claim.access,
        };
        if evidence
            .insert((claim.fold_index, subject), accepted)
            .is_some()
        {
            return Err(error("RESEARCH_FOLD_EVIDENCE_DUPLICATE"));
        }
    }
    Ok(evidence)
}

fn evidence_state(
    evidence: Option<&AcceptedEvidence<'_>>,
) -> (FoldConfirmation, Option<FoldAccessTrace>) {
    evidence.map_or((FoldConfirmation::EvidenceMissing, None), |claim| {
        (claim.confirmation, Some(claim.trace.clone()))
    })
}

fn window_rows(axis: EvaluationAxis<'_>, window: TimeSlice) -> Range<usize> {
    let start_ns = BigInt::from(window.start_ns);
    let end_ns = BigInt::from(window.end_ns);
    let start = axis
        .timestamps
        .partition_point(|time| time.unix_nanos() < &start_ns);
    let end = axis
        .timestamps
        .partition_point(|time| time.unix_nanos() < &end_ns);
    start..end
}

fn sample_status(
    axis: EvaluationAxis<'_>,
    end_ns: &BigInt,
    row: usize,
    dependency: FoldTargetDependency<'_>,
) -> FoldSampleStatus {
    if row < axis.warmup {
        return FoldSampleStatus::Warmup;
    }
    let Some(steps) = dependency.max_lookahead else {
        return FoldSampleStatus::MissingTargetDependency;
    };
    let Some(endpoint) = row
        .checked_add(steps)
        .and_then(|index| axis.timestamps.get(index))
    else {
        return FoldSampleStatus::TargetOutsideAxis;
    };
    if endpoint.unix_nanos() >= end_ns {
        return FoldSampleStatus::TargetCrossesBoundary;
    }
    if dependency.horizon_rows.is_some_and(|mask| !mask[row]) {
        return FoldSampleStatus::TargetHorizonUnavailable;
    }
    FoldSampleStatus::Included
}

fn summarize_window(
    input: &EvaluationInput<'_>,
    selection: Option<&[Vec<bool>]>,
    factor: SeriesRef<'_>,
    target: SeriesRef<'_>,
    window: TimeSlice,
    dependency: FoldTargetDependency<'_>,
) -> Result<FoldWindowReport, Error> {
    let range = window_rows(input.axis, window);
    let end_ns = BigInt::from(window.end_ns);
    let mut rows = Vec::with_capacity(range.len());
    let mut sample_counts = FoldSampleCounts::default();
    for row in range {
        let eligibility = sample_status(input.axis, &end_ns, row, dependency);
        sample_counts.add(eligibility);
        let mut statistic = None;
        if eligibility == FoldSampleStatus::Included {
            let mut pairs = Vec::new();
            let mut missing = MissingCounts::default();
            for (instrument, (signal, label)) in factor.values.iter().zip(target.values).enumerate()
            {
                if selection.is_some_and(|mask| !mask[row][instrument]) {
                    continue;
                }
                match (&signal[row], &label[row]) {
                    (Some(signal), Some(label)) => pairs.push((signal, label)),
                    (None, Some(_)) => missing.missing_factor_only += 1,
                    (Some(_), None) => missing.missing_target_only += 1,
                    (None, None) => missing.missing_both += 1,
                }
            }
            statistic = Some(math::row(pairs, missing, input.minimum_observations)?);
        }
        rows.push(FoldStatisticRow {
            timestamp: input.axis.timestamps[row].clone(),
            eligibility,
            statistic,
        });
    }
    let ic = math::summarize(
        rows.iter()
            .map(|row| row.statistic.as_ref().and_then(|stat| stat.ic.clone())),
    )?;
    let rank_ic = math::summarize(
        rows.iter()
            .map(|row| row.statistic.as_ref().and_then(|stat| stat.rank_ic.clone())),
    )?;
    Ok(FoldWindowReport {
        rows,
        sample_counts,
        ic,
        rank_ic,
    })
}

fn incremental_row(
    input: &EvaluationInput<'_>,
    selection: Option<&[Vec<bool>]>,
    indices: IncrementalIndices,
    row: usize,
    eligibility: FoldSampleStatus,
) -> Result<IncrementalRow, Error> {
    let mut result = IncrementalRow {
        timestamp: input.axis.timestamps[row].clone(),
        eligibility,
        baseline: None,
        enhanced: None,
        missing_baseline: 0,
        missing_enhanced: 0,
        missing_target: 0,
        delta_ic: None,
        delta_rank_ic: None,
    };
    if eligibility != FoldSampleStatus::Included {
        return Ok(result);
    }
    let baseline = input.factors[indices.baseline].0;
    let enhanced = input.factors[indices.enhanced].0;
    let target = input.targets[indices.target].0;
    let mut baseline_pairs = Vec::new();
    let mut enhanced_pairs = Vec::new();
    for instrument in 0..input.axis.instruments.len() {
        if selection.is_some_and(|mask| !mask[row][instrument]) {
            continue;
        }
        let base_value = baseline.values[instrument][row].as_ref();
        let next_value = enhanced.values[instrument][row].as_ref();
        let label_value = target.values[instrument][row].as_ref();
        result.missing_baseline += usize::from(base_value.is_none());
        result.missing_enhanced += usize::from(next_value.is_none());
        result.missing_target += usize::from(label_value.is_none());
        if let (Some(base), Some(next), Some(label)) = (base_value, next_value, label_value) {
            baseline_pairs.push((base, label));
            enhanced_pairs.push((next, label));
        }
    }
    let baseline = math::row(
        baseline_pairs,
        MissingCounts::default(),
        input.minimum_observations,
    )?;
    let enhanced = math::row(
        enhanced_pairs,
        MissingCounts::default(),
        input.minimum_observations,
    )?;
    result.delta_ic = enhanced
        .ic
        .as_ref()
        .zip(baseline.ic.as_ref())
        .map(|(next, base)| next - base);
    result.delta_rank_ic = enhanced
        .rank_ic
        .as_ref()
        .zip(baseline.rank_ic.as_ref())
        .map(|(next, base)| next - base);
    result.baseline = Some(baseline);
    result.enhanced = Some(enhanced);
    Ok(result)
}

/// 消费已有评估入口校验过的同轴输入、序列摘要和证券池掩码。
pub(super) fn evaluate_walk_forward(
    input: &EvaluationInput<'_>,
    factors: &[SeriesBinding],
    targets: &[SeriesBinding],
    selection: Option<&[Vec<bool>]>,
    plan: &WalkForwardPlan,
    context: FoldEvaluationContext<'_>,
) -> Result<WalkForwardReport, Error> {
    plan.check_budget(
        input.axis.instruments.len(),
        input.axis.timestamps.len(),
        factors.len(),
        targets.len(),
    )?;
    if !valid_digest(context.statistics_plan_digest)
        || context
            .family_digest
            .is_some_and(|digest| !valid_digest(digest))
        || context
            .selection_digest
            .is_some_and(|digest| !valid_digest(digest))
        || context
            .evaluation_run
            .is_some_and(|digest| !valid_digest(digest))
    {
        return Err(error("RESEARCH_FOLD_EVIDENCE_BINDING"));
    }
    if (!context.targets.is_empty() && context.targets.len() != targets.len())
        || context.targets.iter().any(|dependency| {
            dependency
                .horizon_rows
                .is_some_and(|mask| mask.len() != input.axis.timestamps.len())
        })
    {
        return Err(error("RESEARCH_FOLD_TARGET"));
    }
    let indexes = EvidenceIndexes::new(factors, targets);
    let increments: Vec<_> = plan
        .increments
        .iter()
        .map(|request| {
            indexes
                .incremental_indices(&request.baseline, &request.enhanced, &request.target)
                .ok_or_else(|| error("RESEARCH_INCREMENTAL_BINDING"))
        })
        .collect::<Result<_, _>>()?;
    let mut increment_keys = increments.clone();
    increment_keys.sort_unstable();
    let evidence = index_evidence(input.axis, plan, &context, &indexes, &increment_keys)?;
    let dependency = |target| context.targets.get(target).copied().unwrap_or_default();
    let mut folds = Vec::with_capacity(plan.folds.len());
    for (fold_index, &fold) in plan.folds.iter().enumerate() {
        let mut comparisons = Vec::with_capacity(factors.len() * targets.len());
        for (factor_index, factor) in input.factors.iter().enumerate() {
            for (target_index, target) in input.targets.iter().enumerate() {
                let key = SubjectIndices::Comparison {
                    factor: factor_index,
                    target: target_index,
                };
                let (confirmation, access_trace) = evidence_state(evidence.get(&(fold_index, key)));
                comparisons.push(FoldComparison {
                    factor_index,
                    target_index,
                    confirmation,
                    access_trace,
                    development: summarize_window(
                        input,
                        selection,
                        factor.0,
                        target.0,
                        fold.development,
                        dependency(target_index),
                    )?,
                    evaluation: summarize_window(
                        input,
                        selection,
                        factor.0,
                        target.0,
                        fold.evaluation,
                        dependency(target_index),
                    )?,
                });
            }
        }
        let mut incremental = Vec::with_capacity(increments.len());
        let end_ns = BigInt::from(fold.evaluation.end_ns);
        for &indices in &increments {
            let key = SubjectIndices::Incremental(indices);
            let (confirmation, access_trace) = evidence_state(evidence.get(&(fold_index, key)));
            let range = window_rows(input.axis, fold.evaluation);
            let mut rows = Vec::with_capacity(range.len());
            let mut sample_counts = FoldSampleCounts::default();
            for row in range {
                let eligibility =
                    sample_status(input.axis, &end_ns, row, dependency(indices.target));
                sample_counts.add(eligibility);
                rows.push(incremental_row(
                    input,
                    selection,
                    indices,
                    row,
                    eligibility,
                )?);
            }
            let delta_ic = math::summarize(rows.iter().map(|row| row.delta_ic.clone()))?;
            let delta_rank_ic = math::summarize(rows.iter().map(|row| row.delta_rank_ic.clone()))?;
            incremental.push(IncrementalReport {
                baseline_index: indices.baseline,
                enhanced_index: indices.enhanced,
                target_index: indices.target,
                confirmation,
                access_trace,
                rows,
                sample_counts,
                delta_ic,
                delta_rank_ic,
            });
        }
        folds.push(FoldReport {
            fold,
            comparisons,
            increments: incremental,
        });
    }
    Ok(WalkForwardReport {
        plan_digest: plan.digest.clone(),
        statistics_plan_digest: context.statistics_plan_digest.to_owned(),
        family_digest: context.family_digest.map(str::to_owned),
        folds,
    })
}

#[cfg(test)]
#[path = "tests/folds.rs"]
mod tests;
