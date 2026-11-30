use super::super::{Cell, Decimal, Result, add, div, mean, mul, q, sub};

pub(in crate::algebra) fn evaluate(values: &[&Decimal]) -> Result<Cell> {
    let p = values.len();
    if p == 1 {
        return Ok(None);
    }
    let mean_t = div(&Decimal::from((p - 1) as u64), &Decimal::from(2))?;
    let mean_x = mean(values)?;
    let mut num = Decimal::from(0);
    let mut den = Decimal::from(0);
    for (k, value) in values.iter().enumerate() {
        let dt = sub(&Decimal::from(k as u64), &mean_t);
        let dx = sub(value, &mean_x);
        num = add(&num, &mul(&dt, &dx));
        den = add(&den, &mul(&dt, &dt));
    }
    q(div(&num, &den)?).map(Some)
}
