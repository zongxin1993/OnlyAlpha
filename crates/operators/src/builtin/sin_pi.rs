use std::num::NonZeroU64;

use bigdecimal::{RoundingMode, Zero};

use super::super::{Decimal, Error, Result, round};

/// Computes sin(pi*x) after exact reduction to the first quadrant.
pub(in crate::algebra) fn evaluate(input: &Decimal) -> Result<Decimal> {
    // Reducing turns before multiplying by pi keeps exact zeros and unit values
    // exact, even for inputs whose integral part is much larger than one.
    let remainder = input % Decimal::from(2);
    let mut sign = if remainder < 0 { -1 } else { 1 };
    let mut turns = remainder.abs();
    if turns >= 1 {
        turns -= 1;
        sign = -sign;
    }
    let half = Decimal::new(5.into(), 1);
    if turns > half {
        turns = 1 - turns;
    }
    if turns.is_zero() {
        return Ok(Decimal::zero());
    }
    if turns == half {
        return Ok(Decimal::from(sign));
    }

    // 80 significant digits preserve accuracy at tiny nonzero angles. The
    // alternating-series tail and all intermediate rounding together are
    // smaller than 1e-72 * turns over this reduced interval.
    let precision = NonZeroU64::new(80).expect("positive precision");
    let internal = |value: Decimal| value.with_precision_round(precision, RoundingMode::HalfEven);
    let pi: Decimal = "3.141592653589793238462643383279502884197169399375105820974944592307816406286208998628034825342117".parse().expect("known decimal");
    let radians = internal(&turns * pi);
    let square = internal(&radians * &radians);
    let cutoff = &turns * Decimal::new(1.into(), 74);
    let mut term = radians.clone();
    let mut total = radians;
    for index in 1..=42 {
        let divisor = Decimal::from((2 * index) * (2 * index + 1));
        term = internal((-term * &square) / divisor);
        if term.abs() < cutoff {
            break;
        }
        total = internal(total + &term);
    }

    let error = turns * Decimal::new(1.into(), 72);
    let lo = round(&total - &error);
    let hi = round(total + error);
    if lo != hi {
        return Err(Error::NumericFailure);
    }
    Ok(if sign < 0 { -lo } else { lo })
}
