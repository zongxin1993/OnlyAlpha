use super::super::{Cell, Result, q};

pub(in crate::algebra) fn evaluate(value: &Cell) -> Result<Cell> {
    value.as_ref().map(|value| q(value.clone())).transpose()
}
