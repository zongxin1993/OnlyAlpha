use super::super::{Cell, Result, quantize_output};

pub(in crate::algebra) fn evaluate(value: &Cell) -> Result<Cell> {
    quantize_output(value.clone())
}
