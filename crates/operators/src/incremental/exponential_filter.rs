use super::super::{Decimal, Result, add, div, mul, round, sub};

pub(super) fn advance(period: usize, previous: &Decimal, input: &Decimal) -> Result<Decimal> {
    if period == 1 {
        return Ok(round(input.clone()));
    }
    let gain = div(&Decimal::from(2), &Decimal::from((period + 1) as u64))?;
    Ok(add(previous, &mul(&sub(input, previous), &gain)))
}
