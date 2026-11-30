use std::num::NonZeroUsize;

use crate::compose::{Builder, ComposedIndicator, Result};
use onlyalpha_operators::algebra::Operator::ExactRollingMean;

use super::moving_average::window;

/// Triangular moving average with a symmetric weighting window.
pub fn trima(period: NonZeroUsize) -> Result<ComposedIndicator> {
    super::moving_average::build(period, super::MovingAverage::Trima)
}

pub(super) fn append(builder: &mut Builder, input: usize, period: NonZeroUsize) -> Result<usize> {
    let half = period.get() / 2;
    let short = NonZeroUsize::new(period.get().div_ceil(2)).expect("positive average period");
    let long = NonZeroUsize::new(half + 1).expect("positive average period");
    let first = window(builder, ExactRollingMean, input, short)?;
    window(builder, ExactRollingMean, first, long)
}
