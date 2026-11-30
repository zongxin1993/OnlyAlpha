use super::super::{Decimal, mul};

pub(in crate::algebra) fn evaluate(left: &Decimal, right: &Decimal) -> Decimal {
    mul(left, right)
}
