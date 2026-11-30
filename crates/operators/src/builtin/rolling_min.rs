use super::super::Decimal;

pub(in crate::algebra) fn evaluate(values: &[&Decimal]) -> Decimal {
    (*values.iter().min().expect("nonempty window")).clone()
}
