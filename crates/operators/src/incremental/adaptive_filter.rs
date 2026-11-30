use super::super::{Cell, Error, Result, add, bound_recurrence_state, mul, round, sub};
use super::Update;

pub(super) fn prepare(
    prior: &Cell,
    input: &Cell,
    gain: &Cell,
    seed: &Cell,
) -> Result<(Cell, Update)> {
    let (Some(input), Some(gain), Some(previous)) = (input, gain, prior.as_ref().or(seed.as_ref()))
    else {
        return Ok((None, Update::Geometric(None)));
    };
    if *gain < 0 || *gain > 1 {
        return Err(Error::InvalidInputs);
    }
    let next = if *gain == 1 {
        round(input.clone())
    } else {
        add(previous, &mul(&sub(input, previous), gain))
    };
    Ok((
        Some(next.clone()),
        Update::Geometric(Some(bound_recurrence_state(next))),
    ))
}
