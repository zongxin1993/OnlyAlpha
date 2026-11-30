use super::period_params;
use crate::compose::{Builder, ComposedIndicator, Result};
use onlyalpha_operators::algebra::Operator;
use std::num::NonZeroUsize;

pub fn sma(period: NonZeroUsize) -> Result<ComposedIndicator> {
    let mut b = Builder::with_working_precision(1);
    let x = b.input(0);
    let out = b.op(Operator::ExactRollingMean, period_params(period), &[x])?;
    Ok(b.finish(vec![out], period.get()))
}
