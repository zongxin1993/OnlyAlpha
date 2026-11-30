use super::super::{Decimal, round};

pub(in crate::algebra) fn evaluate(value: &Decimal) -> Decimal {
    round(value.abs())
}
