use std::num::NonZeroUsize;

use crate::compose::{Builder, Result};
use onlyalpha_operators::algebra::Operator::*;

use super::moving_average::{apply, window};

pub(super) fn change_period(period: NonZeroUsize) -> NonZeroUsize {
    NonZeroUsize::new((3 * period.get() + 2) / 4).expect("positive change period")
}

pub(super) fn append(builder: &mut Builder, input: usize, period: NonZeroUsize) -> Result<usize> {
    let prior = window(builder, ContiguousLag, input, NonZeroUsize::MIN)?;
    let change = apply(builder, Subtract, &[input, prior])?;
    let magnitude = apply(builder, Abs, &[change])?;
    let change_period = change_period(period);
    let net = window(builder, PartialRollingSum, change, change_period)?;
    let abs_net = apply(builder, Abs, &[net])?;
    let total = window(builder, PartialRollingSum, magnitude, change_period)?;
    let cmo = apply(builder, Divide, &[abs_net, total])?;
    let zero = builder.constant(0.into());
    let cmo = apply(builder, Where, &[total, cmo, zero])?;
    let two = builder.constant(2.into());
    let divisor = builder.constant(((period.get() + 1) as u64).into());
    let rate = apply(builder, Divide, &[two, divisor])?;
    let gain = apply(builder, Multiply, &[rate, cmo])?;
    let filtered = apply(builder, AdaptiveFilter, &[input, gain, prior])?;
    let full = window(builder, ContiguousLag, input, change_period)?;
    apply(builder, RequireValid, &[filtered, full])
}
