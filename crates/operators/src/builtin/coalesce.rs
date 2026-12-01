use super::super::Cell;

pub(in crate::algebra) fn evaluate(value: &Cell, fallback: &Cell) -> Cell {
    value.as_ref().or(fallback.as_ref()).cloned()
}
