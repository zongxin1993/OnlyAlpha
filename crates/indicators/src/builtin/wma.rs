use super::{
    MovingAverage,
    moving_average::{build, window},
};
use crate::compose::{Builder, ComposedIndicator, Result};
use onlyalpha_operators::algebra::Operator;
use std::num::NonZeroUsize;

/// Linearly weighted moving average with the largest weight on the newest price.
pub fn wma(period: NonZeroUsize) -> Result<ComposedIndicator> {
    build(period, MovingAverage::Wma)
}

pub(super) fn append(builder: &mut Builder, input: usize, period: NonZeroUsize) -> Result<usize> {
    window(builder, Operator::ExactLinearMean, input, period)
}
