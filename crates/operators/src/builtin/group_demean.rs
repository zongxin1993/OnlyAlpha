use super::super::{Cell, CenteredMean, Decimal, Result, q};
use std::collections::BTreeMap;

pub(in crate::algebra) fn evaluate(values: &[Cell], groups_column: &[Cell]) -> Result<Vec<Cell>> {
    let mut groups = BTreeMap::<&Decimal, Vec<&Decimal>>::new();
    for (value, group) in values.iter().zip(groups_column) {
        if let (Some(value), Some(group)) = (value, group) {
            groups.entry(group).or_default().push(value);
        }
    }
    let means = groups
        .into_iter()
        .map(|(group, members)| Ok((group, CenteredMean::new(&members)?)))
        .collect::<Result<BTreeMap<_, _>>>()?;
    values
        .iter()
        .zip(groups_column)
        .map(|(value, group)| match (value, group) {
            (Some(value), Some(group)) => q(means[group].deviation(value)).map(Some),
            _ => Ok(None),
        })
        .collect()
}
