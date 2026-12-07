use super::{
    CoverageSummary, Error, EvaluationInput, MissingCounts, SeriesStatistics, StatisticRow,
    effects, math, summary,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecayStatistics {
    pub rows: Vec<StatisticRow>,
    pub ic: SeriesStatistics,
    pub rank_ic: SeriesStatistics,
    pub coverage: CoverageSummary,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecayPoint {
    pub target_index: usize,
    pub holding_periods: usize,
    pub own_support: DecayStatistics,
    pub common_support: DecayStatistics,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IcDecayReport {
    pub factor_index: usize,
    pub points: Vec<DecayPoint>,
}

pub(super) struct DecayTarget<'a> {
    pub index: usize,
    pub holding_periods: usize,
    pub horizon_rows: Option<&'a [bool]>,
}

pub(super) fn evaluate_decay(
    input: EvaluationInput<'_>,
    selection: Option<&[Vec<bool>]>,
    targets: &[DecayTarget<'_>],
) -> Result<Vec<IcDecayReport>, Error> {
    let axis = input.axis;
    let mut reports = Vec::with_capacity(input.factors.len());
    for (factor_index, factor) in input.factors.iter().enumerate() {
        let mut points = Vec::with_capacity(targets.len());
        for target in targets {
            let target_values = input.targets[target.index].0.values;
            let mut own = Vec::with_capacity(axis.timestamps.len() - axis.warmup);
            let mut common = Vec::with_capacity(own.capacity());
            for date in axis.warmup..axis.timestamps.len() {
                let mut own_pairs = Vec::new();
                let mut common_pairs = Vec::new();
                let mut own_missing = MissingCounts::default();
                let mut common_missing = MissingCounts::default();
                for (instrument, (x, y)) in factor.0.values.iter().zip(target_values).enumerate() {
                    if selection.is_some_and(|mask| !mask[date][instrument]) {
                        continue;
                    }
                    let first = x[date].as_ref();
                    let second = target
                        .horizon_rows
                        .is_none_or(|rows| rows[date])
                        .then_some(y[date].as_ref())
                        .flatten();
                    let jointly_observed = targets.iter().all(|other| {
                        other.horizon_rows.is_none_or(|rows| rows[date])
                            && input.targets[other.index].0.values[instrument][date].is_some()
                    });
                    collect_pair(&mut own_pairs, &mut own_missing, first, second);
                    collect_pair(
                        &mut common_pairs,
                        &mut common_missing,
                        first,
                        jointly_observed.then_some(second).flatten(),
                    );
                }
                own.push(math::row(
                    own_pairs,
                    own_missing,
                    input.minimum_observations,
                )?);
                common.push(math::row(
                    common_pairs,
                    common_missing,
                    input.minimum_observations,
                )?);
            }
            points.push(DecayPoint {
                target_index: target.index,
                holding_periods: target.holding_periods,
                own_support: summarize(own)?,
                common_support: summarize(common)?,
            });
        }
        reports.push(IcDecayReport {
            factor_index,
            points,
        });
    }
    Ok(reports)
}

fn collect_pair<'a>(
    pairs: &mut Vec<(&'a super::Decimal, &'a super::Decimal)>,
    missing: &mut MissingCounts,
    first: Option<&'a super::Decimal>,
    second: Option<&'a super::Decimal>,
) {
    match (first, second) {
        (Some(first), Some(second)) => pairs.push((first, second)),
        (None, Some(_)) => missing.missing_factor_only += 1,
        (Some(_), None) => missing.missing_target_only += 1,
        (None, None) => missing.missing_both += 1,
    }
}

fn summarize(rows: Vec<StatisticRow>) -> Result<DecayStatistics, Error> {
    let (ic, rank_ic) = effects(&rows)?;
    let coverage = summary::coverage(&rows)?;
    Ok(DecayStatistics {
        rows,
        ic,
        rank_ic,
        coverage,
    })
}
