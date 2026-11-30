use super::super::{Decimal, sum};

pub(in crate::algebra) fn evaluate(values: &[&Decimal]) -> Decimal {
    sum(values)
}
