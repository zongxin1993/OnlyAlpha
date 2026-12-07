use super::{
    Cell, Decimal, Error, error,
    input::{finish_digest, valid_name},
    math::{center, context, divide, dot, mean, publish, sqrt},
};
use bigdecimal::{RoundingMode, Signed, ToPrimitive, Zero};
use onlyalpha_operators::algebra::{MAX_CELLS, MAX_INPUT_DIGITS, MAX_INPUT_SCALE, MAX_WINDOW_WORK};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, f64::consts::SQRT_2};

const INFERENCE_VERSION: &str = "onlyalpha.research.mean-inference.v1";
const BOOTSTRAP_DOMAIN: &[u8] = b"onlyalpha.research.moving-block-index.v1\0";
const DSR_VERSION: &str = "onlyalpha.research.deflated-sharpe.v1";
const MAX_NORMAL_Z: f64 = 36.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InferenceAlternative {
    TwoSided,
    Greater,
    Less,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InferenceMethod {
    /// 截距均值的 Bartlett HAC。正态渐近参考分布，无小样本倍率。
    NeweyWest { lag: usize },
    /// 固定长度、非循环移动区块，抽至原序列的长度。
    MovingBlockBootstrap {
        block_length: usize,
        replicates: usize,
        seed: [u8; 32],
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InferencePlan {
    pub null_mean: Decimal,
    pub alpha: Decimal,
    pub alternative: InferenceAlternative,
    pub minimum_observations: usize,
    pub method: InferenceMethod,
    /// 对滞后阶数或区块长度适用性的上游假设。
    pub dependence_assumption: String,
}

impl InferencePlan {
    pub(super) fn validate(&self) -> Result<(), Error> {
        validate_decimal(&self.null_mean)?;
        validate_decimal(&self.alpha)?;
        if self.minimum_observations < 2
            || self.alpha <= Decimal::zero()
            || self.alpha >= Decimal::from(1u8)
            || !valid_name(&self.dependence_assumption)
            || matches!(
                self.method,
                InferenceMethod::MovingBlockBootstrap {
                    block_length: 0 | 1,
                    ..
                } | InferenceMethod::MovingBlockBootstrap { replicates: 0, .. }
            )
        {
            return Err(error("RESEARCH_PLAN_INVALID"));
        }
        Ok(())
    }

    fn allow_percentile_interval(&self, replicates: usize) -> bool {
        &self.alpha * decimal_count(replicates) >= Decimal::from(40u8)
    }

    /// 单个假设最坏计算量。上层可跨假设分配同一预算。
    pub(super) fn work(&self, periods: usize) -> usize {
        match self.method {
            InferenceMethod::NeweyWest { lag } => {
                periods.saturating_mul(lag.min(periods).saturating_add(4))
            }
            InferenceMethod::MovingBlockBootstrap {
                block_length,
                replicates,
                ..
            } => {
                let blocks = periods.div_ceil(block_length.max(1));
                let sort = if self.allow_percentile_interval(replicates) {
                    replicates.checked_ilog2().unwrap_or(0) as usize + 1
                } else {
                    0
                };
                periods.saturating_mul(4).saturating_add(
                    replicates.saturating_mul(blocks.saturating_add(sort).saturating_add(3)),
                )
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum InferenceOverlap {
    Known { periods: usize },
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InferenceStatus {
    Valid,
    GridUnavailable,
    GapInGrid,
    UnknownOverlap,
    InsufficientDependenceCoverage,
    InsufficientObservations,
    InvalidBandwidth,
    DegenerateVariance,
    InsufficientBlocks,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InferenceIntervalStatus {
    Available,
    InferenceUnavailable,
    InsufficientTailReplicates,
    DegenerateInterval,
    NormalTailOutOfRange,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InferenceInterval {
    pub lower: Decimal,
    pub upper: Decimal,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BootstrapDiagnostics {
    pub candidate_starts: usize,
    pub blocks_per_replicate: usize,
    pub extreme_replicates: usize,
    pub conditional_mean: Decimal,
    pub p_value_resolution: Decimal,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InferenceResult {
    pub version: &'static str,
    pub plan: InferencePlan,
    pub status: InferenceStatus,
    pub expected_periods: Option<usize>,
    pub observations: usize,
    pub trimmed_leading: usize,
    pub trimmed_trailing: usize,
    pub overlap_periods: Option<usize>,
    pub estimate: Cell,
    pub standard_error: Cell,
    /// HAC 为 z 值，Bootstrap 为观测均值与零假设之差。
    pub statistic: Cell,
    /// 供假设校正使用，不经过显示精度舍入。
    pub p_value: Cell,
    /// 极端正态尾概率按可计算范围给出保守上界。
    pub normal_tail_bounded: bool,
    pub interval_status: InferenceIntervalStatus,
    pub interval: Option<InferenceInterval>,
    pub bootstrap: Option<BootstrapDiagnostics>,
}

pub(super) fn infer_mean(
    grid: Option<&[Cell]>,
    overlap: InferenceOverlap,
    plan: &InferencePlan,
) -> Result<InferenceResult, Error> {
    plan.validate()?;
    let overlap_periods = match overlap {
        InferenceOverlap::Known { periods: 0 } => return Err(error("RESEARCH_PLAN_INVALID")),
        InferenceOverlap::Known { periods } => Some(periods),
        InferenceOverlap::Unknown => None,
    };
    let mut result = InferenceResult {
        version: INFERENCE_VERSION,
        plan: plan.clone(),
        status: InferenceStatus::GridUnavailable,
        expected_periods: grid.map(<[Cell]>::len),
        observations: 0,
        trimmed_leading: 0,
        trimmed_trailing: 0,
        overlap_periods,
        estimate: None,
        standard_error: None,
        statistic: None,
        p_value: None,
        normal_tail_bounded: false,
        interval_status: InferenceIntervalStatus::InferenceUnavailable,
        interval: None,
        bootstrap: None,
    };
    let Some(grid) = grid else {
        return Ok(result);
    };
    if grid.len() > MAX_CELLS {
        return Err(error("RESEARCH_RESOURCE_BUDGET"));
    }
    result.observations = grid.iter().filter(|cell| cell.is_some()).count();
    let start = grid.iter().take_while(|cell| cell.is_none()).count();
    let end = grid
        .iter()
        .rposition(Option::is_some)
        .map_or(start, |end| end + 1);
    result.trimmed_leading = start;
    result.trimmed_trailing = grid.len() - end;
    let periods = end - start;
    if periods != result.observations {
        result.status = InferenceStatus::GapInGrid;
        return Ok(result);
    }
    if periods < plan.minimum_observations {
        result.status = InferenceStatus::InsufficientObservations;
        return Ok(result);
    }
    let Some(overlap_periods) = overlap_periods else {
        result.status = InferenceStatus::UnknownOverlap;
        return Ok(result);
    };
    result.status = match plan.method {
        InferenceMethod::NeweyWest { lag } if lag >= periods => InferenceStatus::InvalidBandwidth,
        InferenceMethod::NeweyWest { lag } if lag < overlap_periods - 1 => {
            InferenceStatus::InsufficientDependenceCoverage
        }
        InferenceMethod::MovingBlockBootstrap { block_length, .. }
            if block_length < overlap_periods =>
        {
            InferenceStatus::InsufficientDependenceCoverage
        }
        InferenceMethod::MovingBlockBootstrap { block_length, .. }
            if periods / 2 < block_length =>
        {
            InferenceStatus::InsufficientBlocks
        }
        _ => InferenceStatus::Valid,
    };
    if result.status != InferenceStatus::Valid {
        return Ok(result);
    }
    if plan.work(periods) > MAX_WINDOW_WORK
        || matches!(
            plan.method,
            InferenceMethod::MovingBlockBootstrap { replicates, .. }
                if plan.allow_percentile_interval(replicates) && replicates > MAX_CELLS
        )
    {
        return Err(error("RESEARCH_RESOURCE_BUDGET"));
    }
    let values: Vec<_> = grid[start..end].iter().flatten().cloned().collect();
    match plan.method {
        InferenceMethod::NeweyWest { lag } => newey_west(values, lag, &mut result)?,
        InferenceMethod::MovingBlockBootstrap {
            block_length,
            replicates,
            seed,
        } => {
            moving_block_bootstrap(&values, block_length, replicates, &seed, &mut result)?;
        }
    }
    Ok(result)
}

fn decimal_count(value: usize) -> Decimal {
    Decimal::from(value as u64)
}

fn validate_decimal(value: &Decimal) -> Result<(), Error> {
    if value.digits() > MAX_INPUT_DIGITS
        || value.as_bigint_and_scale().1.unsigned_abs() > MAX_INPUT_SCALE as u64
    {
        return Err(error("RESEARCH_NUMERIC_BUDGET"));
    }
    Ok(())
}

fn numeric_failure() -> Error {
    error("RESEARCH_NUMERIC_FAILURE")
}

fn to_float(value: &Decimal) -> Result<f64, Error> {
    value
        .to_f64()
        .filter(|value| value.is_finite())
        .ok_or_else(numeric_failure)
}

fn from_float(value: f64) -> Result<Decimal, Error> {
    if !value.is_finite() {
        return Err(numeric_failure());
    }
    // 最短往返表示，保留极小尾概率供未舍入的家族校正使用。
    value.to_string().parse().map_err(|_| numeric_failure())
}

fn normal_survival(z: f64) -> f64 {
    0.5 * libm::erfc(z / SQRT_2)
}

fn normal_quantile_from_survival(probability: f64) -> Option<f64> {
    if !(normal_survival(MAX_NORMAL_Z)..=0.5).contains(&probability) {
        return None;
    }
    if probability == 0.5 {
        return Some(0.0);
    }
    let mut low = 0.0;
    let mut high = MAX_NORMAL_Z;
    for _ in 0..80 {
        let middle = (low + high) * 0.5;
        if normal_survival(middle) > probability {
            low = middle;
        } else {
            high = middle;
        }
    }
    Some((low + high) * 0.5)
}

fn newey_west(
    mut values: Vec<Decimal>,
    lag: usize,
    result: &mut InferenceResult,
) -> Result<(), Error> {
    let ctx = context();
    let n = decimal_count(values.len());
    let estimation_origin = &values[0];
    let offsets: Vec<_> = values
        .iter()
        .map(|value| value - estimation_origin)
        .collect();
    let estimate = estimation_origin + mean(&ctx, &offsets)?;
    result.estimate = Some(publish(&estimate)?);
    center(&ctx, &mut values)?;
    let mut meat = dot(&ctx, &values, &values);
    if meat.is_zero() {
        result.status = InferenceStatus::DegenerateVariance;
        return Ok(());
    }
    for step in 1..=lag {
        let weight = divide(&decimal_count(lag + 1 - step), &decimal_count(lag + 1))?;
        let cross = dot(&ctx, &values[..values.len() - step], &values[step..]);
        let covariance = ctx.multiply(&weight, &cross) * Decimal::from(2u8);
        meat = ctx.add_refs(&meat, &covariance);
    }
    if meat.is_negative() {
        return Err(numeric_failure());
    }
    if meat.is_zero() {
        result.status = InferenceStatus::DegenerateVariance;
        return Ok(());
    }
    let standard_error = sqrt(&divide(&meat, &(&n * &n))?)?;
    let statistic = divide(&(&estimate - &result.plan.null_mean), &standard_error)?;
    let z = to_float(&statistic)?;
    let tail_z = match result.plan.alternative {
        InferenceAlternative::TwoSided => z.abs(),
        InferenceAlternative::Greater => z,
        InferenceAlternative::Less => -z,
    };
    let tail_factor = if result.plan.alternative == InferenceAlternative::TwoSided {
        2.0
    } else {
        1.0
    };
    result.standard_error = Some(publish(&standard_error)?);
    result.statistic = Some(publish(&statistic)?);
    result.p_value = Some(from_float(
        tail_factor * normal_survival(tail_z.min(MAX_NORMAL_Z)),
    )?);
    result.normal_tail_bounded = tail_z > MAX_NORMAL_Z;
    if let Some(critical_z) = normal_quantile_from_survival(0.5 * to_float(&result.plan.alpha)?) {
        let margin = standard_error * from_float(critical_z)?;
        result.interval = Some(InferenceInterval {
            lower: publish(&(&estimate - &margin))?,
            upper: publish(&(&estimate + &margin))?,
        });
        result.interval_status = InferenceIntervalStatus::Available;
    } else {
        result.interval_status = InferenceIntervalStatus::NormalTailOutOfRange;
    }
    Ok(())
}

fn block_index(
    seed: &[u8; 32],
    replicate: usize,
    draw: usize,
    candidate_starts: usize,
) -> Result<usize, Error> {
    let bound = candidate_starts as u64;
    let reject_below = bound.wrapping_neg() % bound;
    let mut hash = Sha256::new();
    hash.update(BOOTSTRAP_DOMAIN);
    hash.update(seed);
    hash.update((replicate as u64).to_be_bytes());
    hash.update((draw as u64).to_be_bytes());
    for attempt in 0..128u64 {
        let mut candidate = hash.clone();
        candidate.update(attempt.to_be_bytes());
        let digest = candidate.finalize();
        let mut first = [0u8; 8];
        first.copy_from_slice(&digest[..8]);
        let value = u64::from_be_bytes(first);
        if value >= reject_below {
            return Ok((value % bound) as usize);
        }
    }
    Err(numeric_failure())
}

fn varies(values: &[Decimal]) -> bool {
    values.windows(2).any(|pair| pair[0] != pair[1])
}

fn block_sums(prefix: &[Decimal], starts: usize, length: usize) -> Vec<Decimal> {
    (0..starts)
        .map(|start| &prefix[start + length] - &prefix[start])
        .collect()
}

fn percentile_index(probability: &Decimal, count: usize) -> Result<usize, Error> {
    (probability * decimal_count(count))
        .with_scale_round(0, RoundingMode::Ceiling)
        .to_usize()
        .and_then(|rank| rank.checked_sub(1))
        .filter(|index| *index < count)
        .ok_or_else(numeric_failure)
}

fn moving_block_bootstrap(
    values: &[Decimal],
    block_length: usize,
    replicates: usize,
    seed: &[u8; 32],
    result: &mut InferenceResult,
) -> Result<(), Error> {
    let origin = &values[0];
    let n = decimal_count(values.len());
    let mut prefix = Vec::with_capacity(values.len() + 1);
    let mut observed_sum = Decimal::zero();
    prefix.push(observed_sum.clone());
    for value in values {
        observed_sum += value - origin;
        prefix.push(observed_sum.clone());
    }
    result.estimate = Some(publish(&(origin + divide(&observed_sum, &n)?))?);
    let candidate_starts = values.len() - block_length + 1;
    let complete_draws = values.len() / block_length;
    let tail_length = values.len() % block_length;
    let full_sums = block_sums(&prefix, candidate_starts, block_length);
    let tail_sums = (tail_length > 0).then(|| block_sums(&prefix, candidate_starts, tail_length));
    if !varies(&full_sums) && !tail_sums.as_deref().is_some_and(varies) {
        result.status = InferenceStatus::DegenerateVariance;
        return Ok(());
    }

    let n_starts = decimal_count(candidate_starts);
    let mut center_numerator = full_sums.iter().sum::<Decimal>() * decimal_count(complete_draws);
    if let Some(tail_sums) = &tail_sums {
        center_numerator += tail_sums.iter().sum::<Decimal>();
    }
    let observed_difference_sum = observed_sum - (&result.plan.null_mean - origin) * &n;
    let observed_scaled = &observed_difference_sum * &n_starts;
    let absolute_observed = observed_scaled.abs();
    let mut extreme_replicates = 0;
    let has_interval = result.plan.allow_percentile_interval(replicates);
    let mut resampled_totals = if has_interval {
        Vec::with_capacity(replicates)
    } else {
        Vec::new()
    };
    for replicate in 0..replicates {
        let mut total = Decimal::zero();
        for draw in 0..complete_draws {
            total += &full_sums[block_index(seed, replicate, draw, candidate_starts)?];
        }
        if let Some(tail_sums) = &tail_sums {
            total += &tail_sums[block_index(seed, replicate, complete_draws, candidate_starts)?];
        }
        // 用精确分子比较零假设和重采样的尾部，避免舍入改变并列。
        let centered = &total * &n_starts - &center_numerator;
        let extreme = match result.plan.alternative {
            InferenceAlternative::TwoSided => centered.abs() >= absolute_observed,
            InferenceAlternative::Greater => centered >= observed_scaled,
            InferenceAlternative::Less => centered <= observed_scaled,
        };
        extreme_replicates += usize::from(extreme);
        if has_interval {
            resampled_totals.push(total);
        }
    }

    let denominator = decimal_count(replicates + 1);
    result.p_value = Some(divide(
        &decimal_count(extreme_replicates + 1),
        &denominator,
    )?);
    result.statistic = Some(publish(&divide(&observed_difference_sum, &n)?)?);
    result.bootstrap = Some(BootstrapDiagnostics {
        candidate_starts,
        blocks_per_replicate: complete_draws + usize::from(tail_sums.is_some()),
        extreme_replicates,
        conditional_mean: publish(&(origin + divide(&center_numerator, &(&n * &n_starts))?))?,
        p_value_resolution: divide(&Decimal::from(1u8), &denominator)?,
    });
    if !has_interval {
        result.interval_status = InferenceIntervalStatus::InsufficientTailReplicates;
        return Ok(());
    }
    resampled_totals.sort_unstable();
    let tail = result.plan.alpha.half();
    let lower = &resampled_totals[percentile_index(&tail, replicates)?];
    let upper = &resampled_totals[percentile_index(&(Decimal::from(1u8) - tail), replicates)?];
    if lower == upper {
        result.interval_status = InferenceIntervalStatus::DegenerateInterval;
    } else {
        result.interval = Some(InferenceInterval {
            lower: publish(&(origin + divide(lower, &n)?))?,
            upper: publish(&(origin + divide(upper, &n)?))?,
        });
        result.interval_status = InferenceIntervalStatus::Available;
    }
    Ok(())
}

/// 上游冻结采样计划的分组或频率口径由收益序列的 convention_digest 标识。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DsrSampling<'a> {
    Unavailable,
    NonOverlapping { evidence_digest: &'a str },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DsrReturnObservation {
    pub start_ns: i64,
    pub end_ns: i64,
    pub excess_return: Decimal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DsrReturnSeries<'a> {
    pub trial_id: &'a str,
    pub source_digest: &'a str,
    /// 收益频率、超额收益定义和单期 Sharpe 的计算口径。
    pub convention_digest: &'a str,
    pub sampling: DsrSampling<'a>,
    pub observations: &'a [DsrReturnObservation],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DsrTrialCoverage<'a> {
    Unavailable,
    Incomplete { evidence_digest: &'a str },
    Complete { evidence_digest: &'a str },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DsrEffectiveTrials<'a> {
    pub count: Decimal,
    pub evidence_digest: &'a str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DsrSharpeTrial<'a> {
    pub trial_id: &'a str,
    pub source_digest: &'a str,
    pub convention_digest: &'a str,
    /// 以该收益频率报告的单期 Sharpe。
    pub period_sharpe: Decimal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DsrTrialHistory<'a> {
    pub coverage: DsrTrialCoverage<'a>,
    pub effective_trials: Option<&'a DsrEffectiveTrials<'a>>,
    pub trials: &'a [DsrSharpeTrial<'a>],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DsrInput<'a> {
    pub selected: DsrReturnSeries<'a>,
    pub history: Option<DsrTrialHistory<'a>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DsrStatus {
    Valid,
    SamplingUnavailable,
    OverlappingReturns,
    InsufficientReturnObservations,
    ZeroReturnVariance,
    TrialHistoryUnavailable,
    TrialHistoryIncomplete,
    EffectiveTrialsUnavailable,
    InsufficientIndependentTrials,
    ZeroTrialVariance,
    DegenerateSharpeVariance,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DsrResult {
    pub version: &'static str,
    pub input_digest: String,
    pub selected_trial_id: String,
    pub return_source_digest: String,
    pub convention_digest: String,
    pub sampling_evidence_digest: Option<String>,
    pub search_evidence_digest: Option<String>,
    pub effective_trials_evidence_digest: Option<String>,
    pub status: DsrStatus,
    pub observations: usize,
    pub declared_trials: usize,
    pub effective_trials: Cell,
    pub selected_sharpe: Cell,
    pub skewness: Cell,
    /// 普通峰度，正态分布的值为 3。
    pub kurtosis: Cell,
    pub trial_sharpe_variance: Cell,
    pub expected_maximum_sharpe: Cell,
    pub probability: Cell,
    pub normal_tail_bounded: bool,
}

fn dsr_binding_failure() -> Error {
    error("RESEARCH_DSR_BINDING")
}

fn digest_text(hash: &mut Sha256, text: &str) {
    hash.update((text.len() as u64).to_be_bytes());
    hash.update(text.as_bytes());
}

fn bind_digest(hash: &mut Sha256, text: &str) -> Result<(), Error> {
    if text.len() != 64
        || !text
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(dsr_binding_failure());
    }
    digest_text(hash, text);
    Ok(())
}

fn digest_decimal(hash: &mut Sha256, value: &Decimal) -> Result<(), Error> {
    validate_decimal(value)?;
    let (coefficient, scale) = value.normalized().as_bigint_and_exponent();
    digest_text(hash, &coefficient.to_string());
    hash.update(scale.to_be_bytes());
    Ok(())
}

fn bind_dsr(input: &DsrInput<'_>) -> Result<String, Error> {
    let selected = &input.selected;
    if !valid_name(selected.trial_id)
        || selected
            .observations
            .iter()
            .any(|row| row.start_ns >= row.end_ns)
        || selected
            .observations
            .windows(2)
            .any(|pair| pair[0].start_ns >= pair[1].start_ns)
    {
        return Err(dsr_binding_failure());
    }
    let mut hash = Sha256::new();
    digest_text(&mut hash, DSR_VERSION);
    digest_text(&mut hash, selected.trial_id);
    bind_digest(&mut hash, selected.source_digest)?;
    bind_digest(&mut hash, selected.convention_digest)?;
    match selected.sampling {
        DsrSampling::Unavailable => hash.update([0]),
        DsrSampling::NonOverlapping { evidence_digest } => {
            hash.update([1]);
            bind_digest(&mut hash, evidence_digest)?;
        }
    }
    hash.update((selected.observations.len() as u64).to_be_bytes());
    for row in selected.observations {
        hash.update(row.start_ns.to_be_bytes());
        hash.update(row.end_ns.to_be_bytes());
        digest_decimal(&mut hash, &row.excess_return)?;
    }
    let Some(history) = input.history else {
        hash.update([0]);
        return Ok(finish_digest(hash));
    };
    hash.update([1]);
    match history.coverage {
        DsrTrialCoverage::Unavailable => hash.update([0]),
        DsrTrialCoverage::Incomplete { evidence_digest } => {
            hash.update([1]);
            bind_digest(&mut hash, evidence_digest)?;
        }
        DsrTrialCoverage::Complete { evidence_digest } => {
            hash.update([2]);
            bind_digest(&mut hash, evidence_digest)?;
        }
    }
    if let Some(effective) = history.effective_trials {
        hash.update([1]);
        digest_decimal(&mut hash, &effective.count)?;
        bind_digest(&mut hash, effective.evidence_digest)?;
        if effective.count.is_negative() || effective.count > decimal_count(history.trials.len()) {
            return Err(dsr_binding_failure());
        }
    } else {
        hash.update([0]);
    }
    let mut trials = BTreeMap::new();
    for trial in history.trials {
        if !valid_name(trial.trial_id)
            || trial.convention_digest != selected.convention_digest
            || trials.insert(trial.trial_id, trial).is_some()
        {
            return Err(dsr_binding_failure());
        }
        if trial.trial_id == selected.trial_id && trial.source_digest != selected.source_digest {
            return Err(dsr_binding_failure());
        }
    }
    if matches!(history.coverage, DsrTrialCoverage::Complete { .. })
        && !trials.contains_key(selected.trial_id)
    {
        return Err(dsr_binding_failure());
    }
    hash.update((trials.len() as u64).to_be_bytes());
    for (_, trial) in trials {
        digest_text(&mut hash, trial.trial_id);
        bind_digest(&mut hash, trial.source_digest)?;
        digest_decimal(&mut hash, &trial.period_sharpe)?;
    }
    Ok(finish_digest(hash))
}

fn return_moments(values: &[Decimal]) -> Result<Option<(Decimal, Decimal, Decimal)>, Error> {
    let ctx = context();
    let origin = &values[0];
    let offsets: Vec<_> = values.iter().map(|value| value - origin).collect();
    let average = origin + mean(&ctx, &offsets)?;
    let mut residuals = offsets;
    center(&ctx, &mut residuals)?;
    let squares: Vec<_> = residuals
        .iter()
        .map(|value| ctx.multiply(value, value))
        .collect();
    let sum_squares = squares.iter().sum::<Decimal>();
    if sum_squares.is_zero() {
        return Ok(None);
    }
    let n = decimal_count(values.len());
    let variance = divide(&sum_squares, &n)?;
    let std = sqrt(&divide(&sum_squares, &decimal_count(values.len() - 1))?)?;
    let skewness = divide(
        &dot(&ctx, &squares, &residuals),
        &(&variance * sqrt(&variance)? * &n),
    )?;
    let kurtosis = divide(
        &dot(&ctx, &squares, &squares),
        &(&variance * &variance * &n),
    )?;
    Ok(Some((divide(&average, &std)?, skewness, kurtosis)))
}

fn expected_maximum_sharpe(
    variance: &Decimal,
    effective_trials: &Decimal,
) -> Result<Decimal, Error> {
    const EULER_MASCHERONI: f64 = 0.577_215_664_901_532_9;
    let q = 1.0 / to_float(effective_trials)?;
    let ordinary_maximum = normal_quantile_from_survival(q).ok_or_else(numeric_failure)?;
    let euler_maximum =
        normal_quantile_from_survival(q / std::f64::consts::E).ok_or_else(numeric_failure)?;
    let maximum = (1.0 - EULER_MASCHERONI) * ordinary_maximum + EULER_MASCHERONI * euler_maximum;
    Ok(sqrt(variance)? * from_float(maximum)?)
}

fn dsr_probability(
    sharpe: &Decimal,
    maximum_sharpe: &Decimal,
    skewness: &Decimal,
    kurtosis: &Decimal,
    observations: usize,
) -> Result<Option<(Decimal, bool)>, Error> {
    let one = Decimal::from(1u8);
    let variance = &one - skewness * sharpe + (&(kurtosis - &one) * sharpe * sharpe).half().half();
    if variance <= Decimal::zero() {
        return Ok(None);
    }
    let numerator = (sharpe - maximum_sharpe) * sqrt(&decimal_count(observations - 1))?;
    let z = to_float(&divide(&numerator, &sqrt(&variance)?)?)?;
    let probability = from_float(normal_survival((-z).min(MAX_NORMAL_Z)))?;
    Ok(Some((probability, -z > MAX_NORMAL_Z)))
}

/// 基于给定的冻结收益与完整试验登记计算 DSR。上游负责登记和采样证明的真实性。
pub fn deflated_sharpe_ratio(input: &DsrInput<'_>) -> Result<DsrResult, Error> {
    let selected = &input.selected;
    let observations = selected.observations.len();
    let declared_trials = input.history.map_or(0, |history| history.trials.len());
    if observations.saturating_add(declared_trials) > MAX_CELLS {
        return Err(error("RESEARCH_RESOURCE_BUDGET"));
    }
    let input_digest = bind_dsr(input)?;
    let mut result = DsrResult {
        version: DSR_VERSION,
        input_digest,
        selected_trial_id: selected.trial_id.to_owned(),
        return_source_digest: selected.source_digest.to_owned(),
        convention_digest: selected.convention_digest.to_owned(),
        sampling_evidence_digest: match selected.sampling {
            DsrSampling::Unavailable => None,
            DsrSampling::NonOverlapping { evidence_digest } => Some(evidence_digest.to_owned()),
        },
        search_evidence_digest: input.history.and_then(|history| match history.coverage {
            DsrTrialCoverage::Unavailable => None,
            DsrTrialCoverage::Incomplete { evidence_digest }
            | DsrTrialCoverage::Complete { evidence_digest } => Some(evidence_digest.to_owned()),
        }),
        effective_trials_evidence_digest: input.history.and_then(|history| {
            history
                .effective_trials
                .map(|value| value.evidence_digest.to_owned())
        }),
        status: DsrStatus::SamplingUnavailable,
        observations,
        declared_trials,
        effective_trials: input
            .history
            .and_then(|history| history.effective_trials.map(|value| value.count.clone())),
        selected_sharpe: None,
        skewness: None,
        kurtosis: None,
        trial_sharpe_variance: None,
        expected_maximum_sharpe: None,
        probability: None,
        normal_tail_bounded: false,
    };
    if selected
        .observations
        .windows(2)
        .any(|pair| pair[0].end_ns > pair[1].start_ns)
    {
        result.status = DsrStatus::OverlappingReturns;
        return Ok(result);
    }
    if selected.sampling == DsrSampling::Unavailable {
        return Ok(result);
    }
    if observations < 4 {
        result.status = DsrStatus::InsufficientReturnObservations;
        return Ok(result);
    }
    let values: Vec<_> = selected
        .observations
        .iter()
        .map(|row| row.excess_return.clone())
        .collect();
    let Some((sharpe, skewness, kurtosis)) = return_moments(&values)? else {
        result.status = DsrStatus::ZeroReturnVariance;
        return Ok(result);
    };
    let published_sharpe = publish(&sharpe)?;
    result.selected_sharpe = Some(published_sharpe.clone());
    result.skewness = Some(publish(&skewness)?);
    result.kurtosis = Some(publish(&kurtosis)?);
    let Some(history) = input.history else {
        result.status = DsrStatus::TrialHistoryUnavailable;
        return Ok(result);
    };
    result.status = match history.coverage {
        DsrTrialCoverage::Unavailable => DsrStatus::TrialHistoryUnavailable,
        DsrTrialCoverage::Incomplete { .. } => DsrStatus::TrialHistoryIncomplete,
        DsrTrialCoverage::Complete { .. } => DsrStatus::Valid,
    };
    if result.status != DsrStatus::Valid {
        return Ok(result);
    }
    let Some(effective_trials) = history.effective_trials else {
        result.status = DsrStatus::EffectiveTrialsUnavailable;
        return Ok(result);
    };
    if effective_trials.count < Decimal::from(2u8) {
        result.status = DsrStatus::InsufficientIndependentTrials;
        return Ok(result);
    }
    let chosen_trial = history
        .trials
        .iter()
        .find(|trial| trial.trial_id == selected.trial_id)
        .ok_or_else(dsr_binding_failure)?;
    if publish(&chosen_trial.period_sharpe)? != published_sharpe {
        return Err(dsr_binding_failure());
    }

    // 顺序固定，避免 38 位中间舍入随调用方登记顺序变化。
    let mut trials: Vec<_> = history.trials.iter().collect();
    trials.sort_unstable_by_key(|trial| trial.trial_id);
    let mut trial_sharpes: Vec<_> = trials
        .iter()
        .map(|trial| trial.period_sharpe.clone())
        .collect();
    let ctx = context();
    center(&ctx, &mut trial_sharpes)?;
    let variance = divide(
        &dot(&ctx, &trial_sharpes, &trial_sharpes),
        &decimal_count(declared_trials - 1),
    )?;
    result.trial_sharpe_variance = Some(publish(&variance)?);
    if variance.is_zero() {
        result.status = DsrStatus::ZeroTrialVariance;
        return Ok(result);
    }
    let maximum_sharpe = expected_maximum_sharpe(&variance, &effective_trials.count)?;
    result.expected_maximum_sharpe = Some(publish(&maximum_sharpe)?);
    let Some((probability, bounded)) =
        dsr_probability(&sharpe, &maximum_sharpe, &skewness, &kurtosis, observations)?
    else {
        result.status = DsrStatus::DegenerateSharpeVariance;
        return Ok(result);
    };
    result.probability = Some(probability);
    result.normal_tail_bounded = bounded;
    Ok(result)
}

#[cfg(test)]
#[path = "tests/inference.rs"]
mod tests;
