use super::period_params;
use crate::compose::{Builder, ComposedIndicator, Result};
use onlyalpha_operators::algebra::Operator;
use std::num::NonZeroUsize;

pub fn roc(period: NonZeroUsize) -> Result<ComposedIndicator> {
    let mut b = Builder::with_working_precision(1);
    let x = b.input(0);
    // TA-Lib's ROC returns zero when the lagged price is exactly zero.
    let zero = b.constant(0.into());
    let out = b.op(
        Operator::LaggedPercentChange,
        period_params(period),
        &[x, zero],
    )?;
    Ok(b.finish(vec![out], period.get().saturating_add(1)))
}
