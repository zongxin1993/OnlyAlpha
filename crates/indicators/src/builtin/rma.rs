use std::num::NonZeroUsize;

use crate::compose::{Builder, ComposedIndicator, Result};
use onlyalpha_operators::algebra::Operator;

use super::period_params;

/// Wilder moving average seeded by the first full window mean.
pub fn rma(period: NonZeroUsize) -> Result<ComposedIndicator> {
    super::moving_average::build(period, super::MovingAverage::Rma)
}

pub(super) fn append(builder: &mut Builder, input: usize, period: NonZeroUsize) -> Result<usize> {
    builder.op(
        Operator::WilderFilter,
        period_params(period),
        &[input, input],
    )
}
