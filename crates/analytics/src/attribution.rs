use crate::{
    AnalyticsError, CycleEventKey, Metric, UnavailableReason,
    numeric::{MAX_OBSERVATIONS, bounded_amount, checked_output_ratio, output_ratio},
    position_cycle::validate_reference,
};
use bigdecimal::{BigDecimal, One, Zero};
use onlyalpha_domain::{identifiers::OnlyInstrumentId, numeric::OnlyDecimal, value::OnlyCurrency};
use std::collections::{BTreeMap, BTreeSet};

mod factor;
mod holdings;
mod strategy;

pub use factor::*;
pub use holdings::*;
pub use strategy::*;

/// An exact phase in the common event order verified by the caller.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttributionCut {
    pub key: CycleEventKey,
    pub identity: String,
}

/// A single return period and the currency used throughout the attribution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttributionPeriod {
    pub start: AttributionCut,
    pub end: AttributionCut,
    pub currency: OnlyCurrency,
}

impl AttributionPeriod {
    fn validate(&self) -> Result<(), AnalyticsError> {
        validate_reference(
            &self.start.identity,
            "invalid attribution start cut identity",
        )?;
        validate_reference(&self.end.identity, "invalid attribution end cut identity")?;
        if self.start.key.unix_nanos >= self.end.key.unix_nanos {
            return Err(AnalyticsError::InvalidInput(
                "nonpositive attribution period",
            ));
        }
        Ok(())
    }

    fn contains_event(&self, key: CycleEventKey) -> bool {
        self.start.key < key && key <= self.end.key
    }
}

/// A portfolio or account in one frozen source. Portfolio identifiers are scoped to that source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttributionPortfolioScope {
    pub portfolio_id: String,
    pub source_ref: String,
}

impl AttributionPortfolioScope {
    fn validate(&self) -> Result<(), AnalyticsError> {
        validate_reference(&self.portfolio_id, "invalid attribution portfolio identity")?;
        validate_reference(&self.source_ref, "invalid attribution portfolio source")
    }
}

/// A source reference independently bound to a portfolio and both economic cuts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttributionPortfolioEvidence {
    pub scope: AttributionPortfolioScope,
    pub period: AttributionPeriod,
    pub source_ref: String,
}

impl AttributionPortfolioEvidence {
    fn validate_for(
        &self,
        scope: &AttributionPortfolioScope,
        period: &AttributionPeriod,
    ) -> Result<(), AnalyticsError> {
        if &self.scope != scope || &self.period != period {
            return Err(AnalyticsError::InvalidInput(
                "attribution evidence scope or period mismatch",
            ));
        }
        validate_reference(&self.source_ref, "invalid attribution evidence reference")
    }
}

/// Source coverage of external account flows or of all attribution-relevant capital flows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttributionFlowKind {
    AccountExternal,
    AccountAndStrategyCapital,
}

/// The caller has verified an ordered and complete list of effective capital-flow events
/// for the declared kind, scope and window. An empty list establishes no flows of that kind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttributionFlowEvidence<'a> {
    pub evidence: AttributionPortfolioEvidence,
    pub kind: AttributionFlowKind,
    pub events: &'a [CycleEventKey],
}

impl AttributionFlowEvidence<'_> {
    fn validate_size(&self) -> Result<(), AnalyticsError> {
        if self.events.len() > MAX_OBSERVATIONS {
            return Err(AnalyticsError::InvalidInput(
                "too many attribution flow events",
            ));
        }
        Ok(())
    }

    fn has_flows(
        &self,
        scope: &AttributionPortfolioScope,
        period: &AttributionPeriod,
    ) -> Result<bool, AnalyticsError> {
        self.evidence.validate_for(scope, period)?;
        if self.events.windows(2).any(|pair| pair[0] >= pair[1]) {
            return Err(AnalyticsError::InvalidInput(
                "attribution flow events are not strictly ordered",
            ));
        }
        Ok(self.events.iter().any(|key| period.contains_event(*key)))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttributionCoverage {
    Verified,
    Unverified,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttributionPosition {
    pub instrument: OnlyInstrumentId,
    pub value: OnlyDecimal,
}

/// A simple return on cash, with no account trading fees included.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttributionCashReturn {
    pub evidence: AttributionPortfolioEvidence,
    pub value: OnlyDecimal,
}

/// Caller-verified actual opening holdings or comparable benchmark constituents.
/// Start values must be positive for securities and nonnegative for cash.
/// Benchmark values may be in common relative units. Use `Some(0)` for verified zero cash.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttributionHoldings<'a> {
    pub scope: AttributionPortfolioScope,
    pub start: AttributionCut,
    pub total_value: OnlyDecimal,
    pub coverage: AttributionCoverage,
    pub positions: &'a [AttributionPosition],
    pub cash_value: Option<OnlyDecimal>,
    pub cash_return: Option<AttributionCashReturn>,
}

