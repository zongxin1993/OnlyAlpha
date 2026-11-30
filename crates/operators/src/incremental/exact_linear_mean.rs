use super::super::{Decimal, Result, div};
use super::window::Aggregates;

pub(super) fn output(period: usize, state: &Aggregates) -> Result<Decimal> {
    let period = period as u64;
    div(
        &state.weighted_sum,
        &Decimal::from(period * (period + 1) / 2),
    )
}
