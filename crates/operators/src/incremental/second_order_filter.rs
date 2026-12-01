use super::super::{
    Cell, Decimal, Error, MAX_COMPOSITION_SCALE, PRECISION, Result, add, mul, validate_decimal,
};
use super::Update;

pub(super) fn prepare(
    prior: Option<&(Decimal, Decimal)>,
    drive: &Cell,
    recent_gain: &Cell,
    older_gain: &Cell,
) -> Result<(Cell, Update)> {
    let (Some(drive), Some(recent_gain), Some(older_gain)) = (drive, recent_gain, older_gain)
    else {
        return Ok((None, Update::SecondOrder(None)));
    };
    let zero = Decimal::from(0);
    let (recent, older) = prior.map_or((&zero, &zero), |(recent, older)| (recent, older));
    let feedback = add(&mul(recent, recent_gain), &mul(older, older_gain));
    let next = add(drive, &feedback).normalized();
    validate_state(&next)?;
    Ok((
        Some(next.clone()),
        Update::SecondOrder(Some((next, recent.clone()))),
    ))
}

pub(super) fn validate_state(value: &Decimal) -> Result<()> {
    validate_decimal(value, MAX_COMPOSITION_SCALE)?;
    if value.digits() > PRECISION {
        return Err(Error::InvalidInputs);
    }
    Ok(())
}
