use super::{MovingAverage, period_params, scale_params};
use crate::compose::{Builder, ComposedIndicator, Result};
use onlyalpha_operators::algebra::{Decimal, Error, MAX_WINDOW, Operator, Parameters};
use std::num::NonZeroUsize;

/// One price input. Output order is upper, middle, lower.
pub fn bbands(
    period: NonZeroUsize,
    upper_multiplier: Decimal,
    lower_multiplier: Decimal,
    average: MovingAverage,
) -> Result<ComposedIndicator> {
    if period.get() < 2 {
        return Err(Error::InvalidParameters);
    }
    if period.get() > MAX_WINDOW {
        return Err(Error::BudgetExceeded);
    }
    let mut b = Builder::with_working_precision(1);
    let x = b.input(0);
    let (middle, lookback) = average.append(&mut b, x, period)?;
    let std = b.op(Operator::ExactRollingStd, period_params(period), &[x])?;
    let upper_offset = b.op(Operator::Scale, scale_params(upper_multiplier), &[std])?;
    let lower_offset = b.op(Operator::Scale, scale_params(lower_multiplier), &[std])?;
    let upper = b.op(
        Operator::Add,
        Parameters::default(),
        &[middle, upper_offset],
    )?;
    let lower = b.op(
        Operator::Subtract,
        Parameters::default(),
        &[middle, lower_offset],
    )?;
    let middle = b.op(
        Operator::RequireValid,
        Parameters::default(),
        &[middle, std],
    )?;
    Ok(b.finish(vec![upper, middle, lower], period.get().max(lookback + 1)))
}
