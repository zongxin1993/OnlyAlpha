use std::num::NonZeroUsize;

use crate::compose::{Builder, ComposedIndicator, Result};
use onlyalpha_operators::algebra::Operator::Subtract;

use super::{
    ema::append_ema,
    moving_average::{apply, scale},
};

/// Double exponential moving average with two mean-seeded EMA stages.
pub fn dema(period: NonZeroUsize) -> Result<ComposedIndicator> {
    super::moving_average::build(period, super::MovingAverage::Dema)
}

pub(super) fn append(builder: &mut Builder, input: usize, period: NonZeroUsize) -> Result<usize> {
    let first = append_ema(builder, input, period, None)?;
    let second = append_ema(builder, first, period, None)?;
    let twice_first = scale(builder, first, 2)?;
    apply(builder, Subtract, &[twice_first, second])
}
