//! 冻结证券池上的分层收益、信号持续性和成员换手。
use super::{
    Cell, Decimal, Error, SeriesRef, SeriesStatistics, error,
    math::{average_ranks, center, context, divide, pearson, publish, summarize},
};
use bigdecimal::{Context, Zero};
use onlyalpha_operators::algebra::{MAX_CELLS, MAX_WINDOW_WORK};
use std::cmp::Ordering;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiagnosticStatus {
    Valid,
    InsufficientMembers,
    EmptyGroup,
    NoObservedReturns,
    MissingWeightedReturns,
    ZeroGrossExposure,
    ReturnUnavailable,
    IncompleteSpread,
    NoCommonPeriods,
    InsufficientCommonMembers,
    ZeroRankVariance,
    GridUnavailable,
    NoPrehistory,
    PriorObservationMissing,
    CurrentGroupEmpty,
    PriorGroupEmpty,
    InsufficientTopKMembers,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiagnosticValue {
    pub value: Cell,
    pub status: DiagnosticStatus,
}

impl DiagnosticValue {
    fn valid(value: Decimal) -> Self {
        Self {
            value: Some(value),
            status: DiagnosticStatus::Valid,
        }
    }

    fn unavailable(status: DiagnosticStatus) -> Self {
        Self {
            value: None,
            status,
        }
    }
}

/// 成员集合按观测期锁定，与将来能否取得收益无关。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MembershipTurnover {
    pub current_count: usize,
    pub previous_count: Option<usize>,
    pub entrants: Option<usize>,
    pub exits: Option<usize>,
    pub turnover: DiagnosticValue,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TopKTurnover {
    pub k: usize,
    /// 穿过选取边界的同分组规模。边界未拆开同分组时为零。
    pub current_boundary_tie_count: usize,
    pub previous_boundary_tie_count: Option<usize>,
    pub members: MembershipTurnover,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FactorDiagnosticsRow {
    pub member_count: usize,
    pub tied_member_count: usize,
    /// 按从低分到高分的层号顺序排列。
    pub quantile_member_counts: Vec<usize>,
    /// 冻结完整时间轴上的索引，包含预热行的偏移。
    pub prior_observation_index: Option<usize>,
    pub previous_member_count: Option<usize>,
    pub common_rank_count: Option<usize>,
    pub rank_autocorrelation: DiagnosticValue,
    pub quantile_turnover: Vec<MembershipTurnover>,
    pub top_k_turnover: Vec<TopKTurnover>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FactorDiagnostics {
    /// 与预热结束后的观测轴逐期对齐。
    pub rows: Vec<FactorDiagnosticsRow>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuantileReturn {
    pub member_count: usize,
    pub observed_returns: usize,
    pub mean_return: DiagnosticValue,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FactorWeightPolicy {
    DemeanedGrossOne,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WeightedReturn {
    pub member_count: usize,
    pub nonzero_weight_count: usize,
    pub missing_weight_count: usize,
    /// 缺测的绝对权重和，以归一化后的总敞口为分母。
    pub missing_weight_exposure: Cell,
    pub portfolio_return: DiagnosticValue,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReturnDiagnosticsRow {
    pub quantiles: Vec<QuantileReturn>,
    pub spread: DiagnosticValue,
    pub weighted: WeightedReturn,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuantileMonotonicity {
    pub common_periods: usize,
    pub mean_returns: Vec<Cell>,
    pub spearman: DiagnosticValue,
    pub adjacent_increases: usize,
    pub adjacent_decreases: usize,
    pub adjacent_ties: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReturnDiagnostics {
    /// 与预热结束后的观测轴逐期对齐。
    pub rows: Vec<ReturnDiagnosticsRow>,
    pub weight_policy: FactorWeightPolicy,
    pub quantile_statistics: Vec<SeriesStatistics>,
    pub spread_statistics: SeriesStatistics,
    pub weighted_statistics: SeriesStatistics,
    pub monotonicity: QuantileMonotonicity,
}

#[derive(Clone, Copy)]
pub(super) enum PriorObservation {
    GridUnavailable,
    NoPrehistory,
    Missing,
    Present(usize),
}

pub(super) struct DiagnosticsTarget<'a> {
    pub values: &'a [Vec<Cell>],
    pub available: Option<&'a [bool]>,
}

struct Member {
    instrument: usize,
    twice_rank: usize,
    quantile: usize,
    top_order: usize,
}

struct Formation {
    members: Vec<Member>,
    quantile_counts: Vec<usize>,
    top_k_boundary_ties: Vec<usize>,
    tied_member_count: usize,
    centered_scores: Vec<Decimal>,
    gross: Decimal,
}

fn form(
    ctx: &Context,
    factor: SeriesRef<'_>,
    t: usize,
    eligibility: Option<&[bool]>,
    quantiles: usize,
    top_k: &[usize],
    weight_minimum: Option<usize>,
) -> Result<Formation, Error> {
    let scores: Vec<_> = factor
        .values
        .iter()
        .enumerate()
        .filter(|&(instrument, _)| eligibility.is_none_or(|row| row[instrument]))
        .filter_map(|(instrument, column)| column[t].as_ref().map(|value| (instrument, value)))
        .collect();
    // 面板标的轴已按规范身份升序校验，降序分数内以此顺序截取 Top-K。
    let mut order: Vec<_> = (0..scores.len()).collect();
    order.sort_unstable_by(|&left, &right| {
        scores[right].1.cmp(scores[left].1).then(left.cmp(&right))
    });
    let mut members: Vec<_> = scores
        .iter()
        .map(|&(instrument, _)| Member {
            instrument,
            twice_rank: 0,
            quantile: 0,
            top_order: 0,
        })
        .collect();
    let mut quantile_counts = vec![0; quantiles];
    let mut top_k_boundary_ties = vec![0; top_k.len()];
    let mut tied_member_count = 0;
    let mut start = 0;
    while start < scores.len() {
        let mut end = start + 1;
        while end < scores.len() && scores[order[end]].1 == scores[order[start]].1 {
            end += 1;
        }
        // 降序块 [start, end) 对应的升序秩为 [n−end+1, n−start]。
        let twice_rank = 2 * scores.len() - end - start + 1;
        let quantile =
            (quantiles as u64 * twice_rank as u64).div_ceil(2 * scores.len() as u64) as usize - 1;
        quantile_counts[quantile] += end - start;
        if end - start > 1 {
            tied_member_count += end - start;
            let first = top_k.partition_point(|&k| k <= start);
            let after_last = top_k.partition_point(|&k| k < end);
            top_k_boundary_ties[first..after_last].fill(end - start);
        }
        for (offset, &index) in order[start..end].iter().enumerate() {
            members[index].twice_rank = twice_rank;
            members[index].quantile = quantile;
            members[index].top_order = start + offset;
        }
        start = end;
    }

    let mut centered_scores = Vec::new();
    if weight_minimum.is_some_and(|minimum| scores.len() >= minimum) {
        centered_scores.extend(scores.into_iter().map(|(_, value)| value.clone()));
        center(ctx, &mut centered_scores)?;
    }
    let gross = centered_scores.iter().fold(Decimal::zero(), |sum, value| {
        ctx.add_refs(&sum, &value.abs())
    });
    Ok(Formation {
        members,
        quantile_counts,
        top_k_boundary_ties,
        tied_member_count,
        centered_scores,
        gross,
    })
}

fn turnover(
    current: usize,
    previous: Option<usize>,
    common: usize,
    unavailable: Option<DiagnosticStatus>,
) -> Result<MembershipTurnover, Error> {
    use DiagnosticStatus::*;

    let entrants = previous.map(|_| current - common);
    let exits = previous.map(|size| size - common);
    let value = match (unavailable, entrants, previous) {
        (Some(status), _, _) => DiagnosticValue::unavailable(status),
        (_, _, _) if current == 0 => DiagnosticValue::unavailable(CurrentGroupEmpty),
        (_, _, Some(0)) => DiagnosticValue::unavailable(PriorGroupEmpty),
        (_, Some(entrants), _) => {
            let rate = divide(
                &Decimal::from(entrants as u64),
                &Decimal::from(current as u64),
            )?;
            DiagnosticValue::valid(publish(&rate)?)
        }
        _ => DiagnosticValue::unavailable(PriorObservationMissing),
    };
    Ok(MembershipTurnover {
        current_count: current,
        previous_count: previous,
        entrants,
        exits,
        turnover: value,
    })
}

fn factor_row(
    ctx: &Context,
    formation: &Formation,
    prior: Option<(usize, &Formation)>,
    prior_status: Option<DiagnosticStatus>,
    top_k: &[usize],
    minimum: usize,
) -> Result<FactorDiagnosticsRow, Error> {
    use DiagnosticStatus::*;

    let mut quantile_common = vec![0; formation.quantile_counts.len()];
    let mut top_k_common = vec![0; top_k.len()];
    let mut current_ranks = Vec::new();
    let mut previous_ranks = Vec::new();
    if let Some((_, previous)) = prior {
        let mut earlier = previous.members.iter().peekable();
        for current in &formation.members {
            while earlier
                .peek()
                .is_some_and(|other| other.instrument < current.instrument)
            {
                earlier.next();
            }
            if let Some(matching) = earlier.next_if(|other| other.instrument == current.instrument)
            {
                current_ranks.push(Decimal::from(current.twice_rank as u64));
                previous_ranks.push(Decimal::from(matching.twice_rank as u64));
                if current.quantile == matching.quantile {
                    quantile_common[current.quantile] += 1;
                }
                // 从首个同时纳入该标的的 K 开始，后续更大的 K 均保留它。
                let position = current.top_order.max(matching.top_order);
                let first = top_k.partition_point(|&k| k <= position);
                if let Some(count) = top_k_common.get_mut(first) {
                    *count += 1;
                }
            }
        }
    }
    let common_count = current_ranks.len();
    let rank_autocorrelation = if let Some(status) = prior_status {
        DiagnosticValue::unavailable(status)
    } else if common_count < minimum {
        DiagnosticValue::unavailable(InsufficientCommonMembers)
    } else if current_ranks.iter().all(|rank| *rank == current_ranks[0])
        || previous_ranks.iter().all(|rank| *rank == previous_ranks[0])
    {
        DiagnosticValue::unavailable(ZeroRankVariance)
    } else {
        // 两期都使用二倍平均秩，Pearson 对相同的正尺度变化不敏感。
        DiagnosticValue::valid(pearson(ctx, current_ranks, previous_ranks)?)
    };

    let current_count = formation.members.len();
    let layer_count = formation.quantile_counts.len();
    let previous = prior.map(|(_, formation)| formation);
    let quantile_status = prior_status.or_else(|| {
        ((current_count != 0 && current_count < layer_count)
            || previous.is_some_and(|previous| {
                !previous.members.is_empty() && previous.members.len() < layer_count
            }))
        .then_some(InsufficientMembers)
    });
    let quantile_turnover = formation
        .quantile_counts
        .iter()
        .zip(quantile_common)
        .enumerate()
        .map(|(index, (&current, common))| {
            turnover(
                current,
                previous.map(|f| f.quantile_counts[index]),
                common,
                quantile_status,
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
    let mut common = 0;
    let top_k_turnover = top_k
        .iter()
        .zip(top_k_common)
        .enumerate()
        .map(|(index, (&k, newly_common))| {
            common += newly_common;
            let previous_count = previous.map(|f| f.members.len().min(k));
            let status = prior_status.or_else(|| {
                (current_count < k || previous_count.is_some_and(|count| count < k))
                    .then_some(InsufficientTopKMembers)
            });
            Ok(TopKTurnover {
                k,
                current_boundary_tie_count: formation.top_k_boundary_ties[index],
                previous_boundary_tie_count: previous.map(|f| f.top_k_boundary_ties[index]),
                members: turnover(current_count.min(k), previous_count, common, status)?,
            })
        })
        .collect::<Result<Vec<_>, Error>>()?;
    Ok(FactorDiagnosticsRow {
        member_count: current_count,
        tied_member_count: formation.tied_member_count,
        quantile_member_counts: formation.quantile_counts.clone(),
        prior_observation_index: prior.map(|(index, _)| index),
        previous_member_count: previous.map(|formation| formation.members.len()),
        common_rank_count: prior.map(|_| common_count),
        rank_autocorrelation,
        quantile_turnover,
        top_k_turnover,
    })
}

fn return_row(
    ctx: &Context,
    formation: &Formation,
    t: usize,
    target: &DiagnosticsTarget<'_>,
) -> Result<ReturnDiagnosticsRow, Error> {
    use DiagnosticStatus::*;

    let available = target.available.is_none_or(|rows| rows[t]);
    let mut sums = vec![Decimal::zero(); formation.quantile_counts.len()];
    let mut observed = vec![0; formation.quantile_counts.len()];
    let mut weighted = WeightedReturn {
        member_count: formation.members.len(),
        nonzero_weight_count: 0,
        missing_weight_count: 0,
        missing_weight_exposure: None,
        portfolio_return: DiagnosticValue::unavailable(InsufficientMembers),
    };
    let mut missing_gross = Decimal::zero();
    let mut weighted_sum = Decimal::zero();
    for (index, member) in formation.members.iter().enumerate() {
        let value = if available {
            target.values[member.instrument][t].as_ref()
        } else {
            None
        };
        if let Some(value) = value {
            observed[member.quantile] += 1;
            sums[member.quantile] = ctx.add_refs(&sums[member.quantile], value);
        }
        if let Some(score) = formation
            .centered_scores
            .get(index)
            .filter(|score| !score.is_zero())
        {
            weighted.nonzero_weight_count += 1;
            if let Some(value) = value {
                weighted_sum = ctx.add_refs(&weighted_sum, &ctx.multiply(score, value));
            } else {
                weighted.missing_weight_count += 1;
                missing_gross = ctx.add_refs(&missing_gross, &score.abs());
            }
        }
    }
    if !formation.centered_scores.is_empty() {
        weighted.portfolio_return = if formation.gross.is_zero() {
            DiagnosticValue::unavailable(ZeroGrossExposure)
        } else {
            weighted.missing_weight_exposure =
                Some(publish(&divide(&missing_gross, &formation.gross)?)?);
            if !available {
                DiagnosticValue::unavailable(ReturnUnavailable)
            } else if weighted.missing_weight_count != 0 {
                DiagnosticValue::unavailable(MissingWeightedReturns)
            } else {
                DiagnosticValue::valid(publish(&divide(&weighted_sum, &formation.gross)?)?)
            }
        };
    }

    let enough_members = formation.members.len() >= formation.quantile_counts.len();
    let mut means = Vec::with_capacity(formation.quantile_counts.len());
    let quantiles = formation
        .quantile_counts
        .iter()
        .zip(observed)
        .zip(sums)
        .map(|((&member_count, observed_returns), sum)| {
            let status = if !enough_members {
                InsufficientMembers
            } else if member_count == 0 {
                EmptyGroup
            } else if !available {
                ReturnUnavailable
            } else if observed_returns == 0 {
                NoObservedReturns
            } else {
                Valid
            };
            let mean = if status == Valid {
                Some(divide(&sum, &Decimal::from(observed_returns as u64))?)
            } else {
                None
            };
            let mean_return = match &mean {
                Some(value) => DiagnosticValue::valid(publish(value)?),
                None => DiagnosticValue::unavailable(status),
            };
            means.push(mean);
            Ok(QuantileReturn {
                member_count,
                observed_returns,
                mean_return,
            })
        })
        .collect::<Result<Vec<_>, Error>>()?;
    let spread = if let (Some(low), Some(high)) = (&means[0], &means[means.len() - 1]) {
        DiagnosticValue::valid(publish(&ctx.round_decimal(high - low))?)
    } else {
        DiagnosticValue::unavailable(if available {
            IncompleteSpread
        } else {
            ReturnUnavailable
        })
    };
    Ok(ReturnDiagnosticsRow {
        quantiles,
        spread,
        weighted,
    })
}

fn monotonicity(
    ctx: &Context,
    rows: &[ReturnDiagnosticsRow],
    quantiles: usize,
) -> Result<QuantileMonotonicity, Error> {
    use DiagnosticStatus::*;

    let mut sums = vec![Decimal::zero(); quantiles];
    let mut common_periods = 0;
    for row in rows
        .iter()
        .filter(|row| row.quantiles.iter().all(|q| q.mean_return.value.is_some()))
    {
        common_periods += 1;
        for (sum, quantile) in sums.iter_mut().zip(&row.quantiles) {
            let value = quantile
                .mean_return
                .value
                .as_ref()
                .expect("已校验分层均值齐备");
            *sum = ctx.add_refs(&*sum, value);
        }
    }
    let mut result = QuantileMonotonicity {
        common_periods,
        mean_returns: vec![None; quantiles],
        spearman: DiagnosticValue::unavailable(NoCommonPeriods),
        adjacent_increases: 0,
        adjacent_decreases: 0,
        adjacent_ties: 0,
    };
    if common_periods == 0 {
        return Ok(result);
    }
    let n = Decimal::from(common_periods as u64);
    let means = sums
        .iter()
        .map(|sum| divide(sum, &n))
        .collect::<Result<Vec<_>, _>>()?;
    for pair in means.windows(2) {
        match pair[1].cmp(&pair[0]) {
            Ordering::Greater => result.adjacent_increases += 1,
            Ordering::Less => result.adjacent_decreases += 1,
            Ordering::Equal => result.adjacent_ties += 1,
        }
    }
    result.spearman = if result.adjacent_ties == quantiles - 1 {
        DiagnosticValue::unavailable(ZeroRankVariance)
    } else {
        let order = (1..=quantiles).map(|i| Decimal::from(i as u64)).collect();
        let ranks = average_ranks(&means.iter().collect::<Vec<_>>());
        DiagnosticValue::valid(pearson(ctx, order, ranks)?)
    };
    result.mean_returns = means
        .iter()
        .map(|value| publish(value).map(Some))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(result)
}

fn target_report(
    ctx: &Context,
    formations: &[Formation],
    warmup: usize,
    quantiles: usize,
    target: &DiagnosticsTarget<'_>,
) -> Result<ReturnDiagnostics, Error> {
    let rows = formations
        .iter()
        .enumerate()
        .map(|(index, formation)| return_row(ctx, formation, warmup + index, target))
        .collect::<Result<Vec<_>, _>>()?;
    let quantile_statistics = (0..quantiles)
        .map(|index| {
            summarize(
                rows.iter()
                    .map(|row| row.quantiles[index].mean_return.value.clone()),
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
    let spread_statistics = summarize(rows.iter().map(|row| row.spread.value.clone()))?;
    let weighted_statistics = summarize(
        rows.iter()
            .map(|row| row.weighted.portfolio_return.value.clone()),
    )?;
    let monotonicity = monotonicity(ctx, &rows, quantiles)?;
    Ok(ReturnDiagnostics {
        rows,
        weight_policy: FactorWeightPolicy::DemeanedGrossOne,
        quantile_statistics,
        spread_statistics,
        weighted_statistics,
        monotonicity,
    })
}

pub(super) struct DiagnosticCost {
    pub result_slots: usize,
    pub working_slots: usize,
    pub work: usize,
}

pub(super) fn diagnostic_cost(
    instruments: usize,
    periods: usize,
    quantiles: usize,
    top_k_count: usize,
    target_count: usize,
) -> DiagnosticCost {
    let factor_slots = 7usize
        .saturating_add(8usize.saturating_mul(quantiles))
        .saturating_add(10usize.saturating_mul(top_k_count));
    let target_slots = 14usize.saturating_add(4usize.saturating_mul(quantiles));
    let target_summary_slots = 17usize
        .saturating_mul(quantiles.saturating_add(2))
        .saturating_add(6);
    let result_slots = periods
        .saturating_mul(factor_slots.saturating_add(target_slots.saturating_mul(target_count)))
        .saturating_add(target_summary_slots.saturating_mul(target_count));
    let working_slots = periods.saturating_mul(instruments).saturating_mul(5);
    let sort_steps = usize::BITS - instruments.leading_zeros();
    let work = periods.saturating_mul(instruments).saturating_mul(
        (sort_steps as usize)
            .saturating_add(top_k_count)
            .saturating_add(4)
            .saturating_add(3usize.saturating_mul(target_count)),
    );
    DiagnosticCost {
        result_slots,
        working_slots,
        work,
    }
}

pub(super) fn evaluate_diagnostics(
    factor: SeriesRef<'_>,
    selection: Option<&[Vec<bool>]>,
    quantiles: usize,
    top_k: &[usize],
    minimum_observations: usize,
    predecessors: &[PriorObservation],
    targets: &[DiagnosticsTarget<'_>],
) -> Result<(FactorDiagnostics, Vec<ReturnDiagnostics>), Error> {
    use DiagnosticStatus::*;

    let warmup = factor.axis.warmup;
    let periods = factor.axis.timestamps.len().saturating_sub(warmup);
    let instruments = factor.axis.instruments.len();
    if periods == 0
        || instruments == 0
        || predecessors.len() != factor.axis.timestamps.len()
        || quantiles < 2
        || minimum_observations < 2
        || top_k.first() == Some(&0)
        || top_k.windows(2).any(|pair| pair[0] >= pair[1])
    {
        return Err(error("RESEARCH_PLAN_INVALID"));
    }
    let cost = diagnostic_cost(instruments, periods, quantiles, top_k.len(), targets.len());
    if cost.result_slots.saturating_add(cost.working_slots) > MAX_CELLS
        || cost.work > MAX_WINDOW_WORK
    {
        return Err(error("RESEARCH_RESOURCE_BUDGET"));
    }
    let ctx = context();
    let formations = (warmup..factor.axis.timestamps.len())
        .map(|t| {
            form(
                &ctx,
                factor,
                t,
                selection.map(|selection| selection[t].as_slice()),
                quantiles,
                top_k,
                (!targets.is_empty()).then_some(minimum_observations),
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
    let rows = formations
        .iter()
        .enumerate()
        .map(|(index, formation)| {
            let (prior, status) = match predecessors[warmup + index] {
                PriorObservation::GridUnavailable => (None, Some(GridUnavailable)),
                PriorObservation::NoPrehistory => (None, Some(NoPrehistory)),
                PriorObservation::Missing => (None, Some(PriorObservationMissing)),
                PriorObservation::Present(prior) if prior < warmup => (None, Some(NoPrehistory)),
                PriorObservation::Present(prior) if prior < warmup + index => {
                    (Some((prior, &formations[prior - warmup])), None)
                }
                PriorObservation::Present(_) => return Err(error("RESEARCH_STATISTICS_GRID")),
            };
            factor_row(&ctx, formation, prior, status, top_k, minimum_observations)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let targets = targets
        .iter()
        .map(|target| target_report(&ctx, &formations, warmup, quantiles, target))
        .collect::<Result<Vec<_>, _>>()?;
    Ok((FactorDiagnostics { rows }, targets))
}

#[cfg(test)]
#[path = "tests/diagnostics.rs"]
mod tests;
