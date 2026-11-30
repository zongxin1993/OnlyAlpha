use super::period_params;
use crate::compose::{Builder, ComposedIndicator, Result};
use onlyalpha_operators::algebra::Operator;
use std::num::NonZeroUsize;

pub fn wma(period: NonZeroUsize) -> Result<ComposedIndicator> {
    let mut b = Builder::new(1);
    let x = b.input(0);
    let out = b.op(Operator::DecayLinear, period_params(period), &[x])?;
    Ok(b.finish(vec![out], period.get()))
}
