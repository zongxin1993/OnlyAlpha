use super::super::{Cell, Decimal, Result, Sign, q};
use bigdecimal::Zero;

pub(in crate::algebra) fn evaluate(value: &Decimal) -> Result<Cell> {
    let sign = if value.is_zero() {
        0
    } else if value.sign() == Sign::Minus {
        -1
    } else {
        1
    };
    q(sign.into()).map(Some)
}
