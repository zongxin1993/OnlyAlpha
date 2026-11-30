use super::super::{Decimal, Result, add, div, mul};

pub(super) fn advance(period: usize, previous: &Decimal, input: &Decimal) -> Result<Decimal> {
    div(
        &add(&mul(previous, &Decimal::from((period - 1) as u64)), input),
        &Decimal::from(period as u64),
    )
}
