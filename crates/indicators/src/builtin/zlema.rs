use std::num::NonZeroUsize;

use crate::compose::{Builder, Result};
use onlyalpha_operators::algebra::Operator::{ContiguousLag, Subtract};

use super::{
    ema::append_ema,
    moving_average::{apply, scale, window},
};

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
