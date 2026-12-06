use crate::{
    AnalyticsError, Metric, PeriodAxis, PeriodFrequency, ReturnSeries, ReturnSeriesMetadata,
    UnavailableReason,
    numeric::{bounded_input, divide, output},
    returns::{AlignedReturn, ReturnGrid},
};
use bigdecimal::{BigDecimal, One, ToPrimitive, Zero};
use onlyalpha_domain::numeric::OnlyDecimal;

pub const TAIL_RISK_CALCULATION_VERSION: &str = "ANALYTICS_TAIL_RISK@1";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TailRiskSettings {
    /// Historical confidence level in the open interval (0.5, 1).
    pub confidence: OnlyDecimal,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TailRiskReport {
    pub calculation_version: &'static str,
    pub frequency: PeriodFrequency,
    pub window: Option<(i128, i128)>,
    pub period_boundaries: Vec<i128>,
    pub expected_periods: usize,
    pub sample_count: usize,
    pub strategy: ReturnSeriesMetadata,
    pub settings: TailRiskSettings,
    /// Empirical inverse CDF of signed one-period losses.
    pub value_at_risk: Metric<OnlyDecimal>,
    /// Mean signed loss in the worst 1 - confidence mass, including fractional weight.
    pub conditional_value_at_risk: Metric<OnlyDecimal>,
    /// Ratio of absolute upper and lower Type 7 return quantiles.
    pub tail_ratio: Metric<OnlyDecimal>,
}

/// Calculate historical one-period tail metrics over a complete return series.
pub fn analyze_tail_risk(
    axis: PeriodAxis<'_>,
    strategy: ReturnSeries<'_>,
    settings: &TailRiskSettings,
) -> Result<TailRiskReport, AnalyticsError> {
    let grid = ReturnGrid::new(&axis, &[strategy.observations.len()])?;
    strategy.metadata.validate()?;
    let confidence = bounded_input(&settings.confidence)?;
    let one = BigDecimal::one();
    if confidence <= BigDecimal::new(5.into(), 1) || confidence >= one {
        return Err(AnalyticsError::InvalidInput(
            "tail confidence must be greater than 0.5 and less than 1",
        ));
    }

    let mut observations = grid.validate_series(strategy.observations)?;
    let sample_count = observations.len();
    let lower_probability = &one - &confidence;
    let tail_mass = &lower_probability * BigDecimal::from(sample_count as u64);
    let reason = grid.sample_status(sample_count).or_else(|| {
        (sample_count < 2 || tail_mass < one).then_some(UnavailableReason::InsufficientSample)
    });
    let (value_at_risk, conditional_value_at_risk, tail_ratio) = match reason {
        Some(reason) => (
            Metric::Unavailable(reason),
            Metric::Unavailable(reason),
            Metric::Unavailable(reason),
        ),
        None => {
            observations.sort_unstable_by(|left, right| left.value.cmp(&right.value));
            let (whole, fraction) = split_rank(&tail_mass)?;
            // In ascending returns, floor(n * (1 - c)) is the zero-based
            // rank of the return at the ceil(n * c)-th smallest loss.
            let boundary_return = &observations[whole].value;
            let worst_returns = observations[..whole]
                .iter()
                .fold(BigDecimal::zero(), |sum, observation| {
                    sum + &observation.value
                });
            let weighted_losses = -(worst_returns + boundary_return * fraction);
            let var = output(-boundary_return)?;
            let cvar = output(divide(&weighted_losses, &tail_mass)?)?;
            let lower = type_7_quantile(&observations, &lower_probability)?.abs();
            let ratio = if lower.is_zero() {
                Metric::Unavailable(UnavailableReason::ZeroDenominator)
            } else {
                let upper = type_7_quantile(&observations, &confidence)?.abs();
                Metric::Value(output(divide(&upper, &lower)?)?)
            };
            (Metric::Value(var), Metric::Value(cvar), ratio)
        }
    };

    Ok(TailRiskReport {
        calculation_version: TAIL_RISK_CALCULATION_VERSION,
        frequency: axis.frequency,
        window: grid.window,
        period_boundaries: axis.boundaries.to_vec(),
        expected_periods: grid.expected_periods,
        sample_count,
        strategy: strategy.metadata.clone(),
        settings: settings.clone(),
        value_at_risk,
        conditional_value_at_risk,
        tail_ratio,
    })
}

// Ranks are positive finite decimals bounded by the validated sample count.
fn split_rank(position: &BigDecimal) -> Result<(usize, BigDecimal), AnalyticsError> {
    let whole = position
        .to_usize()
        .ok_or(AnalyticsError::Numeric("tail rank outside index range"))?;
    Ok((whole, position - BigDecimal::from(whole as u64)))
}

fn type_7_quantile(
    sorted: &[AlignedReturn],
    probability: &BigDecimal,
) -> Result<BigDecimal, AnalyticsError> {
    // Both probabilities are strictly between zero and one, so the
    // truncated index always has a successor in this complete sample.
    let position = probability * BigDecimal::from((sorted.len() - 1) as u64);
    let (index, fraction) = split_rank(&position)?;
    let lower = &sorted[index].value;
    let upper = &sorted[index + 1].value;
    Ok(lower + (upper - lower) * fraction)
}

#[cfg(test)]
#[path = "tests/tail_risk.rs"]
mod tests;
