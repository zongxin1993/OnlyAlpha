use std::num::NonZeroUsize;

use crate::compose::{Builder, Result};
use onlyalpha_operators::algebra::Operator::*;

use super::moving_average::{apply, window};

pub(super) fn append(builder: &mut Builder, input: usize, period: NonZeroUsize) -> Result<usize> {
    let yesterday = window(builder, ContiguousLag, input, NonZeroUsize::MIN)?;
    let previous = window(builder, ContiguousLag, input, period)?;
    let daily_change = apply(builder, Subtract, &[input, yesterday])?;
    let absolute_change = apply(builder, Abs, &[daily_change])?;
    let movement = window(builder, ExactRollingSum, absolute_change, period)?;
    let net_change = apply(builder, Subtract, &[input, previous])?;
    let net_movement = apply(builder, Abs, &[net_change])?;
    let rate = apply(builder, Divide, &[net_movement, movement])?;
    let one = builder.constant(1.into());
    let rate = apply(builder, Where, &[movement, rate, one])?;
    let above_one = apply(builder, Subtract, &[rate, one])?;
    let rate = apply(builder, Where, &[above_one, one, rate])?;
    let two = builder.constant(2.into());
    let three = builder.constant(3.into());
    let thirty_one = builder.constant(31.into());
    let quick = apply(builder, Divide, &[two, three])?;
    let slow = apply(builder, Divide, &[two, thirty_one])?;
    let difference = apply(builder, Subtract, &[quick, slow])?;
    let slope = apply(builder, Multiply, &[difference, rate])?;
    let inner_gain = apply(builder, Add, &[slope, slow])?;
    let gain = apply(builder, Multiply, &[inner_gain, inner_gain])?;
    apply(builder, AdaptiveFilter, &[input, gain, yesterday])
}
