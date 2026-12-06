use crate::{
    AnalyticsError, CycleEventKey, Metric, PositionCycle, UnavailableReason,
    numeric::{MAX_OBSERVATIONS, output},
    position_cycle::{bounded_position_amount, validate_reference},
};
use bigdecimal::{BigDecimal, Zero};
use onlyalpha_domain::numeric::OnlyDecimal;

pub const EXCURSION_CALCULATION_VERSION: &str = "ANALYTICS_EXCURSIONS@1";

/// Coverage of the declared sampling rule as determined by the caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExcursionCoverage {
    Verified,
    Unverified,
}

/// Inclusive event keys and cumulative gross marked PnL extrema in the cycle's currency.
/// A point has identical event keys and equal PnL bounds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExcursionObservation {
    pub start: CycleEventKey,
    pub end: CycleEventKey,
    pub low: OnlyDecimal,
    pub high: OnlyDecimal,
}

/// Interior observations attributed to one cycle using a common event order.
/// The caller certifies source integrity, coverage, pricing and sampling.
#[derive(Clone, Copy, Debug)]
pub struct ExcursionPath<'a> {
    pub cycle: &'a PositionCycle,
    pub source_ref: &'a str,
    pub sampling_basis: &'a str,
    pub coverage: ExcursionCoverage,
    pub observations: &'a [ExcursionObservation],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExcursionPathMetadata {
    pub source_ref: String,
    pub sampling_basis: String,
    pub coverage: ExcursionCoverage,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExcursionReport {
    pub calculation_version: &'static str,
    pub cycle: PositionCycle,
    pub path: Option<ExcursionPathMetadata>,
    pub observation_count: usize,
    /// Non-positive minimum of the gross PnL path and the two fill anchors.
    pub mae: Metric<OnlyDecimal>,
    /// Non-negative maximum of the gross PnL path and the two fill anchors.
    pub mfe: Metric<OnlyDecimal>,
}

/// Calculate excursions over the caller's sampled gross PnL path. The start
/// anchor is zero and the final anchor is the cycle's gross realized PnL.
pub fn analyze_excursions(
    cycle: &PositionCycle,
    gross_realized: Option<&OnlyDecimal>,
    path: Option<&ExcursionPath<'_>>,
) -> Result<ExcursionReport, AnalyticsError> {
    cycle.holding_period_nanos()?;
    let realized = gross_realized.map(bounded_position_amount).transpose()?;
    let extrema = path.map(|path| path_extrema(cycle, path)).transpose()?;
    let (mae, mfe) = match (realized, path.zip(extrema)) {
        (Some(realized), Some((path, (low, high))))
            if path.coverage == ExcursionCoverage::Verified && !path.observations.is_empty() =>
        {
            (
                Metric::Value(output(low.min(realized.clone()))?),
                Metric::Value(output(high.max(realized))?),
            )
        }
        (None, _) => (
            Metric::Unavailable(UnavailableReason::MissingTradePnl),
            Metric::Unavailable(UnavailableReason::MissingTradePnl),
        ),
        _ => (
            Metric::Unavailable(UnavailableReason::MissingExcursionPath),
            Metric::Unavailable(UnavailableReason::MissingExcursionPath),
        ),
    };

    Ok(ExcursionReport {
        calculation_version: EXCURSION_CALCULATION_VERSION,
        cycle: cycle.clone(),
        path: path.map(|path| ExcursionPathMetadata {
            source_ref: path.source_ref.to_owned(),
            sampling_basis: path.sampling_basis.to_owned(),
            coverage: path.coverage,
        }),
        observation_count: path.map_or(0, |path| path.observations.len()),
        mae,
        mfe,
    })
}

fn path_extrema(
    cycle: &PositionCycle,
    path: &ExcursionPath<'_>,
) -> Result<(BigDecimal, BigDecimal), AnalyticsError> {
    if path.cycle != cycle {
        return Err(AnalyticsError::InvalidInput(
            "excursion path cycle mismatch",
        ));
    }
    validate_reference(path.source_ref, "invalid excursion source reference")?;
    validate_reference(path.sampling_basis, "invalid excursion sampling basis")?;
    if path.observations.len() > MAX_OBSERVATIONS {
        return Err(AnalyticsError::InvalidInput(
            "too many excursion observations",
        ));
    }

    let mut low = BigDecimal::zero();
    let mut high = BigDecimal::zero();
    let mut previous_end = cycle.opened;
    for observation in path.observations {
        if observation.start <= previous_end
            || observation.end < observation.start
            || observation.end >= cycle.closed
        {
            return Err(AnalyticsError::InvalidInput(
                "excursion observations must be disjoint and strictly inside the cycle",
            ));
        }
        let observation_low = bounded_position_amount(&observation.low)?;
        let observation_high = bounded_position_amount(&observation.high)?;
        if observation_low > observation_high
            || (observation.start == observation.end && observation_low != observation_high)
        {
            return Err(AnalyticsError::InvalidInput("invalid excursion PnL bounds"));
        }
        low = low.min(observation_low);
        high = high.max(observation_high);
        previous_end = observation.end;
    }
    Ok((low, high))
}

#[cfg(test)]
#[path = "tests/excursions.rs"]
mod tests;
