use crate::{
    AnalyticsError, DrawdownBasis, DrawdownReport, Metric, UnavailableReason,
    drawdown::{DrawdownDepth, worst_drawdown},
    numeric::{MAX_OBSERVATIONS, bounded_input, compound, divide, output, sqrt, work},
};
use bigdecimal::{BigDecimal, One, Signed, Zero};
use onlyalpha_domain::{numeric::OnlyDecimal, value::OnlyCurrency};
use std::num::NonZeroU32;

const YEAR_NANOS: u128 = 365 * 24 * 60 * 60 * 1_000_000_000;
pub const RETURN_CALCULATION_VERSION: &str = "ANALYTICS_RETURNS@1";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PeriodFrequency {
    Fixed { nanos: i128 },
    TradingSession,
    TradingWeek,
    TradingMonth,
}

/// The caller supplies boundaries certified against the trading calendar for
/// trading frequencies. Fixed frequency boundaries are checked against nanos.
pub struct PeriodAxis<'a> {
    pub boundaries: &'a [i128],
    pub frequency: PeriodFrequency,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeriodReturn {
    pub start_nanos: i128,
    pub end_nanos: i128,
    pub simple_return: OnlyDecimal,
}

/// Treatment of distributions in the supplied simple returns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReturnBasis {
    Price,
    Total,
}

/// Caller-supplied identity and methodology of a frozen series.
/// The caller verifies its source and its relationship to the observations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReturnSeriesMetadata {
    pub series_id: String,
    pub source_ref: String,
    pub currency: OnlyCurrency,
    pub basis: ReturnBasis,
    pub cost_basis: String,
}

impl ReturnSeriesMetadata {
    pub(crate) fn validate(&self) -> Result<(), AnalyticsError> {
        for (value, reason) in [
            (&self.series_id, "invalid return series identifier"),
            (&self.source_ref, "invalid return series source reference"),
            (&self.cost_basis, "invalid return series cost basis"),
        ] {
            if value.is_empty() || value.len() > 256 || value.trim() != value {
                return Err(AnalyticsError::InvalidInput(reason));
            }
        }
        Ok(())
    }
}

/// Ordered observations and their frozen-series description.
#[derive(Clone, Copy, Debug)]
pub struct ReturnSeries<'a> {
    pub metadata: &'a ReturnSeriesMetadata,
    pub observations: &'a [PeriodReturn],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReturnSettings {
    pub currency: OnlyCurrency,
    pub periods_per_year: NonZeroU32,
    pub risk_free_per_period: OnlyDecimal,
    pub target_per_period: OnlyDecimal,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PerformanceReport {
    pub calculation_version: &'static str,
    pub frequency: PeriodFrequency,
    pub window: Option<(i128, i128)>,
    pub expected_periods: usize,
    pub sample_count: usize,
    pub settings: ReturnSettings,
    pub total_return: Metric<OnlyDecimal>,
    pub cagr: Metric<OnlyDecimal>,
    pub sharpe: Metric<OnlyDecimal>,
    pub sortino: Metric<OnlyDecimal>,
    pub calmar: Metric<OnlyDecimal>,
    pub omega: Metric<OnlyDecimal>,
    pub investment_drawdown: DrawdownReport,
}

fn duration(start: i128, end: i128) -> Result<u128, AnalyticsError> {
    end.checked_sub(start)
        .filter(|length| *length > 0)
        .and_then(|length| u128::try_from(length).ok())
        .ok_or(AnalyticsError::InvalidInput(
            "non-positive or unrepresentable return interval",
        ))
}

pub(crate) struct AlignedReturn {
    pub(crate) index: usize,
    pub(crate) value: BigDecimal,
}

pub(crate) struct ReturnGrid<'a> {
    boundaries: &'a [i128],
    step: Option<u128>,
    pub(crate) window: Option<(i128, i128)>,
    pub(crate) expected_periods: usize,
    elapsed: u128,
}

impl<'a> ReturnGrid<'a> {
    pub(crate) fn new(
        axis: &PeriodAxis<'a>,
        series_lengths: &[usize],
    ) -> Result<Self, AnalyticsError> {
        let boundaries = axis.boundaries;
        let expected_periods = boundaries.len().saturating_sub(1);
        if expected_periods > MAX_OBSERVATIONS
            || series_lengths
                .iter()
                .any(|length| *length > MAX_OBSERVATIONS)
        {
            return Err(AnalyticsError::InvalidInput("too many return periods"));
        }
        let step = match axis.frequency {
            PeriodFrequency::Fixed { nanos } if nanos > 0 => Some(nanos as u128),
            PeriodFrequency::Fixed { .. } => {
                return Err(AnalyticsError::InvalidInput("non-positive period step"));
            }
            _ => None,
        };
        let window = boundaries.first().copied().zip(boundaries.last().copied());
        let elapsed = if expected_periods == 0 {
            0
        } else {
            let (start, end) = window.expect("nonempty returns have boundaries");
            duration(start, end)?
        };
        Ok(Self {
            boundaries,
            step,
            window,
            expected_periods,
            elapsed,
        })
    }

