use super::{period_params, scale_params};
use crate::compose::{Builder, ComposedIndicator, Result};
use onlyalpha_operators::algebra::{Decimal, Operator, Parameters};
use std::num::NonZeroUsize;

/// Inputs: `[high, low, close]`. Outputs: `[k, d]`.
pub fn stochastic(
    k_period: NonZeroUsize,
    smooth_k: NonZeroUsize,
    d_period: NonZeroUsize,
) -> Result<ComposedIndicator> {
    let mut b = Builder::new(3);
    let high = b.input(0);
    let low = b.input(1);
    let close = b.input(2);
    let hh = b.op(Operator::RollingMax, period_params(k_period), &[high])?;
    let ll = b.op(Operator::RollingMin, period_params(k_period), &[low])?;
    let num = b.op(Operator::Subtract, Parameters::default(), &[close, ll])?;
    let den = b.op(Operator::Subtract, Parameters::default(), &[hh, ll])?;
    let ratio = b.op(Operator::Divide, Parameters::default(), &[num, den])?;
    let raw_k = b.op(Operator::Scale, scale_params(Decimal::from(100)), &[ratio])?;
    let k = b.op(Operator::RollingMean, period_params(smooth_k), &[raw_k])?;
    let d = b.op(Operator::RollingMean, period_params(d_period), &[k])?;
    let minimum = k_period
        .get()
        .saturating_add(smooth_k.get())
        .saturating_add(d_period.get())
        .saturating_sub(2);
    Ok(b.finish(vec![k, d], minimum))
}
