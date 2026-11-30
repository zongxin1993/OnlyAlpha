use super::super::{Decimal, mul};

pub(in crate::algebra) fn evaluate(value: &Decimal, factor: &Decimal) -> Decimal {
    mul(value, factor)
}
