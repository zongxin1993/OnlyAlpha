use std::num::NonZeroUsize;

use crate::compose::{Builder, Result};
use onlyalpha_operators::algebra::Operator;

use super::period_params;

pub(super) fn append(builder: &mut Builder, input: usize, period: NonZeroUsize) -> Result<usize> {
    builder.op(
        Operator::WilderFilter,
        period_params(period),
        &[input, input],
    )
}
