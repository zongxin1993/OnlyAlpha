use std::num::NonZeroUsize;

use crate::compose::{Builder, ComposedIndicator, Result};
use onlyalpha_operators::algebra::Operator::Subtract;

use super::{
    MovingAverage,
    moving_average::{apply, build, scale},
    wma,
};

/// Hull moving average using integer half-period and square-root windows.
pub fn hma(period: NonZeroUsize) -> Result<ComposedIndicator> {
    build(period, MovingAverage::Hma)
}

pub(super) fn append(builder: &mut Builder, input: usize, period: NonZeroUsize) -> Result<usize> {
    let half = NonZeroUsize::new((period.get() / 2).max(1)).expect("positive average period");
    let root = NonZeroUsize::new(period.get().isqrt()).expect("positive average period");
    let short = wma::append(builder, input, half)?;
    let long = wma::append(builder, input, period)?;
    let doubled = scale(builder, short, 2)?;
    let difference = apply(builder, Subtract, &[doubled, long])?;
    wma::append(builder, difference, root)
}
