use super::super::{Decimal, add};

pub(in crate::algebra) fn evaluate(left: &Decimal, right: &Decimal) -> Decimal {
    add(left, right)
}
