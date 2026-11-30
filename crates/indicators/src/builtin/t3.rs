use std::num::NonZeroUsize;

use crate::compose::{Builder, Result};
use onlyalpha_operators::algebra::{Decimal, Operator};

use super::{ema::append_ema, moving_average::apply, scale_params};

pub(super) fn append(builder: &mut Builder, input: usize, period: NonZeroUsize) -> Result<usize> {
    let mut stage = input;
    for _ in 0..2 {
        stage = append_ema(builder, stage, period, None)?;
    }
    // Coefficients for the fixed volume factor 0.7 (EMA stages 3 to 6).
    let mut terms = Vec::with_capacity(4);
    for coefficient in [4913, -6069, 2499, -343] {
        stage = append_ema(builder, stage, period, None)?;
        terms.push(builder.op(
            Operator::Scale,
            scale_params(Decimal::new(coefficient.into(), 3)),
            &[stage],
        )?);
    }
    let first_pair = apply(builder, Operator::Add, &terms[..2])?;
    let second_pair = apply(builder, Operator::Add, &terms[2..])?;
    apply(builder, Operator::Add, &[first_pair, second_pair])
}
