use super::super::{Decimal, Result, div};
use super::window::Aggregates;

pub(super) fn output(period: usize, state: &Aggregates) -> Result<Decimal> {
    div(&state.sum, &Decimal::from(period as u64))
}
