use std::num::NonZeroUsize;

use crate::compose::{Builder, Result};
use onlyalpha_operators::algebra::Operator::{Add, Subtract};

use super::{
    ema::append_ema,
    moving_average::{apply, scale},
};

pub(super) fn append(builder: &mut Builder, input: usize, period: NonZeroUsize) -> Result<usize> {
    let first = append_ema(builder, input, period, None)?;
    let second = append_ema(builder, first, period, None)?;
    let third = append_ema(builder, second, period, None)?;
    let difference = apply(builder, Subtract, &[first, second])?;
    let weighted = scale(builder, difference, 3)?;
    apply(builder, Add, &[weighted, third])
}
