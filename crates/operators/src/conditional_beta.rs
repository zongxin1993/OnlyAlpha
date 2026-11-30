use super::{Cell, Decimal, Result, div, q};
use bigdecimal::Zero;
use std::ops::RangeInclusive;

pub(super) fn conditional_beta(
    columns: &[Vec<Cell>],
    window: RangeInclusive<usize>,
) -> Result<Cell> {
    let [response, predictor, condition] = columns else {
        return Err(super::Error::InvalidInputs);
    };
    let one = Decimal::from(1);
    let mut pairs = window.filter_map(|i| {
        if condition[i].as_ref() == Some(&one) {
            predictor[i].as_ref().zip(response[i].as_ref())
        } else {
            None
        }
    });
    let Some((x0, y0)) = pairs.next() else {
        return Ok(None);
    };
    let mut count = 1u64;
    let (mut sx, mut sy) = (Decimal::zero(), Decimal::zero());
    let (mut sxx, mut sxy) = (Decimal::zero(), Decimal::zero());
    for (x, y) in pairs {
        let (x, y) = (x - x0, y - y0);
        sxx += &x * &x;
        sxy += &x * &y;
        sx += x;
        sy += y;
        count += 1;
    }
    if count < 2 {
        return Ok(None);
    }
    let n = Decimal::from(count);
    let xx = &n * sxx - &sx * &sx;
    if xx.is_zero() {
        return Ok(None);
    }
    q(div(&(&n * sxy - sx * sy), &xx)?).map(Some)
}
