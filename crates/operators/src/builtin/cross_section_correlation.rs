use super::super::{Cell, Result, pearson};

pub(in crate::algebra) fn evaluate(xs: &[Cell], ys: &[Cell]) -> Result<Vec<Cell>> {
    let coefficient = pearson(xs, ys)?;
    Ok(xs
        .iter()
        .zip(ys)
        .map(|(x, y)| {
            if x.is_some() && y.is_some() {
                coefficient.clone()
            } else {
                None
            }
        })
        .collect())
}
