use super::super::{Cell, Decimal, Result, div, q};
use bigdecimal::Zero;

pub(in crate::algebra) fn evaluate(values: &[&Decimal]) -> Result<Cell> {
    if values.len() == 1 {
        return Ok(None);
    }
    let m = super::regression_moments(values, true);
    let variance = &m.count * m.sum_y_squared - &m.sum_y * &m.sum_y;
    if variance.is_zero() {
        return Ok(None);
    }
    q(div(
        &(&m.count * &m.sum_ty * &m.sum_ty),
        &(m.sum_t_squared * variance),
    )?)
    .map(Some)
}
