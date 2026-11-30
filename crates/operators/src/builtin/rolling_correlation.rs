use super::super::{Cell, Result, pearson};

pub(in crate::algebra) fn evaluate(x: &[Cell], y: &[Cell]) -> Result<Cell> {
    pearson(x, y)
}
