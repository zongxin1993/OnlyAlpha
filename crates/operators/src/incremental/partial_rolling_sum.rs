use super::super::Decimal;
use super::{exact_rolling_sum, window::Aggregates};

pub(super) fn output(state: &Aggregates) -> Decimal {
    exact_rolling_sum::output(state)
}
