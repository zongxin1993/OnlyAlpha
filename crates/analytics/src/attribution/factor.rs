use super::{
    AttributionAssetReturn, AttributionCashReturn, AttributionCoverage, AttributionCut,
    AttributionHoldings, AttributionHoldingsInput, AttributionPeriod, AttributionPortfolioScope,
    AttributionPublication, PreparedSide, prepare_holdings, validate_initial_visibility,
};
use crate::{
    AnalyticsError, CycleEventKey, Metric, UnavailableReason,
    numeric::{MAX_OBSERVATIONS, bounded_amount},
    position_cycle::validate_reference,
};
use bigdecimal::{BigDecimal, Zero};
use onlyalpha_domain::{identifiers::OnlyInstrumentId, numeric::OnlyDecimal, value::OnlyCurrency};
use std::collections::BTreeMap;

pub const FACTOR_ATTRIBUTION_VERSION: &str = "ANALYTICS_FACTOR_ATTRIBUTION@1";
const MAX_FACTORS: usize = 512;

/// Frozen model identity and its return currency, verified by the caller.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttributionFactorModel {
    pub model_id: String,
    pub version: String,
    pub source_ref: String,
    pub currency: OnlyCurrency,
}

/// Factor identity and the model's unit of exposure to that factor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttributionFactorDefinition {
    pub factor_id: String,
    pub exposure_unit: String,
}

/// Effective and first-known event keys in the common ordering of the period.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttributionExposureTiming {
    pub start: AttributionCut,
    pub effective_at: CycleEventKey,
    pub known_at: CycleEventKey,
}

/// A security's exposure to one factor in the caller-verified model unit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttributionFactorExposure {
    pub model: AttributionFactorModel,
    pub instrument: OnlyInstrumentId,
    pub factor_id: String,
    pub exposure_unit: String,
    pub source_ref: String,
    /// Missing timing means comparability at the exact opening cut is unproven.
    pub timing: Option<AttributionExposureTiming>,
    pub value: OnlyDecimal,
}

/// Unit declared on the submitted realized factor return.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttributionFactorReturnUnit {
    /// Simple return per one declared exposure unit. One represents 100%.
    DecimalSimpleReturn,
    PercentagePoints,
    BasisPoints,
}

/// Realized factor return for the same frozen model and complete period.
/// The caller must convert percentage points and basis points before submitting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttributionFactorReturn {
    pub model: AttributionFactorModel,
    pub factor_id: String,
    pub exposure_unit: String,
    pub source_ref: String,
    pub period: AttributionPeriod,
    pub known_at: CycleEventKey,
    pub unit: AttributionFactorReturnUnit,
    pub value: OnlyDecimal,
}

