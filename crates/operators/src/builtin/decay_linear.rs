use super::super::{Decimal, Result, add, div, mul};

pub(in crate::algebra) fn evaluate(values: &[&Decimal]) -> Result<Decimal> {
    let mut sum = Decimal::from(0);
    for (k, value) in values.iter().enumerate() {
        sum = add(&sum, &mul(value, &Decimal::from((k + 1) as u64)));
    }
    let n = values.len() as u64;
    div(&sum, &Decimal::from(n * (n + 1) / 2))
}