/// Simple total instrument return for this period in the reporting currency.
/// Includes distributions credited on the verified economic basis and excludes
/// account trading fees. Missing rows express missing evidence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttributionAssetReturn {
    pub instrument: OnlyInstrumentId,
    pub period: AttributionPeriod,
    pub source_ref: String,
    pub value: OnlyDecimal,
}

/// Shared opening holdings and instrument return inputs for holdings and factor attribution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttributionHoldingsInput<'a> {
    pub period: AttributionPeriod,
    pub portfolio: AttributionHoldings<'a>,
    pub benchmark: Option<AttributionHoldings<'a>>,
    pub asset_returns: &'a [AttributionAssetReturn],
}

struct PreparedPosition {
    instrument: OnlyInstrumentId,
    value: BigDecimal,
    numerator: Option<BigDecimal>,
}

#[derive(Clone, Copy)]
enum AttributionPublication {
    Strict,
    Partial,
}

struct PreparedSide {
    publication: AttributionPublication,
    total: BigDecimal,
    positions: BTreeMap<String, PreparedPosition>,
    cash_value: Option<BigDecimal>,
    cash_numerator: Option<BigDecimal>,
    weights_complete: bool,
    return_numerator: Option<BigDecimal>,
}

impl PreparedSide {
    fn publish_ratio(
        &self,
        numerator: &BigDecimal,
        denominator: &BigDecimal,
    ) -> Result<Metric<OnlyDecimal>, AnalyticsError> {
        match self.publication {
            AttributionPublication::Strict => publish_ratio(numerator, denominator),
            AttributionPublication::Partial => Ok(checked_output_ratio(numerator, denominator)?
                .map_or(
                    Metric::Unavailable(UnavailableReason::AttributionOutputOutOfRange),
                    Metric::Value,
                )),
        }
    }
}

fn prepare_holdings(
    input: &AttributionHoldingsInput<'_>,
    publication: AttributionPublication,
) -> Result<(PreparedSide, Option<PreparedSide>), AnalyticsError> {
    let portfolio_count = input.portfolio.positions.len();
    let benchmark_count = input
        .benchmark
        .as_ref()
        .map_or(0, |side| side.positions.len());
    if portfolio_count > MAX_OBSERVATIONS
        || benchmark_count > MAX_OBSERVATIONS
        || input.asset_returns.len() > MAX_OBSERVATIONS
        || input.asset_returns.len() > portfolio_count + benchmark_count
    {
        return Err(AnalyticsError::InvalidInput(
            "too many attribution positions or asset returns",
        ));
    }
    input.period.validate()?;
    let mut portfolio = prepare_side(&input.portfolio, &input.period, publication)?;
    let mut benchmark = input
        .benchmark
        .as_ref()
        .map(|side| prepare_side(side, &input.period, publication))
        .transpose()?;
    let mut used = BTreeSet::new();
    for row in input.asset_returns {
        if row.period != input.period {
            return Err(AnalyticsError::InvalidInput(
                "asset return period or currency mismatch",
            ));
        }
        validate_reference(&row.source_ref, "invalid asset return source")?;
        let key = row.instrument.to_string();
        if !used.insert(key.clone()) {
            return Err(AnalyticsError::InvalidInput(
                "duplicate attribution asset return",
            ));
        }
        let value = validate_asset_return(&row.value)?;
        let portfolio_position = portfolio.positions.get_mut(&key);
        let benchmark_position = benchmark
            .as_mut()
            .and_then(|side| side.positions.get_mut(&key));
        if portfolio_position.is_none() && benchmark_position.is_none() {
            return Err(AnalyticsError::InvalidInput(
                "asset return outside submitted holdings",
            ));
        }
        for position in portfolio_position.into_iter().chain(benchmark_position) {
            position.numerator = Some(&position.value * &value);
        }
    }
    portfolio.return_numerator = total_return_numerator(&portfolio);
    if let Some(side) = &mut benchmark {
        side.return_numerator = total_return_numerator(side);
    }
    Ok((portfolio, benchmark))
}

