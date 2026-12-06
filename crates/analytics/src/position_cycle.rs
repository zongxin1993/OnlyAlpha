use crate::{AnalyticsError, numeric::adjusted_exponent};
use bigdecimal::BigDecimal;
use onlyalpha_domain::{identifiers::OnlyInstrumentId, numeric::OnlyDecimal, value::OnlyCurrency};

const MAX_REFERENCE_BYTES: usize = 256;
const MAX_AMOUNT_INTEGER_DIGITS: i64 = 28;
const MAX_AMOUNT_SCALE: i64 = 64;

/// One event in a common ordering verified by the caller. The sequence
/// distinguishes events at the same instant across the supplied sources.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct CycleEventKey {
    pub unix_nanos: i128,
    pub sequence: u64,
}

/// Owner at the accounting level used to define a position cycle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PositionCycleOwner {
    Account(String),
    StrategyAllocation(String),
}

/// Caller-verified scope of completed position cycles from one frozen run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PositionCycleScope {
    pub source_ref: String,
    pub owner: PositionCycleOwner,
    pub currency: OnlyCurrency,
}

impl PositionCycleScope {
    pub(crate) fn validate(&self) -> Result<(), AnalyticsError> {
        validate_reference(&self.source_ref, "invalid position cycle source reference")?;
        let owner = match &self.owner {
            PositionCycleOwner::Account(owner) | PositionCycleOwner::StrategyAllocation(owner) => {
                owner
            }
        };
        validate_reference(owner, "invalid position cycle owner")
    }
}

/// Caller-verified flat-to-flat cycle, from the first opening fill to the
/// last fill that returned the position to zero.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PositionCycle {
    pub scope: PositionCycleScope,
    pub instrument: OnlyInstrumentId,
    pub cycle_id: String,
    pub opened: CycleEventKey,
    pub closed: CycleEventKey,
}

impl PositionCycle {
    pub(crate) fn holding_period_nanos(&self) -> Result<u128, AnalyticsError> {
        self.scope.validate()?;
        validate_reference(&self.cycle_id, "invalid position cycle identifier")?;
        if self.opened >= self.closed {
            return Err(AnalyticsError::InvalidInput(
                "position cycle requires an opening event before its close",
            ));
        }
        self.closed
            .unix_nanos
            .checked_sub(self.opened.unix_nanos)
            .and_then(|elapsed| u128::try_from(elapsed).ok())
            .ok_or(AnalyticsError::InvalidInput(
                "position cycle duration is not representable",
            ))
    }
}

pub(crate) fn validate_reference(value: &str, reason: &'static str) -> Result<(), AnalyticsError> {
    if value.is_empty() || value.len() > MAX_REFERENCE_BYTES || value.trim() != value {
        return Err(AnalyticsError::InvalidInput(reason));
    }
    Ok(())
}

pub(crate) fn bounded_position_amount(value: &OnlyDecimal) -> Result<BigDecimal, AnalyticsError> {
    // Bound the expansion before parsing, then check the separate magnitude limit.
    value
        .to_bounded_plain_string(
            (MAX_AMOUNT_INTEGER_DIGITS + MAX_AMOUNT_SCALE) as u64,
            MAX_AMOUNT_SCALE,
        )
        .and_then(|value| value.parse().ok())
        .filter(|value| {
            adjusted_exponent(value).is_none_or(|exponent| exponent < MAX_AMOUNT_INTEGER_DIGITS)
        })
        .ok_or(AnalyticsError::InvalidInput(
            "position cycle amount outside input range",
        ))
}

#[cfg(test)]
#[path = "tests/position_cycle.rs"]
mod tests;