/// Both holdings sides use the same model, exposure matrix and realized returns.
pub struct FactorAttributionInput<'a> {
    pub holdings: &'a AttributionHoldingsInput<'a>,
    pub model: &'a AttributionFactorModel,
    pub factors: &'a [AttributionFactorDefinition],
    pub exposures: &'a [AttributionFactorExposure],
    pub factor_returns: &'a [AttributionFactorReturn],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FactorAttributionAmounts {
    pub portfolio: Metric<OnlyDecimal>,
    pub benchmark: Metric<OnlyDecimal>,
    pub active: Metric<OnlyDecimal>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FactorAttributionRow<'a> {
    pub factor: &'a AttributionFactorDefinition,
    pub exposure: FactorAttributionAmounts,
    pub contribution: FactorAttributionAmounts,
    pub factor_return: Option<&'a AttributionFactorReturn>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FactorAttributionSide<'a> {
    pub scope: &'a AttributionPortfolioScope,
    pub coverage: AttributionCoverage,
    pub total_value: &'a OnlyDecimal,
    pub cash_value: Option<&'a OnlyDecimal>,
    pub cash_return: Option<&'a AttributionCashReturn>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FactorAttributionReport<'a> {
    pub calculation_version: &'static str,
    pub period: &'a AttributionPeriod,
    pub model: &'a AttributionFactorModel,
    pub portfolio: FactorAttributionSide<'a>,
    pub benchmark: Option<FactorAttributionSide<'a>>,
    pub asset_returns: Vec<&'a AttributionAssetReturn>,
    pub exposures: Vec<&'a AttributionFactorExposure>,
    pub rows: Vec<FactorAttributionRow<'a>>,
    pub static_return: FactorAttributionAmounts,
    pub model_residual: FactorAttributionAmounts,
}

type Numerator = Result<BigDecimal, UnavailableReason>;

struct Numerators {
    portfolio: Numerator,
    benchmark: Option<Numerator>,
}

impl Numerators {
    fn from_holdings(
        portfolio: &PreparedSide,
        benchmark: Option<&PreparedSide>,
        calculate: impl Fn(&PreparedSide) -> Numerator,
    ) -> Self {
        Self {
            portfolio: calculate(portfolio),
            benchmark: benchmark.map(calculate),
        }
    }

    fn publish(
        &self,
        portfolio: &PreparedSide,
        benchmark: Option<&PreparedSide>,
    ) -> Result<FactorAttributionAmounts, AnalyticsError> {
        let (benchmark, active) = match self.benchmark.as_ref().zip(benchmark) {
            Some((value, side)) => (
                publish_numerator(value, side)?,
                publish_difference(&self.portfolio, portfolio, value, side)?,
            ),
            None => (
                Metric::Unavailable(UnavailableReason::MissingAttributionBenchmark),
                Metric::Unavailable(UnavailableReason::MissingAttributionBenchmark),
            ),
        };
        Ok(FactorAttributionAmounts {
            portfolio: publish_numerator(&self.portfolio, portfolio)?,
            benchmark,
            active,
        })
    }
}

/// Apply the frozen linear model to single-period, opening holdings.
/// Cash contributes to the static return and has no exposure rows. Model residuals
/// compare static holdings returns with the exact sum of the model contributions.
pub fn analyze_factor_attribution<'a>(
    input: &FactorAttributionInput<'a>,
) -> Result<FactorAttributionReport<'a>, AnalyticsError> {
    analyze_factors(input, AttributionPublication::Strict)
}

/// Publish independently calculable model metrics when an individual output
/// exceeds the publication bound. Input validation and other numerical errors
/// are the same as in `analyze_factor_attribution`.
pub fn analyze_factor_attribution_partial<'a>(
    input: &FactorAttributionInput<'a>,
) -> Result<FactorAttributionReport<'a>, AnalyticsError> {
    analyze_factors(input, AttributionPublication::Partial)
}

fn analyze_factors<'a>(
    input: &FactorAttributionInput<'a>,
    publication: AttributionPublication,
) -> Result<FactorAttributionReport<'a>, AnalyticsError> {
    validate_sizes(input)?;
    validate_model(input.model, &input.holdings.period)?;
    let (portfolio, benchmark) = prepare_holdings(input.holdings, publication)?;
    let benchmark = benchmark.as_ref();
    let mut factors = BTreeMap::new();
    for factor in input.factors {
        validate_reference(&factor.factor_id, "invalid attribution factor identifier")?;
        validate_reference(
            &factor.exposure_unit,
            "invalid attribution factor exposure unit",
        )?;
        if factors.insert(factor.factor_id.as_str(), factor).is_some() {
            return Err(AnalyticsError::InvalidInput(
                "duplicate attribution factor identifier",
            ));
        }
    }
    let factor_returns = validate_factor_returns(input, &factors)?;
    let exposures = validate_exposures(input, &factors, &portfolio, benchmark)?;

    let mut rows = Vec::with_capacity(factors.len());
    let mut sum = Numerators::from_holdings(&portfolio, benchmark, |_| Ok(BigDecimal::zero()));
    for (id, factor) in factors {
        let exposure = Numerators::from_holdings(&portfolio, benchmark, |side| {
            weighted_exposure(side, exposures.get(id))
        });
        let factor_return = factor_returns.get(id);
        let contribution = Numerators {
            portfolio: contribution(&exposure.portfolio, factor_return),
            benchmark: exposure
                .benchmark
                .as_ref()
                .map(|value| contribution(value, factor_return)),
        };
        accumulate(&mut sum.portfolio, &contribution.portfolio);
        if let Some((sum, value)) = sum.benchmark.as_mut().zip(contribution.benchmark.as_ref()) {
            accumulate(sum, value);
        }
        rows.push(FactorAttributionRow {
            factor,
            exposure: exposure.publish(&portfolio, benchmark)?,
            contribution: contribution.publish(&portfolio, benchmark)?,
            factor_return: factor_return.map(|(row, _)| *row),
        });
    }

    let holdings_return = Numerators::from_holdings(&portfolio, benchmark, |side| {
        if !side.weights_complete {
            return Err(UnavailableReason::MissingAttributionCoverage);
        }
        side.return_numerator
            .clone()
            .ok_or(UnavailableReason::MissingAttributionReturn)
    });
    let residual = Numerators {
        portfolio: residual(&holdings_return.portfolio, &sum.portfolio),
        benchmark: holdings_return
            .benchmark
            .as_ref()
            .zip(sum.benchmark.as_ref())
            .map(|(holdings, factors)| residual(holdings, factors)),
    };
    let mut asset_returns: Vec<_> = input.holdings.asset_returns.iter().collect();
    asset_returns.sort_unstable_by_key(|&row| {
        (
            row.instrument.symbol().value(),
            row.instrument.venue().value(),
        )
    });

    Ok(FactorAttributionReport {
        calculation_version: FACTOR_ATTRIBUTION_VERSION,
        period: &input.holdings.period,
        model: input.model,
        portfolio: side_evidence(&input.holdings.portfolio),
        benchmark: input.holdings.benchmark.as_ref().map(side_evidence),
        asset_returns,
        exposures: exposures
            .values()
            .flat_map(|rows| rows.values().map(|(row, _)| *row))
            .collect(),
        rows,
        static_return: holdings_return.publish(&portfolio, benchmark)?,
        model_residual: residual.publish(&portfolio, benchmark)?,
    })
}

