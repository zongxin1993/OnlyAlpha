use super::super::{Cell, Result, q};

pub(in crate::algebra) fn evaluate(values: &[Cell]) -> Result<Vec<Cell>> {
    let Some((_, mean)) = super::eligible_mean(values)? else {
        return Ok(vec![None; values.len()]);
    };
    values
        .iter()
        .map(|value| {
            value
                .as_ref()
                .map(|value| q(mean.deviation(value)))
                .transpose()
        })
        .collect()
}
