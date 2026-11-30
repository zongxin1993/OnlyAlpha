use super::super::{Decimal, Error, Result, mul};
use bigdecimal::Zero;

pub(in crate::algebra) fn evaluate(values: &[&Decimal]) -> Result<Decimal> {
    if values.iter().any(|v| v.is_zero()) {
        return Ok(Decimal::zero());
    }
    let product = values.iter().fold(Decimal::from(1), |acc, v| mul(&acc, v));
    // A long product may have a huge exponent despite its bounded coefficient.
    let (_, scale) = product.as_bigint_and_exponent();
    match product.digits() as i64 - scale {
        17.. => Err(Error::NumericFailure),
        ..=-13 => Ok(Decimal::zero()),
        _ => Ok(product),
    }
}
