use std::collections::VecDeque;

use super::super::{Cell, Decimal};
use super::Update;

pub(super) fn prepare(lag: usize, values: &VecDeque<Decimal>, input: &Cell) -> (Cell, Update) {
    let Some(input) = input else {
        return (None, Update::Lagged(None));
    };
    let output = if values.len() == lag {
        values.front().cloned()
    } else {
        None
    };
    (output, Update::Lagged(Some(input.clone())))
}
