use super::super::{Decimal, round};
use super::window::Aggregates;

pub(super) fn output(state: &Aggregates) -> Decimal {
    round(state.sum.clone())
}
