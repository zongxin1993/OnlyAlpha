use super::super::{Cell, Result};

pub(in crate::algebra) fn evaluate(values: &[Cell]) -> Result<Vec<Cell>> {
    super::rank_cohort(values, false)
}
