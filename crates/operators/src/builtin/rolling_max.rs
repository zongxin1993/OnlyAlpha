use super::super::Decimal;

pub(in crate::algebra) fn evaluate(values: &[&Decimal]) -> Decimal {
    (*values.iter().max().expect("nonempty window")).clone()
}

pub(in crate::algebra) fn supersedes(value: &Decimal, previous: &Decimal) -> bool {
    value >= previous
}
