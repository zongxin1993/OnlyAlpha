use super::super::{Cell, Decimal, Result, mul, product_output};

pub(in crate::algebra) fn step(
    prior: &mut Cell,
    x: &Decimal,
    condition: Option<&Cell>,
) -> Result<Cell> {
    let Some(condition) = condition.and_then(Option::as_ref) else {
        return Ok(None);
    };
    let mut next = prior.clone().unwrap_or_else(|| Decimal::from(1));
    if condition == &Decimal::from(1) {
        next = mul(&next, x);
    }
    let next = next.normalized();
    let out = product_output(&next)?;
    *prior = Some(next);
    Ok(Some(out))
}
