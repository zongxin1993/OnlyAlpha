use super::super::Decimal;

pub(in crate::algebra) fn evaluate(values: &[&Decimal]) -> Decimal {
    Decimal::from((super::extremum_index(values, |current, best| current > best) + 1) as u64)
}
