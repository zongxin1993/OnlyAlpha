use std::num::NonZeroUsize;

use crate::compose::{Builder, Result};
use onlyalpha_operators::algebra::Operator::Subtract;

use super::{
    ema::append_ema,
    moving_average::{apply, scale},
};

pub(super) fn append(builder: &mut Builder, input: usize, period: NonZeroUsize) -> Result<usize> {
    let first = append_ema(builder, input, period, None)?;
    let second = append_ema(builder, first, period, None)?;
    let twice_first = scale(builder, first, 2)?;
    apply(builder, Subtract, &[twice_first, second])
}
