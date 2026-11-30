use std::num::NonZeroUsize;

use crate::compose::{Builder, Result};
use onlyalpha_operators::algebra::{Decimal, Operator, Parameters};

pub(super) fn append(builder: &mut Builder, input: usize, period: NonZeroUsize) -> Result<usize> {
    builder.op(
        Operator::GaussianWeightedMean,
        Parameters {
            period: Some(period),
            factor: Some(6.into()),
            quantile: Some(Decimal::new(85.into(), 2)),
            ..Default::default()
        },
        &[input],
    )
}