fn validate_sizes(input: &FactorAttributionInput<'_>) -> Result<(), AnalyticsError> {
    if input.factors.is_empty() || input.factors.len() > MAX_FACTORS {
        return Err(AnalyticsError::InvalidInput(
            "invalid attribution factor count",
        ));
    }
    if input.factor_returns.len() > input.factors.len() {
        return Err(AnalyticsError::InvalidInput(
            "too many attribution factor returns",
        ));
    }
    let portfolio_assets = input.holdings.portfolio.positions.len();
    let benchmark_assets = input
        .holdings
        .benchmark
        .as_ref()
        .map_or(0, |side| side.positions.len());
    let required = portfolio_assets
        .checked_add(benchmark_assets)
        .and_then(|assets| assets.checked_mul(input.factors.len()));
    if input.exposures.len() > MAX_OBSERVATIONS
        || required.is_none_or(|cells| cells > MAX_OBSERVATIONS)
    {
        return Err(AnalyticsError::InvalidInput(
            "attribution factor exposure matrix is too large",
        ));
    }
    Ok(())
}

fn validate_model(
    model: &AttributionFactorModel,
    period: &AttributionPeriod,
) -> Result<(), AnalyticsError> {
    validate_reference(
        &model.model_id,
        "invalid attribution factor model identifier",
    )?;
    validate_reference(&model.version, "invalid attribution factor model version")?;
    validate_reference(&model.source_ref, "invalid attribution factor model source")?;
    if model.currency != period.currency {
        return Err(AnalyticsError::InvalidInput(
            "attribution factor model currency mismatch",
        ));
    }
    Ok(())
}

type FactorReturns<'a> = BTreeMap<&'a str, (&'a AttributionFactorReturn, BigDecimal)>;
type InstrumentExposures<'a> = BTreeMap<String, (&'a AttributionFactorExposure, BigDecimal)>;
type FactorExposures<'a> = BTreeMap<&'a str, InstrumentExposures<'a>>;

fn validate_factor_returns<'a>(
    input: &FactorAttributionInput<'a>,
    factors: &BTreeMap<&str, &AttributionFactorDefinition>,
) -> Result<FactorReturns<'a>, AnalyticsError> {
    let mut values = BTreeMap::new();
    for row in input.factor_returns {
        let id = row.factor_id.as_str();
        if row.model != *input.model
            || factors
                .get(id)
                .is_none_or(|factor| factor.exposure_unit != row.exposure_unit)
            || row.unit != AttributionFactorReturnUnit::DecimalSimpleReturn
            || row.period != input.holdings.period
            || row.known_at < input.holdings.period.end.key
        {
            return Err(AnalyticsError::InvalidInput(
                "attribution factor return evidence mismatch",
            ));
        }
        validate_reference(&row.source_ref, "invalid attribution factor return source")?;
        let value = bounded_amount(&row.value, "attribution factor return outside input range")?;
        if values.insert(id, (row, value)).is_some() {
            return Err(AnalyticsError::InvalidInput(
                "duplicate attribution factor return",
            ));
        }
    }
    Ok(values)
}

