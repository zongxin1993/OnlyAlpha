use super::super::{Decimal, sub};

pub(in crate::algebra) fn evaluate(left: &Decimal, right: &Decimal) -> Decimal {
    sub(left, right)
}
