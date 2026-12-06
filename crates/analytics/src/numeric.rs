use crate::AnalyticsError;
use bigdecimal::{BigDecimal, RoundingMode, Zero};
use num_bigint::BigInt;
use onlyalpha_domain::numeric::{OnlyDecimal, only_divide_rounded, only_sqrt};
use std::num::NonZeroU64;

const OUTPUT_SCALE: i64 = 18;
pub(crate) const MAX_OBSERVATIONS: usize = 100_000;
const WORK_PRECISION: NonZeroU64 = NonZeroU64::new(28).unwrap();
const ADJUSTED_LIMIT: i64 = 96;
const MAX_AMOUNT_INTEGER_DIGITS: i64 = 28;
const MAX_AMOUNT_SCALE: i64 = 64;

pub(crate) fn bounded_input(value: &OnlyDecimal) -> Result<BigDecimal, AnalyticsError> {
    value
        .to_bounded_plain_string(WORK_PRECISION.get(), OUTPUT_SCALE)
        .and_then(|bounded| bounded.parse().ok())
        .ok_or(AnalyticsError::InvalidInput("decimal outside input range"))
}

pub(crate) fn bounded_amount(
    value: &OnlyDecimal,
    error: &'static str,
) -> Result<BigDecimal, AnalyticsError> {
    // Bound the expansion before parsing, then check the separate magnitude limit.
    value
        .to_bounded_plain_string(
            (MAX_AMOUNT_INTEGER_DIGITS + MAX_AMOUNT_SCALE) as u64,
            MAX_AMOUNT_SCALE,
        )
        .and_then(|value| value.parse().ok())
        .filter(|value| {
            adjusted_exponent(value).is_none_or(|exponent| exponent < MAX_AMOUNT_INTEGER_DIGITS)
        })
        .ok_or(AnalyticsError::InvalidInput(error))
}

pub(crate) fn adjusted_exponent(value: &BigDecimal) -> Option<i64> {
    if value.is_zero() {
        return None;
    }
    let (_, scale) = value.as_bigint_and_scale();
    Some(
        i64::try_from(value.digits())
            .unwrap_or(i64::MAX)
            .saturating_sub(1)
            .saturating_sub(scale),
    )
}

pub(crate) fn within_work_range(value: &BigDecimal) -> bool {
    adjusted_exponent(value)
        .is_none_or(|exponent| (-ADJUSTED_LIMIT..=ADJUSTED_LIMIT).contains(&exponent))
}

pub(crate) fn work(value: BigDecimal) -> Result<BigDecimal, AnalyticsError> {
    if within_work_range(&value) {
        Ok(value)
    } else {
        Err(AnalyticsError::Numeric(
            "intermediate decimal outside work range",
        ))
    }
}

pub(crate) fn compound(
    wealth: &BigDecimal,
    growth: BigDecimal,
) -> Result<BigDecimal, AnalyticsError> {
    let product = work(wealth * growth)?;
    work(
        product
            .with_precision_round(WORK_PRECISION, RoundingMode::HalfEven)
            .normalized(),
    )
}

pub(crate) fn domain(value: &BigDecimal) -> Result<OnlyDecimal, AnalyticsError> {
    value
        .to_string()
        .parse()
        .map_err(|_| AnalyticsError::Numeric("domain decimal conversion"))
}

fn rounded_quotient(
    numerator: &BigDecimal,
    denominator: &BigDecimal,
) -> Result<BigDecimal, AnalyticsError> {
    let value = only_divide_rounded(&domain(numerator)?, &domain(denominator)?)
        .map_err(|_| AnalyticsError::Numeric("decimal division"))?;
    value
        .to_string()
        .parse()
        .map_err(|_| AnalyticsError::Numeric("decimal conversion"))
}

pub(crate) fn divide(
    numerator: &BigDecimal,
    denominator: &BigDecimal,
) -> Result<BigDecimal, AnalyticsError> {
    work(rounded_quotient(numerator, denominator)?)
}

/// Publish ratios of bounded amounts directly, including tiny values that
/// round to zero without being used as an intermediate in another calculation.
pub(crate) fn output_ratio(
    numerator: &BigDecimal,
    denominator: &BigDecimal,
) -> Result<OnlyDecimal, AnalyticsError> {
    output(rounded_quotient(numerator, denominator)?)
}

/// `None` indicates only that the rounded result is outside the output bound.
pub(crate) fn checked_output_ratio(
    numerator: &BigDecimal,
    denominator: &BigDecimal,
) -> Result<Option<OnlyDecimal>, AnalyticsError> {
    checked_output(rounded_quotient(numerator, denominator)?)
}

pub(crate) fn sqrt(value: &BigDecimal) -> Result<BigDecimal, AnalyticsError> {
    let value =
        only_sqrt(&domain(value)?).map_err(|_| AnalyticsError::Numeric("decimal square root"))?;
    work(
        value
            .to_string()
            .parse()
            .map_err(|_| AnalyticsError::Numeric("decimal conversion"))?,
    )
}

/// Round an exact Account quotient once to eight decimal places.
fn equity_ratio(
    numerator: &BigDecimal,
    denominator: &BigDecimal,
) -> Result<BigDecimal, AnalyticsError> {
    const SCALE: i64 = 8;
    let (mut a, sa) = numerator.as_bigint_and_exponent();
    let (mut b, sb) = denominator.as_bigint_and_exponent();
    let shift = i128::from(SCALE) + i128::from(sb) - i128::from(sa);
    let exponent = u32::try_from(shift.unsigned_abs())
        .ok()
        .filter(|value| *value <= 2048)
        .ok_or(AnalyticsError::Numeric(
            "ratio scale difference outside work range",
        ))?;
    let power = BigInt::from(10u8).pow(exponent);
    if shift >= 0 {
        a *= power;
    } else {
        b *= power;
    }
    let negative = a < BigInt::ZERO;
    if negative {
        a = -a;
    }
    let mut units = &a / &b;
    let twice_remainder = (&a % &b) * 2u8;
    if twice_remainder > b || (twice_remainder == b && &units % 2u8 != BigInt::ZERO) {
        units += 1u8;
    }
    Ok(BigDecimal::new(
        if negative { -units } else { units },
        SCALE,
    ))
}

pub(crate) fn output(value: BigDecimal) -> Result<OnlyDecimal, AnalyticsError> {
    checked_output(value)?.ok_or(AnalyticsError::Numeric("decimal outside output range"))
}

fn checked_output(value: BigDecimal) -> Result<Option<OnlyDecimal>, AnalyticsError> {
    let rounded = value
        .with_scale_round(OUTPUT_SCALE, RoundingMode::HalfEven)
        .normalized();
    if adjusted_exponent(&rounded).is_some_and(|exponent| exponent >= 16) {
        return Ok(None);
    }
    domain(&rounded).map(Some)
}

/// Compute (equity - basis) / basis with a single half-even rounding to eight
/// decimal places. A non-positive basis has no defined rate. Inputs are
/// already scoped by the caller. Coefficients and scales are bounded before
/// aligning them for subtraction.
pub fn equity_change_rate(
    equity: &BigDecimal,
    basis: &BigDecimal,
) -> Result<Option<BigDecimal>, AnalyticsError> {
    if [equity, basis].iter().any(|value| {
        let (_, scale) = value.as_bigint_and_scale();
        value.digits() > 1024 || scale.unsigned_abs() > 512
    }) {
        return Err(AnalyticsError::InvalidInput(
            "equity change outside input bounds",
        ));
    }
    if basis <= &BigDecimal::zero() {
        return Ok(None);
    }
    equity_ratio(&(equity - basis), basis).map(Some)
}
