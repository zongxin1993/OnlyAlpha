use super::super::{Cell, Result, q};

pub(in crate::algebra) fn evaluate(value: &Cell, intermediate: bool) -> Result<Cell> {
    if intermediate {
        Ok(value.clone())
    } else {
        value.as_ref().map(|value| q(value.clone())).transpose()
    }
}
