use super::super::{Decimal, Result, div, sqrt};
use super::window::Aggregates;

pub(super) fn output(period: usize, state: &Aggregates) -> Result<Decimal> {
    // Form the variance numerator exactly before division, including large common offsets.
    let n = Decimal::from(period as u64);
    let numerator = &n * &state.sum_squares - &state.sum * &state.sum;
    sqrt(&div(&numerator, &(&n * &n))?)
}
