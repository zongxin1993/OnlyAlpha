use super::super::{Cell, Result};

pub(in crate::algebra) fn evaluate(values: &[Cell], lower_is_better: bool) -> Result<Vec<Cell>> {
    super::rank_cohort(values, lower_is_better)
}
