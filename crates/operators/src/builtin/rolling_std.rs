use super::super::{CenteredMean, Decimal, Result, sqrt};

pub(in crate::algebra) fn evaluate(values: &[&Decimal]) -> Result<Decimal> {
    sqrt(&CenteredMean::new(values)?.variance(values)?)
}
