use super::super::{CenteredMean, Decimal, Result, add, div, mul};
use bigdecimal::Zero;

pub(in crate::algebra) fn evaluate(x: &[&Decimal], y: &[&Decimal]) -> Result<Decimal> {
    let (mx, my) = (CenteredMean::new(x)?, CenteredMean::new(y)?);
    let mut total = Decimal::zero();
    for (a, b) in x.iter().zip(y) {
        total = add(&total, &mul(&mx.deviation(a), &my.deviation(b)));
    }
    div(&total, &Decimal::from(x.len() as u64))
}
