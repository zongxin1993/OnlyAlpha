use super::super::{Decimal, Result, rank};

pub(in crate::algebra) fn evaluate(values: &[&Decimal]) -> Result<Decimal> {
    rank(values, values[values.len() - 1])
}
