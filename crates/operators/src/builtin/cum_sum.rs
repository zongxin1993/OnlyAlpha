use super::super::{Cell, Decimal, Result, add, bound_recurrence_state, q, round};

pub(in crate::algebra) fn step(total: &mut Cell, x: &Decimal) -> Result<Cell> {
    let next = match total {
        None => round(x.clone()),
        Some(acc) => add(acc, x),
    };
    let out = q(next.clone())?;
    *total = Some(bound_recurrence_state(next));
    Ok(Some(out))
}
