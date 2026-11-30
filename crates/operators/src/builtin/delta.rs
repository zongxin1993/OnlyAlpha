use super::super::{Cell, Result, q, sub};

pub(in crate::algebra) fn evaluate(current: &Cell, previous: &Cell) -> Result<Cell> {
    match (current, previous) {
        (Some(current), Some(previous)) => q(sub(current, previous)).map(Some),
        _ => Ok(None),
    }
}