fn validate_exposures<'a>(
    input: &FactorAttributionInput<'a>,
    factors: &BTreeMap<&str, &AttributionFactorDefinition>,
    portfolio: &PreparedSide,
    benchmark: Option<&PreparedSide>,
) -> Result<FactorExposures<'a>, AnalyticsError> {
    let mut values = FactorExposures::new();
    for row in input.exposures {
        let id = row.factor_id.as_str();
        let instrument = row.instrument.to_string();
        if row.model != *input.model
            || factors
                .get(id)
                .is_none_or(|factor| factor.exposure_unit != row.exposure_unit)
            || (!portfolio.positions.contains_key(&instrument)
                && benchmark.is_none_or(|side| !side.positions.contains_key(&instrument)))
        {
            return Err(AnalyticsError::InvalidInput(
                "attribution factor exposure evidence mismatch",
            ));
        }
        validate_reference(
            &row.source_ref,
            "invalid attribution factor exposure source",
        )?;
        let value = bounded_amount(
            &row.value,
            "attribution factor exposure outside input range",
        )?;
        if let Some(timing) = &row.timing {
            validate_initial_visibility(
                &input.holdings.period,
                &timing.start,
                timing.effective_at,
                timing.known_at,
            )?;
        }
        if values
            .entry(id)
            .or_default()
            .insert(instrument, (row, value))
            .is_some()
        {
            return Err(AnalyticsError::InvalidInput(
                "duplicate attribution factor exposure",
            ));
        }
    }
    Ok(values)
}

fn weighted_exposure(
    side: &PreparedSide,
    exposures: Option<&InstrumentExposures<'_>>,
) -> Numerator {
    if !side.weights_complete {
        return Err(UnavailableReason::MissingAttributionCoverage);
    }
    let mut numerator = BigDecimal::zero();
    for (instrument, position) in &side.positions {
        let (_, exposure) = exposures
            .and_then(|rows| rows.get(instrument))
            .filter(|(row, _)| row.timing.is_some())
            .ok_or(UnavailableReason::MissingAttributionExposure)?;
        numerator += &position.value * exposure;
    }
    Ok(numerator)
}

fn contribution(
    exposure: &Numerator,
    factor_return: Option<&(&AttributionFactorReturn, BigDecimal)>,
) -> Numerator {
    let exposure = exposure.as_ref().map_err(|reason| *reason)?;
    let (_, factor_return) =
        factor_return.ok_or(UnavailableReason::MissingAttributionFactorReturn)?;
    Ok(exposure * factor_return)
}

fn accumulate(sum: &mut Numerator, value: &Numerator) {
    if let Ok(total) = sum {
        match value {
            Ok(value) => *total += value,
            Err(reason) => *sum = Err(*reason),
        }
    }
}

fn residual(holdings: &Numerator, contribution: &Numerator) -> Numerator {
    Ok(holdings.as_ref().map_err(|reason| *reason)?
        - contribution.as_ref().map_err(|reason| *reason)?)
}

fn publish_numerator(
    numerator: &Numerator,
    side: &PreparedSide,
) -> Result<Metric<OnlyDecimal>, AnalyticsError> {
    match numerator {
        Ok(value) => side.publish_ratio(value, &side.total),
        Err(reason) => Ok(Metric::Unavailable(*reason)),
    }
}

fn publish_difference(
    portfolio: &Numerator,
    portfolio_side: &PreparedSide,
    benchmark: &Numerator,
    benchmark_side: &PreparedSide,
) -> Result<Metric<OnlyDecimal>, AnalyticsError> {
    let portfolio_total = &portfolio_side.total;
    let benchmark_total = &benchmark_side.total;
    match (portfolio, benchmark) {
        (Ok(portfolio), Ok(benchmark)) => portfolio_side.publish_ratio(
            &(portfolio * benchmark_total - benchmark * portfolio_total),
            &(portfolio_total * benchmark_total),
        ),
        (Err(reason), _) | (_, Err(reason)) => Ok(Metric::Unavailable(*reason)),
    }
}

fn side_evidence<'a>(side: &'a AttributionHoldings<'_>) -> FactorAttributionSide<'a> {
    FactorAttributionSide {
        scope: &side.scope,
        coverage: side.coverage,
        total_value: &side.total_value,
        cash_value: side.cash_value.as_ref(),
        cash_return: side.cash_return.as_ref(),
    }
}

#[cfg(test)]
#[path = "../tests/factor_attribution.rs"]
mod tests;
