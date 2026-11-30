use std::num::NonZeroUsize;

use crate::compose::{Builder, Result};
use onlyalpha_operators::algebra::Operator::{ExactLinearMean, Subtract};

use super::moving_average::{apply, scale, window};

pub(super) fn append(builder: &mut Builder, input: usize, period: NonZeroUsize) -> Result<usize> {
    let half = NonZeroUsize::new((period.get() / 2).max(1)).expect("positive average period");
    let root = NonZeroUsize::new(period.get().isqrt()).expect("positive average period");
    let short = window(builder, ExactLinearMean, input, half)?;
    let long = window(builder, ExactLinearMean, input, period)?;
    let doubled = scale(builder, short, 2)?;
    let difference = apply(builder, Subtract, &[doubled, long])?;
    window(builder, ExactLinearMean, difference, root)
}
