use super::period_params;
use crate::compose::{Builder, ComposedIndicator, Result};
use onlyalpha_operators::algebra::Operator;
use std::num::NonZeroUsize;

pub fn ema(period: NonZeroUsize) -> Result<ComposedIndicator> {
    let mut b = Builder::with_working_precision(1);
    let x = b.input(0);
    let out = append_ema(&mut b, x, period, None)?;
    Ok(b.finish(vec![out], period.get()))
}

pub(super) fn append_ema(
    builder: &mut Builder,
    input: usize,
    period: NonZeroUsize,
    gate: Option<usize>,
) -> Result<usize> {
    builder.op(
        Operator::ExponentialFilter,
        period_params(period),
        &[input, gate.unwrap_or(input)],
    )
}
