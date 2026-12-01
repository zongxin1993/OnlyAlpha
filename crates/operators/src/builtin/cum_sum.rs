use super::super::{Cell, Decimal, Kernel, Result, add, bound_recurrence_state, round};

pub(in crate::algebra) fn step(kernel: &Kernel, total: &mut Cell, x: &Decimal) -> Result<Cell> {
    let next = match total {
        None => round(x.clone()),
        Some(acc) => add(acc, x),
    };
    let out = kernel.format_cell(Some(next.clone()))?;
    *total = if kernel.intermediate {
        out.clone()
    } else {
        Some(bound_recurrence_state(next))
    };
    Ok(out)
}
