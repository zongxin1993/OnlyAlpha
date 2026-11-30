use super::super::{Decimal, Error, Result, add, mul, round, sub};

pub(in crate::algebra) fn evaluate(
    mut values: Vec<&Decimal>,
    quantile: &Decimal,
) -> Result<Decimal> {
    use bigdecimal::ToPrimitive;

    let position = quantile * Decimal::from((values.len() - 1) as u64);
    let index = position.to_usize().ok_or(Error::NumericFailure)?;
    let fraction = position - Decimal::from(index as u64);
    let (_, lower, above) = values.select_nth_unstable(index);
    if fraction.is_zero() {
        return Ok(round((**lower).clone()));
    }
    let upper = *above
        .iter()
        .min()
        .expect("fractional position has a successor");
    let offset = mul(&sub(upper, *lower), &fraction);
    Ok(add(*lower, &offset))
}
use bigdecimal::Zero;
