use bigdecimal::{RoundingMode, Zero};
use std::num::NonZeroU64;

use super::super::{Decimal, Error, Result, div, round};

fn internal(value: Decimal) -> Decimal {
    value
        .with_scale_round(64, RoundingMode::HalfEven)
        .normalized()
}

pub(super) fn dec(coefficient: i64, scale: i64) -> Decimal {
    Decimal::new(coefficient.into(), scale)
}

pub(super) fn exp_negative(input: &Decimal) -> Decimal {
    // The Gaussian exponent is nonpositive. Reduce to |x| <= 1/8 before the
    // Taylor series, then square back. The omitted term is below 1e-69.
    let mut reduced = input.clone();
    let mut squarings = 0;
    while reduced < dec(-125, 3) {
        reduced = internal(reduced * dec(5, 1));
        squarings += 1;
    }
    let mut result = Decimal::from(1);
    let mut term = result.clone();
    for index in 1..=40 {
        term = internal((term * &reduced) / Decimal::from(index));
        if term.is_zero() {
            break;
        }
        result += &term;
    }
    for _ in 0..squarings {
        result = (&result * &result)
            .with_precision_round(
                NonZeroU64::new(64).expect("positive precision"),
                RoundingMode::HalfEven,
            )
            .normalized();
    }
    result
}

fn atan_series(value: &Decimal) -> Decimal {
    // The operand is within [-1/2, 1/2]. The first omitted term bounds the error.
    let square = internal(value * value);
    let mut power = value.clone();
    let mut total = power.clone();
    for term in 1..=110 {
        power = internal(-power * &square);
        if power.is_zero() {
            break;
        }
        total += internal(&power / Decimal::from(2 * term + 1));
    }
    total
}

pub(super) fn angle_degrees(numerator: &Decimal, denominator: &Decimal) -> Result<Decimal> {
    // Keep 64 decimal places until converting radians to degrees. Moving a
    // large ratio into the reciprocal branch keeps the series well scaled.
    const RADIANS_TO_DEGREES: &str =
        "57.2957795130823208767981548141051703324054724665643215491602438612";
    if denominator.is_zero() {
        return Err(Error::NumericFailure);
    }
    if numerator.is_zero() {
        return Ok(Decimal::zero());
    }
    let negative = numerator.sign() != denominator.sign();
    let numerator = numerator.abs();
    let denominator = denominator.abs();
    let reciprocal = numerator > denominator;
    let (a, b) = if reciprocal {
        (&denominator, &numerator)
    } else {
        (&numerator, &denominator)
    };
    let conversion: Decimal = RADIANS_TO_DEGREES.parse().expect("known decimal");
    let degrees = if 2 * a <= *b {
        atan_series(&internal(a / b)) * &conversion
    } else {
        let reduced = internal((a - b) / (a + b));
        Decimal::from(45) + atan_series(&reduced) * &conversion
    };
    let degrees = if reciprocal {
        Decimal::from(90) - degrees
    } else {
        degrees
    };
    let result = round(if negative { -degrees } else { degrees });
    if result.is_zero() && !reciprocal {
        // Fixed-scale reduction may underflow before the q28 contract does.
        let first_term = round(div(&numerator, &denominator)? * conversion);
        return Ok(if negative { -first_term } else { first_term });
    }
    Ok(result)
}

#[cfg(test)]
#[path = "../tests/decimal_transcendentals.rs"]
mod tests;
