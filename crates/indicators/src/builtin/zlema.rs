use std::num::NonZeroUsize;

use crate::compose::{Builder, ComposedIndicator, Result};
use onlyalpha_operators::algebra::Operator::{ContiguousLag, Subtract};

use super::{
    ema::append_ema,
    moving_average::{apply, scale, window},
};

/// Zero-lag exponential moving average with lag compensation.
pub fn zlema(period: NonZeroUsize) -> Result<ComposedIndicator> {
    super::moving_average::build(period, super::MovingAverage::Zlema)
}

pub(super) fn append(builder: &mut Builder, input: usize, period: NonZeroUsize) -> Result<usize> {
    let adjusted = if let Some(lag) = NonZeroUsize::new((period.get() - 1) / 2) {
        let previous = window(builder, ContiguousLag, input, lag)?;
        let doubled = scale(builder, input, 2)?;
        apply(builder, Subtract, &[doubled, previous])?
    } else {
        input
    };
    append_ema(builder, adjusted, period, None)
}
