use super::super::{Cell, Decimal, Result, div};
use bigdecimal::Zero;

pub(in crate::algebra) fn evaluate(left: &Decimal, right: &Decimal) -> Result<Cell> {
    if right.is_zero() {
        return Ok(None);
    }
    div(left, right).map(Some)
}
