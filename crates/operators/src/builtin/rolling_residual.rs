use super::super::{Cell, Decimal, Result, div, q};

pub(in crate::algebra) fn evaluate(values: &[&Decimal]) -> Result<Cell> {
    if values.len() == 1 {
        return Ok(None);
    }
    let m = super::regression_moments(values, false);
    let last = values[values.len() - 1] - m.base;
    let centered = &m.count * last - m.sum_y;
    let numerator = centered * &m.sum_t_squared
        - &m.count * m.sum_ty * Decimal::from((values.len() - 1) as u64);
    q(div(&numerator, &(m.count * m.sum_t_squared))?).map(Some)
}
