use super::super::{Cell, Result, div, q, sqrt};
use bigdecimal::Zero;

pub(in crate::algebra) fn evaluate(values: &[Cell]) -> Result<Vec<Cell>> {
    let Some((eligible, mean)) = super::eligible_mean(values)? else {
        return Ok(vec![None; values.len()]);
    };
    let variance = mean.variance(&eligible)?;
    if variance.is_zero() {
        return Ok(vec![None; values.len()]);
    }
    let std = sqrt(&variance)?;
    values
        .iter()
        .map(|value| {
            value
                .as_ref()
                .map(|value| q(div(&mean.deviation(value), &std)?))
                .transpose()
        })
        .collect()
}
