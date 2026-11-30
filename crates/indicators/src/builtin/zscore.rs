use super::period_params;
use crate::compose::{Builder, ComposedIndicator, Result};
use onlyalpha_operators::algebra::{Decimal, Operator, Parameters};
use std::num::NonZeroUsize;

pub fn zscore(period: NonZeroUsize) -> Result<ComposedIndicator> {
    let mut b = Builder::new(1);
    let x = b.input(0);
    let zero = b.constant(Decimal::from(0));
    let mean = b.op(Operator::RollingMean, period_params(period), &[x])?;
    let std = b.op(Operator::RollingStd, period_params(period), &[x])?;
    let diff = b.op(Operator::Subtract, Parameters::default(), &[x, mean])?;
    let ratio = b.op(Operator::Divide, Parameters::default(), &[diff, std])?;
    let out = b.op(Operator::Where, Parameters::default(), &[std, ratio, zero])?;
    Ok(b.finish(vec![out], period.get()))
}