fn prepare_side(
    side: &AttributionHoldings<'_>,
    period: &AttributionPeriod,
    publication: AttributionPublication,
) -> Result<PreparedSide, AnalyticsError> {
    side.scope.validate()?;
    if side.start != period.start {
        return Err(AnalyticsError::InvalidInput("holdings start cut mismatch"));
    }
    let total = bounded_amount(
        &side.total_value,
        "attribution opening value outside input range",
    )?;
    if total <= BigDecimal::zero() {
        return Err(AnalyticsError::InvalidInput(
            "nonpositive attribution opening value",
        ));
    }
    let cash = side
        .cash_value
        .as_ref()
        .map(|cash| {
            let cash = bounded_amount(cash, "attribution cash outside input range")?;
            if cash < BigDecimal::zero() {
                return Err(AnalyticsError::InvalidInput(
                    "negative attribution opening cash",
                ));
            }
            Ok(cash)
        })
        .transpose()?;
    let cash_return = side
        .cash_return
        .as_ref()
        .map(|cash| {
            cash.evidence.validate_for(&side.scope, period)?;
            validate_asset_return(&cash.value)
        })
        .transpose()?;

    let mut positions = BTreeMap::new();
    let mut submitted = cash.clone().unwrap_or_default();
    for row in side.positions {
        let value = bounded_amount(&row.value, "attribution asset weight outside input range")?;
        if value <= BigDecimal::zero() {
            return Err(AnalyticsError::InvalidInput(
                "nonpositive attribution position value",
            ));
        }
        let key = row.instrument.to_string();
        validate_reference(&key, "invalid attribution instrument identifier")?;
        submitted += &value;
        if positions
            .insert(
                key,
                PreparedPosition {
                    instrument: row.instrument.clone(),
                    value,
                    numerator: None,
                },
            )
            .is_some()
        {
            return Err(AnalyticsError::InvalidInput(
                "duplicate attribution position",
            ));
        }
    }
    let weights_complete = side.coverage == AttributionCoverage::Verified && cash.is_some();
    if submitted > total || (weights_complete && submitted != total) {
        return Err(AnalyticsError::InvalidInput(
            "attribution opening values do not conserve total",
        ));
    }
    let cash_numerator = cash.as_ref().and_then(|value| {
        if value.is_zero() {
            Some(BigDecimal::zero())
        } else {
            cash_return.map(|rate| value * rate)
        }
    });
    Ok(PreparedSide {
        publication,
        total,
        positions,
        cash_value: cash,
        cash_numerator,
        weights_complete,
        return_numerator: None,
    })
}

fn total_return_numerator(side: &PreparedSide) -> Option<BigDecimal> {
    if !side.weights_complete {
        return None;
    }
    let cash = side.cash_numerator.clone()?;
    side.positions.values().try_fold(cash, |total, position| {
        position
            .numerator
            .as_ref()
            .map(|numerator| total + numerator)
    })
}

fn validate_asset_return(value: &OnlyDecimal) -> Result<BigDecimal, AnalyticsError> {
    let value = bounded_amount(value, "attribution return outside input range")?;
    if value < -BigDecimal::one() {
        return Err(AnalyticsError::InvalidInput(
            "attribution return below total loss",
        ));
    }
    Ok(value)
}

fn validate_initial_visibility(
    period: &AttributionPeriod,
    start: &AttributionCut,
    effective: CycleEventKey,
    known: CycleEventKey,
) -> Result<(), AnalyticsError> {
    if *start != period.start || effective > start.key || known > start.key {
        return Err(AnalyticsError::InvalidInput(
            "attribution evidence not effective and known at opening cut",
        ));
    }
    Ok(())
}

fn publish_ratio(
    numerator: &BigDecimal,
    denominator: &BigDecimal,
) -> Result<Metric<OnlyDecimal>, AnalyticsError> {
    Ok(Metric::Value(output_ratio(numerator, denominator)?))
}
