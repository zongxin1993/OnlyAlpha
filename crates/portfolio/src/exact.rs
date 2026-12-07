//! 优化器共享的十进制整数化与精确运算检查。

use super::{PortfolioError, numeric};
use onlyalpha_domain::numeric::{
    OnlyDecimal, only_divide, only_multiply, only_quantize, only_remainder,
};

pub(super) const COEFFICIENT_MAX: &str = "1e16384";
pub(super) const COEFFICIENT_MIN: &str = "-1e16384";

pub(super) fn integer_multiplier<'a>(
    coefficients: impl Iterator<Item = &'a OnlyDecimal>,
) -> Result<OnlyDecimal, PortfolioError> {
    let scale = coefficients
        .map(OnlyDecimal::fractional_precision)
        .max()
        .unwrap_or_default();
    Ok(format!("1e{scale}").parse()?)
}

pub(super) fn scale_to_integer(
    value: &OnlyDecimal,
    multiplier: &OnlyDecimal,
    zero: &OnlyDecimal,
) -> Result<OnlyDecimal, PortfolioError> {
    // 倍率由全部输入的最大小数位数给出，这里只统一表示的精度。
    Ok(only_quantize(&only_multiply(value, multiplier)?, zero)?)
}

pub(super) fn ensure_coefficient(
    coefficient: &OnlyDecimal,
    minimum: &OnlyDecimal,
    maximum: &OnlyDecimal,
) -> Result<(), PortfolioError> {
    if coefficient <= minimum || coefficient >= maximum {
        return Err(numeric("integer coefficient exceeds the digit budget"));
    }
    Ok(())
}

pub(super) fn exact_integer_divide(
    numerator: &OnlyDecimal,
    denominator: &OnlyDecimal,
) -> Result<OnlyDecimal, PortfolioError> {
    if !only_remainder(numerator, denominator)?.is_zero() {
        return Err(numeric("integer division was not exact"));
    }
    Ok(only_divide(numerator, denominator)?)
}
