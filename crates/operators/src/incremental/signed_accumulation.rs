use std::cmp::Ordering;

use super::super::{Cell, Decimal, Result, add, bound_recurrence_state, round, sub};
use super::Update;

pub(super) fn prepare(
    prior: Option<&(Decimal, Decimal)>,
    reference: &Cell,
    increment: &Cell,
    seed: &Cell,
) -> Result<(Cell, Update)> {
    let (Some(reference), Some(increment)) = (reference, increment) else {
        return Ok((None, Update::Signed(None)));
    };
    let next = match prior {
        None => {
            let Some(seed) = seed else {
                return Ok((None, Update::Signed(None)));
            };
            round(seed.clone())
        }
        Some((previous, total)) => match reference.cmp(previous) {
            Ordering::Greater => add(total, increment),
            Ordering::Equal => total.clone(),
            Ordering::Less => sub(total, increment),
        },
    };
    Ok((
        Some(next.clone()),
        Update::Signed(Some((reference.clone(), bound_recurrence_state(next)))),
    ))
}
