use std::collections::BTreeMap;

use super::{
    Cell, CenteredMean, Decimal, Result, add, bound_recurrence_state, div, mul, q, rank_counts,
    round, sub,
};
use bigdecimal::Zero;

pub(super) mod abs;
pub(super) mod add;
pub(super) mod coalesce;
pub(super) mod cross_section_correlation;
pub(super) mod cross_section_demean;
pub(super) mod cross_section_percentile;
pub(super) mod cross_section_rank;
pub(super) mod cross_section_scale;
pub(super) mod cross_section_z_score;
pub(super) mod cum_product_if;
pub(super) mod cum_sum;
pub(super) mod decay_linear;
pub(super) mod delay;
pub(super) mod delta;
pub(super) mod divide;
pub(super) mod ema;
pub(super) mod group_demean;
pub(super) mod log;
pub(super) mod multiply;
pub(super) mod quantize_q12;
pub(super) mod require_valid;
pub(super) mod rma;
pub(super) mod rolling_arg_max;
pub(super) mod rolling_arg_min;
pub(super) mod rolling_correlation;
pub(super) mod rolling_covariance;
pub(super) mod rolling_max;
pub(super) mod rolling_max_age;
pub(super) mod rolling_mean;
pub(super) mod rolling_min;
pub(super) mod rolling_min_age;
pub(super) mod rolling_product;
pub(super) mod rolling_quantile;
pub(super) mod rolling_r_squared;
pub(super) mod rolling_residual;
pub(super) mod rolling_slope;
pub(super) mod rolling_std;
pub(super) mod rolling_sum;
pub(super) mod rolling_var;
pub(super) mod scale;
pub(super) mod sign;
pub(super) mod sin_pi;
pub(super) mod sma;
pub(super) mod square_root;
pub(super) mod subtract;
pub(super) mod ts_rank;
pub(super) mod where_value;

fn extremum_index(values: &[&Decimal], better: impl Fn(&Decimal, &Decimal) -> bool) -> usize {
    let mut first = 0;
    for index in 1..values.len() {
        if better(values[index], values[first]) {
            first = index;
        }
    }
    first
}

struct RegressionMoments {
    base: Decimal,
    sum_y: Decimal,
    sum_y_squared: Decimal,
    sum_ty: Decimal,
    sum_t_squared: Decimal,
    count: Decimal,
}

fn regression_moments(values: &[&Decimal], include_variance: bool) -> RegressionMoments {
    let n = values.len() as u64;
    let base = values[0];
    let mut sum_y = Decimal::zero();
    let mut sum_y_squared = Decimal::zero();
    let mut sum_ty = Decimal::zero();
    // Twice the centered time index keeps the normal equations exact and integral.
    for (i, &value) in values.iter().enumerate() {
        let y = value - base;
        let t = Decimal::from(2 * i as i64 - (n as i64 - 1));
        sum_ty += t * &y;
        if include_variance {
            sum_y_squared += &y * &y;
        }
        sum_y += y;
    }
    let sum_t_squared = Decimal::from(n * (n * n - 1) / 3);
    let count = Decimal::from(n);
    RegressionMoments {
        base: base.clone(),
        sum_y,
        sum_y_squared,
        sum_ty,
        sum_t_squared,
        count,
    }
}

fn rank_cohort(values: &[Cell], lower_is_better: bool) -> Result<Vec<Cell>> {
    let mut sorted: Vec<_> = values.iter().flatten().collect();
    sorted.sort();
    let mut scores = BTreeMap::new();
    for value in &sorted {
        if !scores.contains_key(*value) {
            let low = sorted.partition_point(|v| *v < *value);
            let high = sorted.partition_point(|v| *v <= *value);
            scores.insert(*value, rank_counts(sorted.len(), low, high - low)?);
        }
    }
    values
        .iter()
        .map(|value| {
            let Some(value) = value else {
                return Ok(None);
            };
            let r = scores.get(value).expect("eligible rank").clone();
            let result = if lower_is_better {
                sub(&Decimal::from(1), &r)
            } else {
                r
            };
            q(result).map(Some)
        })
        .collect()
}

fn eligible_mean(values: &[Cell]) -> Result<Option<(Vec<&Decimal>, CenteredMean)>> {
    let eligible: Vec<_> = values.iter().flatten().collect();
    if eligible.is_empty() {
        return Ok(None);
    }
    let mean = CenteredMean::new(&eligible)?;
    Ok(Some((eligible, mean)))
}

pub(super) fn weighted_recursive_mean(
    denominator: &usize,
    weight: &usize,
    prior: &mut Cell,
    x: &Decimal,
) -> Result<Cell> {
    let next = match prior {
        None => round(x.clone()),
        Some(prev) => {
            let num = add(
                &mul(prev, &Decimal::from((*denominator - *weight) as u64)),
                &mul(&Decimal::from(*weight as u64), x),
            );
            div(&num, &Decimal::from(*denominator as u64))?
        }
    };
    let out = q(next.clone())?;
    *prior = Some(bound_recurrence_state(next));
    Ok(Some(out))
}
