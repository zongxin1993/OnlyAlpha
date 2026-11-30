use super::super::{CenteredMean, Decimal, Result};

pub(in crate::algebra) fn evaluate(values: &[&Decimal]) -> Result<Decimal> {
    CenteredMean::new(values)?.variance(values)
}
