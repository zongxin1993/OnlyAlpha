use super::super::{Cell, Decimal, Result, add, div, q};
use bigdecimal::Zero;

pub(in crate::algebra) fn evaluate(values: &[Cell]) -> Result<Vec<Cell>> {
    let norm = values
        .iter()
        .flatten()
        .fold(Decimal::zero(), |acc, v| add(&acc, &v.abs()));
    if norm.is_zero() {
        return Ok(vec![None; values.len()]);
    }
    values
        .iter()
        .map(|value| value.as_ref().map(|v| q(div(v, &norm)?)).transpose())
        .collect()
}