    pub(crate) fn validate_series(
        &self,
        observations: &[PeriodReturn],
    ) -> Result<Vec<AlignedReturn>, AnalyticsError> {
        let mut periods = observations.iter().peekable();
        let mut validated = Vec::with_capacity(observations.len());
        let total_loss = -BigDecimal::one();
        for (index, interval) in self.boundaries.windows(2).enumerate() {
            let length = duration(interval[0], interval[1])?;
            if self.step.is_some_and(|expected| expected != length) {
                return Err(AnalyticsError::InvalidInput(
                    "period does not match fixed frequency",
                ));
            }
            let Some(observation) = periods.peek() else {
                continue;
            };
            if observation.start_nanos > interval[0] {
                continue;
            }
            if observation.start_nanos != interval[0] || observation.end_nanos != interval[1] {
                return Err(AnalyticsError::InvalidInput(
                    "return does not match its period boundaries",
                ));
            }
            let value = bounded_input(&periods.next().expect("peeked return").simple_return)?;
            if value < total_loss || (value == total_loss && index + 1 != self.expected_periods) {
                return Err(AnalyticsError::InvalidInput(
                    "invalid return or nonterminal total loss",
                ));
            }
            validated.push(AlignedReturn { index, value });
        }
        if periods.next().is_some() {
            return Err(AnalyticsError::InvalidInput(
                "duplicate, unordered or out-of-window return",
            ));
        }
        Ok(validated)
    }

    pub(crate) fn sample_status(&self, sample_count: usize) -> Option<UnavailableReason> {
        if self.expected_periods == 0 {
            Some(UnavailableReason::EmptySample)
        } else if sample_count != self.expected_periods {
            Some(UnavailableReason::MissingPeriods)
        } else {
            None
        }
    }
}

/// Calculate investment performance for a complete sequence of comparable periods.
pub fn analyze_returns(
    axis: PeriodAxis<'_>,
    observations: &[PeriodReturn],
    settings: &ReturnSettings,
) -> Result<PerformanceReport, AnalyticsError> {
    let grid = ReturnGrid::new(&axis, &[observations.len()])?;
    let boundaries = axis.boundaries;
    let count = grid.expected_periods;
    let risk_free = bounded_input(&settings.risk_free_per_period)?;
    let target = bounded_input(&settings.target_per_period)?;
    let one = BigDecimal::one();
    if risk_free < -&one {
        return Err(AnalyticsError::InvalidInput(
            "risk-free return below total loss",
        ));
    }
    let validated = grid.validate_series(observations)?;
    if let Some(reason) = grid.sample_status(validated.len()) {
        return Ok(PerformanceReport {
            calculation_version: RETURN_CALCULATION_VERSION,
            frequency: axis.frequency,
            window: grid.window,
            expected_periods: count,
            sample_count: validated.len(),
            settings: settings.clone(),
            total_return: Metric::Unavailable(reason),
            cagr: Metric::Unavailable(reason),
            sharpe: Metric::Unavailable(reason),
            sortino: Metric::Unavailable(reason),
            calmar: Metric::Unavailable(reason),
            omega: Metric::Unavailable(reason),
            investment_drawdown: DrawdownReport::unavailable(
                DrawdownBasis::InvestmentGrowth,
                reason,
            ),
        });
    }

    let mut wealth = one.clone();
    let mut curve = Vec::with_capacity(count + 1);
    curve.push((boundaries[0], 0, wealth.clone()));
    for observation in &validated {
        let end_index = observation.index + 1;
        wealth = compound(&wealth, &one + &observation.value)?;
        curve.push((boundaries[end_index], end_index as u64, wealth.clone()));
    }
    let drawdown = worst_drawdown(curve)?;
    let depth = match &drawdown.depth {
        Metric::Value(value) if !value.numerator.is_zero() => Some(value),
        _ => None,
    };
    let (cagr, calmar) = annual_metrics(&wealth, grid.elapsed, depth)?;
    let (sharpe, sortino, omega) =
        risk_adjusted(&validated, &risk_free, &target, settings.periods_per_year)?;
    Ok(PerformanceReport {
        calculation_version: RETURN_CALCULATION_VERSION,
        frequency: axis.frequency,
        window: grid.window,
        expected_periods: count,
        sample_count: count,
        settings: settings.clone(),
        total_return: Metric::Value(output(wealth - one)?),
        cagr: Metric::Value(cagr),
        sharpe,
        sortino,
        calmar,
        omega,
        investment_drawdown: drawdown.report(DrawdownBasis::InvestmentGrowth, count + 1)?,
    })
}

