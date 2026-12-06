use crate::{
    AnalyticsError, Metric, PeriodAxis, PeriodFrequency, ReturnSeries, ReturnSeriesMetadata,
    UnavailableReason,
    numeric::{bounded_input, divide, output, sqrt, work},
    returns::{AlignedReturn, ReturnGrid},
};
use bigdecimal::{BigDecimal, One, Zero};
use onlyalpha_domain::numeric::OnlyDecimal;
use std::{cmp::Ordering, num::NonZeroU32};

pub const BENCHMARK_CALCULATION_VERSION: &str = "ANALYTICS_BENCHMARK@1";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BenchmarkSettings {
    pub periods_per_year: NonZeroU32,
    pub risk_free_per_period: OnlyDecimal,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BenchmarkReport {
    pub calculation_version: &'static str,
    pub frequency: PeriodFrequency,
    pub window: Option<(i128, i128)>,
    pub period_boundaries: Vec<i128>,
    pub expected_periods: usize,
    pub strategy_sample_count: usize,
    pub benchmark_sample_count: usize,
    pub matched_sample_count: usize,
    pub strategy: ReturnSeriesMetadata,
    pub benchmark: ReturnSeriesMetadata,
    pub settings: BenchmarkSettings,
    pub beta: Metric<OnlyDecimal>,
    pub alpha_per_period: Metric<OnlyDecimal>,
    pub alpha_annualized_arithmetic: Metric<OnlyDecimal>,
    pub information_ratio_annualized: Metric<OnlyDecimal>,
}

/// Compare two caller-frozen return series on the same complete period axis.
/// Both series must use the same currency and return basis. A missing period
/// makes the metrics unavailable and leaves the original window in the report.
pub fn analyze_benchmark(
    axis: PeriodAxis<'_>,
    strategy: ReturnSeries<'_>,
    benchmark: ReturnSeries<'_>,
    settings: &BenchmarkSettings,
) -> Result<BenchmarkReport, AnalyticsError> {
    let grid = ReturnGrid::new(
        &axis,
        &[strategy.observations.len(), benchmark.observations.len()],
    )?;
    strategy.metadata.validate()?;
    benchmark.metadata.validate()?;
    if strategy.metadata.currency != benchmark.metadata.currency {
        return Err(AnalyticsError::InvalidInput("benchmark currency mismatch"));
    }
    if strategy.metadata.basis != benchmark.metadata.basis {
        return Err(AnalyticsError::InvalidInput(
            "benchmark return basis mismatch",
        ));
    }
    let risk_free = bounded_input(&settings.risk_free_per_period)?;
    if risk_free < -BigDecimal::one() {
        return Err(AnalyticsError::InvalidInput(
            "risk-free return below total loss",
        ));
    }

    let strategy_returns = grid.validate_series(strategy.observations)?;
    let benchmark_returns = grid.validate_series(benchmark.observations)?;
    let matched_sample_count = count_matches(&strategy_returns, &benchmark_returns);
    let reason = grid
        .sample_status(matched_sample_count)
        .or_else(|| (matched_sample_count < 2).then_some(UnavailableReason::InsufficientSample));
    let metrics = match reason {
        Some(reason) => BenchmarkMetrics::unavailable(reason),
        None => calculate_metrics(
            &strategy_returns,
            &benchmark_returns,
            &risk_free,
            settings.periods_per_year,
        )?,
    };
    Ok(BenchmarkReport {
        calculation_version: BENCHMARK_CALCULATION_VERSION,
        frequency: axis.frequency,
        window: grid.window,
        period_boundaries: axis.boundaries.to_vec(),
        expected_periods: grid.expected_periods,
        strategy_sample_count: strategy_returns.len(),
        benchmark_sample_count: benchmark_returns.len(),
        matched_sample_count,
        strategy: strategy.metadata.clone(),
        benchmark: benchmark.metadata.clone(),
        settings: settings.clone(),
        beta: metrics.beta,
        alpha_per_period: metrics.alpha_per_period,
        alpha_annualized_arithmetic: metrics.alpha_annualized_arithmetic,
        information_ratio_annualized: metrics.information_ratio_annualized,
    })
}

fn count_matches(mut strategy: &[AlignedReturn], mut benchmark: &[AlignedReturn]) -> usize {
    let mut count = 0;
    while let (Some(left), Some(right)) = (strategy.first(), benchmark.first()) {
        match left.index.cmp(&right.index) {
            Ordering::Less => strategy = &strategy[1..],
            Ordering::Equal => {
                count += 1;
                strategy = &strategy[1..];
                benchmark = &benchmark[1..];
            }
            Ordering::Greater => benchmark = &benchmark[1..],
        }
    }
    count
}

struct BenchmarkMetrics {
    beta: Metric<OnlyDecimal>,
    alpha_per_period: Metric<OnlyDecimal>,
    alpha_annualized_arithmetic: Metric<OnlyDecimal>,
    information_ratio_annualized: Metric<OnlyDecimal>,
}

impl BenchmarkMetrics {
    fn unavailable(reason: UnavailableReason) -> Self {
        Self {
            beta: Metric::Unavailable(reason),
            alpha_per_period: Metric::Unavailable(reason),
            alpha_annualized_arithmetic: Metric::Unavailable(reason),
            information_ratio_annualized: Metric::Unavailable(reason),
        }
    }
}

#[derive(Default)]
struct Moments {
    strategy_sum: BigDecimal,
    benchmark_sum: BigDecimal,
    benchmark_squares: BigDecimal,
    cross_products: BigDecimal,
    active_sum: BigDecimal,
    active_squares: BigDecimal,
}

fn calculate_metrics(
    strategy: &[AlignedReturn],
    benchmark: &[AlignedReturn],
    risk_free: &BigDecimal,
    periods_per_year: NonZeroU32,
) -> Result<BenchmarkMetrics, AnalyticsError> {
    let mut moments = Moments::default();
    // The caller has verified that both inputs cover every interval in order.
    // Bounded decimal inputs keep exact accumulation and temporary products bounded.
    for (strategy, benchmark) in strategy.iter().zip(benchmark) {
        let strategy_excess = &strategy.value - risk_free;
        let benchmark_excess = &benchmark.value - risk_free;
        let active = &strategy.value - &benchmark.value;
        moments.strategy_sum += &strategy_excess;
        moments.benchmark_sum += &benchmark_excess;
        moments.benchmark_squares += &benchmark_excess * &benchmark_excess;
        moments.cross_products += &strategy_excess * &benchmark_excess;
        moments.active_sum += &active;
        moments.active_squares += &active * &active;
    }

    let count = BigDecimal::from(strategy.len() as u64);
    let annual_periods = BigDecimal::from(periods_per_year.get());
    let mut metrics = BenchmarkMetrics::unavailable(UnavailableReason::ZeroDenominator);
    let benchmark_variance =
        work(&count * moments.benchmark_squares - &moments.benchmark_sum * &moments.benchmark_sum)?;
    if !benchmark_variance.is_zero() {
        let covariance =
            work(&count * moments.cross_products - &moments.strategy_sum * &moments.benchmark_sum)?;
        // Evaluate the intercept with the exact covariance/variance fraction.
        let alpha_numerator =
            work(moments.strategy_sum * &benchmark_variance - &covariance * moments.benchmark_sum)?;
        let alpha_denominator = work(&count * &benchmark_variance)?;
        let annual_alpha_numerator = work(&alpha_numerator * &annual_periods)?;
        metrics.beta = published_ratio(&covariance, &benchmark_variance)?;
        metrics.alpha_per_period = published_ratio(&alpha_numerator, &alpha_denominator)?;
        metrics.alpha_annualized_arithmetic =
            published_ratio(&annual_alpha_numerator, &alpha_denominator)?;
    }

    let active_variance =
        work(&count * moments.active_squares - &moments.active_sum * &moments.active_sum)?;
    if !active_variance.is_zero() {
        let sample_denominator = &count * BigDecimal::from((strategy.len() - 1) as u64);
        let tracking_error = sqrt(&divide(&active_variance, &sample_denominator)?)?;
        let active_mean = divide(&moments.active_sum, &count)?;
        let annualized_mean = work(active_mean * sqrt(&annual_periods)?)?;
        metrics.information_ratio_annualized = published_ratio(&annualized_mean, &tracking_error)?;
    }
    Ok(metrics)
}

fn published_ratio(
    numerator: &BigDecimal,
    denominator: &BigDecimal,
) -> Result<Metric<OnlyDecimal>, AnalyticsError> {
    Ok(Metric::Value(output(divide(numerator, denominator)?)?))
}

#[cfg(test)]
#[path = "tests/benchmark.rs"]
mod tests;
