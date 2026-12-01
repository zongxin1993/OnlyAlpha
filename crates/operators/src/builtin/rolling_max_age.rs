use super::super::Decimal;

/// Includes ties so the selected extreme is the most recent observation.
pub(in crate::algebra) fn supersedes(value: &Decimal, previous: &Decimal) -> bool {
    value >= previous
}
