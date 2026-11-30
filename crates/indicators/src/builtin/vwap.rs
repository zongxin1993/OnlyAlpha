use super::period_params;
use crate::compose::{Builder, ComposedIndicator, Result};
use onlyalpha_operators::algebra::{Operator, Parameters};
use std::num::NonZeroUsize;

/// Rolling VWAP over `[price, volume]`. Outputs: `[vwap]`.
pub fn vwap(period: NonZeroUsize) -> Result<ComposedIndicator> {
    let mut b = Builder::new(2);
    let price = b.input(0);
    let volume = b.input(1);
    let pv = b.op(Operator::Multiply, Parameters::default(), &[price, volume])?;
    let sum_pv = b.op(Operator::RollingSum, period_params(period), &[pv])?;
    let sum_v = b.op(Operator::RollingSum, period_params(period), &[volume])?;
    let out = b.op(Operator::Divide, Parameters::default(), &[sum_pv, sum_v])?;
    Ok(b.finish(vec![out], period.get()))
}
