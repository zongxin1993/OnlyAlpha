use std::num::NonZeroUsize;

use crate::compose::{Builder, Result};
use onlyalpha_operators::algebra::{Decimal, Operator::*};

use super::moving_average::{apply, window};

pub(super) fn append(builder: &mut Builder, input: usize) -> Result<usize> {
    let weighted = window(
        builder,
        ExactLinearMean,
        input,
        NonZeroUsize::new(4).unwrap(),
    )?;
    let start = window(
        builder,
        ContiguousLag,
        input,
        NonZeroUsize::new(12).unwrap(),
    )?;
    let ready = apply(builder, RequireValid, &[weighted, start])?;
    let delta = apply(builder, HilbertPhaseDelta, &[ready])?;
    let minimum_delta = builder.constant(1.into());
    let delta_above_minimum = apply(builder, Subtract, &[delta, minimum_delta])?;
    let delta = apply(builder, Where, &[delta_above_minimum, delta, minimum_delta])?;
    let fast = builder.constant(Decimal::new(5.into(), 1));
    let slow = builder.constant(Decimal::new(5.into(), 2));
    let candidate = apply(builder, Divide, &[fast, delta])?;
    let over_limit = apply(builder, Subtract, &[candidate, slow])?;
    let gain = apply(builder, Where, &[over_limit, candidate, slow])?;
    let initial = builder.constant(0.into());
    let filtered = apply(builder, AdaptiveFilter, &[input, gain, initial])?;
    let full = window(
        builder,
        ContiguousLag,
        input,
        NonZeroUsize::new(32).unwrap(),
    )?;
    apply(builder, RequireValid, &[filtered, full])
}
