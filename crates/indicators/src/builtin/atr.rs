use super::period_params;
use crate::compose::{Builder, ComposedIndicator, Result};
use onlyalpha_operators::algebra::{Operator, Parameters};
use std::num::NonZeroUsize;

/// Inputs: `[high, low, close]`. Outputs: `[atr, normalized_atr]`.
pub fn atr(period: NonZeroUsize) -> Result<ComposedIndicator> {
    let mut b = Builder::new(3);
    let high = b.input(0);
    let low = b.input(1);
    let close = b.input(2);
    let hl = b.op(Operator::Subtract, Parameters::default(), &[high, low])?;
    let prev_close = b.op(Operator::Delay, period_params(NonZeroUsize::MIN), &[close])?;
    let high_prev = b.op(
        Operator::Subtract,
        Parameters::default(),
        &[high, prev_close],
    )?;
    let hc = b.op(Operator::Abs, Parameters::default(), &[high_prev])?;
    let low_prev = b.op(
        Operator::Subtract,
        Parameters::default(),
        &[low, prev_close],
    )?;
    let lc = b.op(Operator::Abs, Parameters::default(), &[low_prev])?;
    let hl_minus_hc = b.op(Operator::Subtract, Parameters::default(), &[hl, hc])?;
    let max1 = b.op(
        Operator::Where,
        Parameters::default(),
        &[hl_minus_hc, hl, hc],
    )?;
    let max1_minus_lc = b.op(Operator::Subtract, Parameters::default(), &[max1, lc])?;
    let tr = b.op(
        Operator::Where,
        Parameters::default(),
        &[max1_minus_lc, max1, lc],
    )?;
    let atr_val = b.op(Operator::RMA, period_params(period), &[tr])?;
    let norm = b.op(Operator::Divide, Parameters::default(), &[atr_val, close])?;
    Ok(b.finish(vec![atr_val, norm], period.get().saturating_add(1)))
}
