use bigdecimal::{RoundingMode, ToPrimitive};

use super::super::{Decimal, Error, Result, div};
use super::decimal_transcendentals::exp_negative;

pub(super) fn weights(period: usize, sigma: &Decimal, offset: &Decimal) -> Result<Vec<Decimal>> {
    let center = (Decimal::from((period - 1) as u64) * offset)
        .with_scale_round(0, RoundingMode::Floor)
        .to_i64()
        .ok_or(Error::InvalidParameters)?;
    let spread = div(&Decimal::from(period as u64), sigma)?;
    let denominator = Decimal::from(2) * &spread * &spread;
    let mut weights = Vec::with_capacity(period);
    let mut total = Decimal::from(0);
    for index in 0..period {
        let distance = Decimal::from(index as i64 - center);
        let weight = exp_negative(&div(&(-&distance * &distance), &denominator)?);
        total += &weight;
        weights.push(weight);
    }
    weights.iter_mut().try_for_each(|weight| {
        *weight = div(weight, &total)?;
        Ok(())
    })?;
    Ok(weights)
}

pub(super) fn output<'a>(
    weights: &[Decimal],
    values: impl Iterator<Item = &'a Decimal>,
) -> Decimal {
    weights
        .iter()
        .zip(values)
        .fold(Decimal::from(0), |total, (weight, value)| {
            total + weight * value
        })
}
