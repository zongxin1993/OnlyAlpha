use num_bigint::{BigInt, Sign};
use num_integer::Integer;

use super::super::{Decimal, Error, Result, pow10};

/// Exact rational midpoint comparison proves precision-28 HALF_EVEN rounding.
pub(in crate::algebra) fn evaluate(v: &Decimal) -> Result<Decimal> {
    let (coefficient, scale) = v.as_bigint_and_exponent();
    if coefficient.sign() == Sign::Minus {
        return Err(Error::NumericFailure);
    }
    if coefficient == BigInt::ZERO {
        return Ok(Decimal::from(0));
    }
    let exponent = coefficient.to_str_radix(10).len() as i64 - 1 - scale;
    let target_scale = 27 - exponent.div_euclid(2);
    let power = 2 * target_scale - scale;
    let (a, b) = if power >= 0 {
        (coefficient * pow10(power as usize), BigInt::from(1))
    } else {
        (coefficient, pow10((-power) as usize))
    };
    let mut floor = (&a / &b).sqrt();
    let twice_plus_one = (&floor << 1) + 1;
    let midpoint = &b * &twice_plus_one * &twice_plus_one;
    let four_a = &a << 2;
    if four_a > midpoint || four_a == midpoint && floor.is_odd() {
        floor += 1;
    }
    Ok(Decimal::new(floor, target_scale))
}
