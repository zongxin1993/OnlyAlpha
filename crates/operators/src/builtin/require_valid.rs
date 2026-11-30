use super::super::Cell;

pub(in crate::algebra) fn evaluate(value: &Cell, ready: &Cell) -> Cell {
    ready.as_ref()?;
    value.clone()
}
