use std::collections::VecDeque;

use bigdecimal::Zero;

use super::super::{Cell, Decimal, Result, div};
use super::Update;

pub(super) fn prepare(
    lag: usize,
    values: &VecDeque<Decimal>,
    input: &Cell,
    zero_denominator_fallback: &Cell,
) -> Result<(Cell, Update)> {
    let Some(input) = input else {
        return Ok((None, Update::Lagged(None)));
    };
    let output = if values.len() == lag {
        let old = values.front().expect("positive lag");
        if old.is_zero() {
            zero_denominator_fallback.clone()
        } else {
            Some(div(&((input - old) * Decimal::from(100)), old)?)
        }
    } else {
        None
    };
    Ok((output, Update::Lagged(Some(input.clone()))))
}
