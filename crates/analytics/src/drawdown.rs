use crate::{
    AnalyticsError, Metric, UnavailableReason,
    numeric::{MAX_OBSERVATIONS, bounded_input, divide, output, work},
};
use bigdecimal::{BigDecimal, One, Zero};
use onlyalpha_domain::numeric::OnlyDecimal;

pub const DRAWDOWN_CALCULATION_VERSION: &str = "ANALYTICS_DRAWDOWN@1";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DrawdownBasis {
    RawEquity,
    InvestmentGrowth,
}

/// One ordered observation of raw account or strategy equity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EquityPoint {
    pub time_nanos: i128,
    pub sequence: u64,
    pub equity: OnlyDecimal,
}

/// Identifies an observation even when several observations share a timestamp.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DrawdownObservation {
    pub time_nanos: i128,
    pub sequence: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DrawdownInterval {
    pub peak: DrawdownObservation,
    pub trough: DrawdownObservation,
    pub recovery: Option<DrawdownObservation>,
    /// Peak to recovery, or to the last observation if still open.
    pub duration_nanos: i128,
    /// Trough to the first recovery observation.
    pub recovery_time_nanos: Option<i128>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DrawdownReport {
    pub calculation_version: &'static str,
    pub basis: DrawdownBasis,
    pub observation_count: usize,
    /// Signed fractional loss from a positive high-water mark.
    pub maximum_drawdown: Metric<OnlyDecimal>,
    pub interval: Option<DrawdownInterval>,
}

impl DrawdownReport {
    pub(crate) fn unavailable(basis: DrawdownBasis, reason: UnavailableReason) -> Self {
        Self {
            calculation_version: DRAWDOWN_CALCULATION_VERSION,
            basis,
            observation_count: 0,
            maximum_drawdown: Metric::Unavailable(reason),
            interval: None,
        }
    }
}

/// Measure raw equity drawdown. Equity increases from cash flows remain in this path.
pub fn analyze_equity(points: &[EquityPoint]) -> Result<DrawdownReport, AnalyticsError> {
    if points.len() > MAX_OBSERVATIONS {
        return Err(AnalyticsError::InvalidInput("too many equity observations"));
    }
    let points = points
        .iter()
        .map(|point| {
            Ok((
                point.time_nanos,
                point.sequence,
                bounded_input(&point.equity)?,
            ))
        })
        .collect::<Result<Vec<_>, AnalyticsError>>()?;
    let count = points.len();
    worst_drawdown(points)?.report(DrawdownBasis::RawEquity, count)
}

pub(crate) struct DrawdownDepth {
    pub(crate) numerator: BigDecimal,
    pub(crate) denominator: BigDecimal,
}

pub(crate) struct ExactDrawdown {
    pub(crate) depth: Metric<DrawdownDepth>,
    interval: Option<DrawdownInterval>,
}

impl ExactDrawdown {
    pub(crate) fn report(
        &self,
        basis: DrawdownBasis,
        observation_count: usize,
    ) -> Result<DrawdownReport, AnalyticsError> {
        let maximum_drawdown = match &self.depth {
            Metric::Value(depth) => {
                let magnitude = divide(&depth.numerator, &depth.denominator)?;
                Metric::Value(output(-magnitude)?)
            }
            Metric::Unavailable(reason) => Metric::Unavailable(*reason),
        };
        Ok(DrawdownReport {
            calculation_version: DRAWDOWN_CALCULATION_VERSION,
            basis,
            observation_count,
            maximum_drawdown,
            interval: self.interval.clone(),
        })
    }
}

struct Observation {
    id: DrawdownObservation,
    equity: BigDecimal,
}

struct Candidate {
    depth: DrawdownDepth,
    peak: DrawdownObservation,
    trough: DrawdownObservation,
    recovery: Option<DrawdownObservation>,
}

fn keep_deeper(
    best: &mut Option<Candidate>,
    peak: &Observation,
    trough: Observation,
    recovery: Option<DrawdownObservation>,
) -> Result<(), AnalyticsError> {
    let numerator = work(&peak.equity - &trough.equity)?;
    // Compare the exact fractions before rounding either drawdown for output.
    let deeper = if let Some(old) = best.as_ref() {
        work(&numerator * &old.depth.denominator)? > work(&old.depth.numerator * &peak.equity)?
    } else {
        true
    };
    if deeper {
        *best = Some(Candidate {
            depth: DrawdownDepth {
                numerator,
                denominator: peak.equity.clone(),
            },
            peak: peak.id,
            trough: trough.id,
            recovery,
        });
    }
    Ok(())
}

fn elapsed(start: DrawdownObservation, end: DrawdownObservation) -> Result<i128, AnalyticsError> {
    end.time_nanos
        .checked_sub(start.time_nanos)
        .ok_or(AnalyticsError::Numeric("drawdown time difference overflow"))
}

pub(crate) fn worst_drawdown(
    points: impl IntoIterator<Item = (i128, u64, BigDecimal)>,
) -> Result<ExactDrawdown, AnalyticsError> {
    let mut peak: Option<Observation> = None;
    let mut trough: Option<Observation> = None;
    let mut best = None;
    let mut last: Option<DrawdownObservation> = None;
    let zero = BigDecimal::zero();
    for (time_nanos, sequence, equity) in points {
        let id = DrawdownObservation {
            time_nanos,
            sequence,
        };
        if last.is_some_and(|old| time_nanos < old.time_nanos || sequence <= old.sequence) {
            return Err(AnalyticsError::InvalidInput(
                "invalid equity observation order",
            ));
        }
        last = Some(id);
        if let Some(current_peak) = &peak {
            if equity < current_peak.equity {
                if trough.as_ref().is_none_or(|old| equity < old.equity) {
                    trough = Some(Observation { id, equity });
                }
                continue;
            }
            if let Some(trough) = trough.take() {
                keep_deeper(&mut best, current_peak, trough, Some(id))?;
            }
        }
        if equity > zero {
            peak = Some(Observation { id, equity });
        }
    }
    let Some(last) = last else {
        return Ok(ExactDrawdown {
            depth: Metric::Unavailable(UnavailableReason::EmptySample),
            interval: None,
        });
    };
    let Some(peak) = peak else {
        return Ok(ExactDrawdown {
            depth: Metric::Unavailable(UnavailableReason::NoPositiveBasis),
            interval: None,
        });
    };
    if let Some(trough) = trough {
        keep_deeper(&mut best, &peak, trough, None)?;
    }
    let Some(best) = best else {
        return Ok(ExactDrawdown {
            depth: Metric::Value(DrawdownDepth {
                numerator: zero,
                denominator: BigDecimal::one(),
            }),
            interval: None,
        });
    };
    let duration_nanos = elapsed(best.peak, best.recovery.unwrap_or(last))?;
    let recovery_time_nanos = best
        .recovery
        .map(|end| elapsed(best.trough, end))
        .transpose()?;
    Ok(ExactDrawdown {
        depth: Metric::Value(best.depth),
        interval: Some(DrawdownInterval {
            peak: best.peak,
            trough: best.trough,
            recovery: best.recovery,
            duration_nanos,
            recovery_time_nanos,
        }),
    })
}

#[cfg(test)]
#[path = "tests/drawdown.rs"]
mod tests;