fn adjusted_ratio(
    numerator: &BigDecimal,
    denominator: &BigDecimal,
    annual_scale: &BigDecimal,
) -> Result<Metric<OnlyDecimal>, AnalyticsError> {
    if denominator.is_zero() {
        return Ok(Metric::Unavailable(UnavailableReason::ZeroDenominator));
    }
    let annualized = work(numerator * annual_scale)?;
    Ok(Metric::Value(output(divide(&annualized, denominator)?)?))
}

type Ratios = (
    Metric<OnlyDecimal>,
    Metric<OnlyDecimal>,
    Metric<OnlyDecimal>,
);

fn risk_adjusted(
    returns: &[AlignedReturn],
    risk_free: &BigDecimal,
    target: &BigDecimal,
    annual_periods: NonZeroU32,
) -> Result<Ratios, AnalyticsError> {
    let mut sum = BigDecimal::zero();
    let mut squares = BigDecimal::zero();
    let mut gains = BigDecimal::zero();
    let mut losses = BigDecimal::zero();
    let mut downside_squares = BigDecimal::zero();
    for AlignedReturn { value, .. } in returns {
        let excess = work(value - risk_free)?;
        sum = work(sum + &excess)?;
        squares = work(squares + work(&excess * &excess)?)?;
        let relative = work(value - target)?;
        if relative.is_negative() {
            losses = work(losses - &relative)?;
            downside_squares = work(downside_squares + work(&relative * &relative)?)?;
        } else {
            gains = work(gains + relative)?;
        }
    }
    let omega = adjusted_ratio(&gains, &losses, &BigDecimal::one())?;
    if returns.len() < 2 {
        let unavailable = Metric::Unavailable(UnavailableReason::InsufficientSample);
        return Ok((unavailable.clone(), unavailable, omega));
    }
    let count = BigDecimal::from(returns.len() as u64);
    let annual_scale = sqrt(&BigDecimal::from(annual_periods.get()))?;
    // Exact centered sums avoid cancellation after a rounded mean is subtracted.
    let variance_numerator = work(work(&count * squares)? - work(&sum * &sum)?)?;
    let variance_denominator = work(&count * BigDecimal::from((returns.len() - 1) as u64))?;
    let standard_deviation = sqrt(&divide(&variance_numerator, &variance_denominator)?)?;
    let mean_excess = divide(&sum, &count)?;
    let sharpe = adjusted_ratio(&mean_excess, &standard_deviation, &annual_scale)?;

    let downside = sqrt(&divide(&downside_squares, &count)?)?;
    let mean_target_excess = divide(&work(gains - losses)?, &count)?;
    let sortino = adjusted_ratio(&mean_target_excess, &downside, &annual_scale)?;
    Ok((sharpe, sortino, omega))
}

fn publish_annual(
    annual_return: BigDecimal,
    depth: Option<&DrawdownDepth>,
) -> Result<(OnlyDecimal, Metric<OnlyDecimal>), AnalyticsError> {
    let annual_return = work(annual_return)?;
    let calmar = match depth {
        Some(value) => {
            let numerator = work(&annual_return * &value.denominator)?;
            Metric::Value(output(divide(&numerator, &value.numerator)?)?)
        }
        None => Metric::Unavailable(UnavailableReason::ZeroDenominator),
    };
    Ok((output(annual_return)?, calmar))
}

fn annual_metrics(
    wealth: &BigDecimal,
    elapsed: u128,
    depth: Option<&DrawdownDepth>,
) -> Result<(OnlyDecimal, Metric<OnlyDecimal>), AnalyticsError> {
    let one = BigDecimal::one();
    if wealth.is_zero() || elapsed == YEAR_NANOS {
        return publish_annual(wealth - one, depth);
    }
    onlyalpha_operators::algebra::certify_positive_rational_power(
        wealth,
        YEAR_NANOS,
        elapsed,
        |lower, upper| {
            let low = publish_annual(lower - &one, depth).ok()?;
            let high = publish_annual(upper - &one, depth).ok()?;
            (low == high).then_some(low)
        },
    )
    .map_err(|_| AnalyticsError::Numeric("annualized return could not be certified"))
}

#[cfg(test)]
#[path = "tests/returns.rs"]
mod tests;
