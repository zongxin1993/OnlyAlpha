use super::{
    AttributionCoverage, AttributionCut, AttributionFlowEvidence, AttributionFlowKind,
    AttributionHoldingsInput, AttributionPeriod, AttributionPortfolioEvidence,
    AttributionPortfolioScope, AttributionPublication, PreparedSide, prepare_holdings,
    validate_initial_visibility,
};
use crate::{
    AnalyticsError, CycleEventKey, Metric, UnavailableReason,
    numeric::{MAX_OBSERVATIONS, bounded_amount},
    position_cycle::validate_reference,
};
use bigdecimal::BigDecimal;
use onlyalpha_domain::{identifiers::OnlyInstrumentId, numeric::OnlyDecimal, value::OnlyCurrency};
use std::collections::{BTreeMap, BTreeSet};

pub const HOLDINGS_ATTRIBUTION_VERSION: &str = "ANALYTICS_HOLDINGS_ATTRIBUTION@1";

/// Point-in-time evidence mapped by the caller to the attribution event order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndustryClassificationVisibility {
    pub start: AttributionCut,
    pub effective_at: CycleEventKey,
    pub known_at: CycleEventKey,
}

/// A primary classification. `None` for visibility denotes missing cut binding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndustryClassification {
    pub instrument: OnlyInstrumentId,
    pub taxonomy: String,
    pub version: String,
    pub industry: String,
    pub source_ref: String,
    pub visibility: Option<IndustryClassificationVisibility>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum IndustryGroup {
    Industry(String),
    Cash,
}

/// An independently observed benchmark group return for a group with no
/// benchmark holdings. Used only for the Brinson–Fachler effects.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndustryBenchmarkReturn {
    pub evidence: AttributionPortfolioEvidence,
    pub taxonomy: String,
    pub version: String,
    pub group: IndustryGroup,
    pub value: OnlyDecimal,
}

pub struct IndustryAttributionInput<'a> {
    pub taxonomy: String,
    pub version: String,
    pub classifications: &'a [IndustryClassification],
    pub off_benchmark_returns: &'a [IndustryBenchmarkReturn],
}

/// Explicit return basis of a caller-supplied account result. The final three
/// variants identify incompatible evidence and are rejected by the entry point.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActualReturnBasis {
    NoFlowNetEquity { closing_equity: OnlyDecimal },
    CumulativeNetTwr { return_rate: OnlyDecimal },
    AnnualizedMwr,
    GrossReturn,
    RawEquityChange,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActualPortfolioReturn {
    pub evidence: AttributionPortfolioEvidence,
    pub basis: ActualReturnBasis,
}

/// One applied fee in report currency, tied to the portfolio and a comparable
/// event key. The source reference identifies this fee fact uniquely.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttributionFee {
    pub scope: AttributionPortfolioScope,
    pub currency: OnlyCurrency,
    pub source_ref: String,
    pub event: CycleEventKey,
    pub charges: OnlyDecimal,
    pub rebates: OnlyDecimal,
}

pub struct AttributionFeeEvidence<'a> {
    pub evidence: AttributionPortfolioEvidence,
    pub coverage: AttributionCoverage,
    /// The caller has verified that these applied fees are additive on the
    /// opening value and excluded from the static holdings returns.
    pub additivity_verified: bool,
    pub entries: &'a [AttributionFee],
}

pub struct HoldingsAttributionRequest<'a> {
    pub holdings: AttributionHoldingsInput<'a>,
    pub industry: Option<IndustryAttributionInput<'a>>,
    pub actual_return: Option<ActualPortfolioReturn>,
    pub external_flows: Option<AttributionFlowEvidence<'a>>,
    pub fees: Option<AttributionFeeEvidence<'a>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssetContribution {
    pub instrument: OnlyInstrumentId,
    pub opening_weight: Metric<OnlyDecimal>,
    pub contribution: Metric<OnlyDecimal>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HoldingsSideReport {
    pub scope: AttributionPortfolioScope,
    pub opening_value: OnlyDecimal,
    pub coverage: AttributionCoverage,
    pub weights_complete: bool,
    pub assets: Vec<AssetContribution>,
    pub cash_weight: Metric<OnlyDecimal>,
    pub cash_contribution: Metric<OnlyDecimal>,
    pub holdings_return: Metric<OnlyDecimal>,
    pub cash_return_source: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndustryAttributionRow {
    pub group: IndustryGroup,
    pub portfolio_weight: Metric<OnlyDecimal>,
    pub benchmark_weight: Metric<OnlyDecimal>,
    pub portfolio_contribution: Metric<OnlyDecimal>,
    pub benchmark_contribution: Metric<OnlyDecimal>,
    pub active_contribution: Metric<OnlyDecimal>,
    pub allocation: Metric<OnlyDecimal>,
    /// Brinson–Fachler selection including the interaction term.
    pub selection: Metric<OnlyDecimal>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndustryAttributionReport {
    pub taxonomy: String,
    pub version: String,
    pub rows: Vec<IndustryAttributionRow>,
    pub active_return: Metric<OnlyDecimal>,
    /// Exact active return published only with a complete effects decomposition.
    pub brinson_fachler_total: Metric<OnlyDecimal>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActualReturnBridge {
    pub input: Option<ActualPortfolioReturn>,
    pub flow_source: Option<String>,
    pub flow_coverage: AttributionCoverage,
    pub fee_source: Option<String>,
    pub fee_coverage: AttributionCoverage,
    pub fee_additivity_verified: bool,
    pub fee_fact_refs: Vec<String>,
    pub actual_return: Metric<OnlyDecimal>,
    pub holdings_difference: Metric<OnlyDecimal>,
    pub fee_contribution: Metric<OnlyDecimal>,
    pub remaining_difference: Metric<OnlyDecimal>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HoldingsAttributionReport {
    pub calculation_version: &'static str,
    pub period: AttributionPeriod,
    pub portfolio: HoldingsSideReport,
    pub benchmark: Option<HoldingsSideReport>,
    pub asset_return_refs: BTreeMap<String, String>,
    pub industry_source: Option<(String, String)>,
    pub classifications: Vec<IndustryClassification>,
    pub off_benchmark_returns: Vec<IndustryBenchmarkReturn>,
    pub industry: Metric<IndustryAttributionReport>,
    pub actual: ActualReturnBridge,
}

/// Attribute one period to beginning positions and cash. Closing positions
/// and target weights do not enter this holdings method. Supplied evidence is
/// validated before missing evidence is reported or any metric is published.
pub fn analyze_holdings_attribution(
    request: &HoldingsAttributionRequest<'_>,
) -> Result<HoldingsAttributionReport, AnalyticsError> {
    analyze_holdings(request, AttributionPublication::Strict)
}

/// Publish independently calculable holdings and industry metrics when an
/// individual output exceeds the publication bound. Input validation and
/// other numerical errors are the same as in `analyze_holdings_attribution`.
pub fn analyze_holdings_attribution_partial(
    request: &HoldingsAttributionRequest<'_>,
) -> Result<HoldingsAttributionReport, AnalyticsError> {
    analyze_holdings(request, AttributionPublication::Partial)
}

fn analyze_holdings(
    request: &HoldingsAttributionRequest<'_>,
    publication: AttributionPublication,
) -> Result<HoldingsAttributionReport, AnalyticsError> {
    let input = &request.holdings;
    let period = &input.period;
    let scope = &input.portfolio.scope;
    if request.industry.as_ref().is_some_and(|industry| {
        industry.classifications.len() > MAX_OBSERVATIONS
            || industry.off_benchmark_returns.len() > MAX_OBSERVATIONS
    }) || request
        .fees
        .as_ref()
        .is_some_and(|fees| fees.entries.len() > MAX_OBSERVATIONS)
    {
        return Err(AnalyticsError::InvalidInput(
            "too many holdings attribution evidence rows",
        ));
    }
    if let Some(flows) = &request.external_flows {
        flows.validate_size()?;
    }
    let (portfolio, benchmark) = prepare_holdings(input, publication)?;
    let flow_status = request
        .external_flows
        .as_ref()
        .map(|flows| {
            if flows.kind != AttributionFlowKind::AccountExternal {
                return Err(AnalyticsError::InvalidInput(
                    "holdings attribution requires account external flow evidence",
                ));
            }
            flows.has_flows(scope, period)
        })
        .transpose()?;
    let actual = validate_actual_return(request, &portfolio, flow_status)?;
    let (fees, fee_fact_refs) = validate_fees(request, flow_status)?;
    let industry = request
        .industry
        .as_ref()
        .map(|industry| validate_industry(industry, input, &portfolio, benchmark.as_ref()))
        .transpose()?;

    let industry_metric = match (&request.industry, &industry) {
        (Some(metadata), Some(evidence)) => {
            industry_report(metadata, evidence, &portfolio, benchmark.as_ref())?
        }
        _ => Metric::Unavailable(UnavailableReason::MissingAttributionClassification),
    };
    let actual = actual_return_bridge(request, &portfolio, actual, fees, fee_fact_refs)?;
    Ok(HoldingsAttributionReport {
        calculation_version: HOLDINGS_ATTRIBUTION_VERSION,
        period: period.clone(),
        portfolio: side_report(&input.portfolio, &portfolio)?,
        benchmark: input
            .benchmark
            .as_ref()
            .zip(benchmark.as_ref())
            .map(|(input, side)| side_report(input, side))
            .transpose()?,
        asset_return_refs: input
            .asset_returns
            .iter()
            .map(|row| (row.instrument.to_string(), row.source_ref.clone()))
            .collect(),
        industry_source: request
            .industry
            .as_ref()
            .map(|input| (input.taxonomy.clone(), input.version.clone())),
        classifications: industry
            .as_ref()
            .map(|evidence| {
                evidence
                    .classifications
                    .values()
                    .map(|row| (*row).clone())
                    .collect()
            })
            .unwrap_or_default(),
        off_benchmark_returns: industry
            .as_ref()
            .map(|evidence| {
                evidence
                    .reference_returns
                    .values()
                    .map(|(row, _)| (*row).clone())
                    .collect()
            })
            .unwrap_or_default(),
        industry: industry_metric,
        actual,
    })
}

fn side_report(
    input: &super::AttributionHoldings<'_>,
    side: &PreparedSide,
) -> Result<HoldingsSideReport, AnalyticsError> {
    let assets = side
        .positions
        .values()
        .map(|position| {
            Ok(AssetContribution {
                instrument: position.instrument.clone(),
                opening_weight: publish_side(side, Some(&position.value))?,
                contribution: publish_side(side, position.numerator.as_ref())?,
            })
        })
        .collect::<Result<_, AnalyticsError>>()?;
    Ok(HoldingsSideReport {
        scope: input.scope.clone(),
        opening_value: input.total_value.clone(),
        coverage: input.coverage,
        weights_complete: side.weights_complete,
        assets,
        cash_weight: publish_side(side, side.cash_value.as_ref())?,
        cash_contribution: publish_side(side, side.cash_numerator.as_ref())?,
        holdings_return: publish_side(side, side.return_numerator.as_ref())?,
        cash_return_source: input
            .cash_return
            .as_ref()
            .map(|cash| cash.evidence.source_ref.clone()),
    })
}

fn publish_side(
    side: &PreparedSide,
    numerator: Option<&BigDecimal>,
) -> Result<Metric<OnlyDecimal>, AnalyticsError> {
    if !side.weights_complete {
        return Ok(Metric::Unavailable(
            UnavailableReason::MissingAttributionCoverage,
        ));
    }
    match numerator {
        Some(numerator) => side.publish_ratio(numerator, &side.total),
        None => Ok(Metric::Unavailable(
            UnavailableReason::MissingAttributionReturn,
        )),
    }
}

fn validate_actual_return(
    request: &HoldingsAttributionRequest<'_>,
    portfolio: &PreparedSide,
    flows: Option<bool>,
) -> Result<Result<BigDecimal, UnavailableReason>, AnalyticsError> {
    let Some(input) = &request.actual_return else {
        return Ok(Err(UnavailableReason::MissingAttributionReturn));
    };
    input
        .evidence
        .validate_for(&request.holdings.portfolio.scope, &request.holdings.period)?;
    match &input.basis {
        ActualReturnBasis::NoFlowNetEquity { closing_equity } => {
            let closing = nonnegative(closing_equity, "invalid closing equity")?;
            Ok(match flows {
                Some(false) => Ok(closing - &portfolio.total),
                Some(true) => Err(UnavailableReason::AttributionCapitalFlow),
                None => Err(UnavailableReason::MissingAttributionFlowEvidence),
            })
        }
        ActualReturnBasis::CumulativeNetTwr { return_rate } => {
            Ok(Ok(return_value(return_rate)? * &portfolio.total))
        }
        ActualReturnBasis::AnnualizedMwr
        | ActualReturnBasis::GrossReturn
        | ActualReturnBasis::RawEquityChange => Err(AnalyticsError::InvalidInput(
            "actual return must be after-fee window TWR or no-flow net equity",
        )),
    }
}

fn validate_fees(
    request: &HoldingsAttributionRequest<'_>,
    flows: Option<bool>,
) -> Result<(Result<BigDecimal, UnavailableReason>, Vec<String>), AnalyticsError> {
    let Some(fees) = &request.fees else {
        return Ok((Err(UnavailableReason::MissingAttributionFee), Vec::new()));
    };
    let period = &request.holdings.period;
    let scope = &request.holdings.portfolio.scope;
    fees.evidence.validate_for(scope, period)?;
    let mut known_refs = BTreeSet::new();
    let mut included_refs = Vec::new();
    let mut net = BigDecimal::default();
    for fee in fees.entries {
        if fee.scope != *scope || fee.currency != period.currency {
            return Err(AnalyticsError::InvalidInput(
                "attribution fee scope mismatch",
            ));
        }
        validate_reference(&fee.source_ref, "invalid attribution fee fact reference")?;
        if !known_refs.insert(fee.source_ref.as_str()) {
            return Err(AnalyticsError::InvalidInput(
                "duplicate attribution fee fact",
            ));
        }
        let charges = nonnegative(&fee.charges, "invalid attribution fee charge")?;
        let rebates = nonnegative(&fee.rebates, "invalid attribution fee rebate")?;
        if period.contains_event(fee.event) {
            net += charges - rebates;
            included_refs.push(fee.source_ref.clone());
        }
    }
    included_refs.sort_unstable();
    let contribution = match flows {
        Some(true) => Err(UnavailableReason::AttributionCapitalFlow),
        None => Err(UnavailableReason::MissingAttributionFlowEvidence),
        Some(false)
            if !fees.additivity_verified || fees.coverage != AttributionCoverage::Verified =>
        {
            Err(UnavailableReason::MissingAttributionFee)
        }
        Some(false) => Ok(-net),
    };
    Ok((contribution, included_refs))
}

fn actual_return_bridge(
    request: &HoldingsAttributionRequest<'_>,
    portfolio: &PreparedSide,
    actual: Result<BigDecimal, UnavailableReason>,
    fees: Result<BigDecimal, UnavailableReason>,
    fee_fact_refs: Vec<String>,
) -> Result<ActualReturnBridge, AnalyticsError> {
    let difference = actual
        .as_ref()
        .map_err(|reason| *reason)
        .and_then(|actual| {
            if !portfolio.weights_complete {
                return Err(UnavailableReason::MissingAttributionCoverage);
            }
            portfolio
                .return_numerator
                .as_ref()
                .map(|static_return| actual - static_return)
                .ok_or(UnavailableReason::MissingAttributionReturn)
        });
    let remaining = difference
        .as_ref()
        .map_err(|reason| *reason)
        .and_then(|difference| {
            fees.as_ref()
                .map_err(|reason| *reason)
                .map(|fees| difference - fees)
        });
    let publish = |value: Result<BigDecimal, UnavailableReason>| match value {
        Ok(amount) => portfolio.publish_ratio(&amount, &portfolio.total),
        Err(reason) => Ok(Metric::Unavailable(reason)),
    };
    Ok(ActualReturnBridge {
        input: request.actual_return.clone(),
        flow_source: request
            .external_flows
            .as_ref()
            .map(|flows| flows.evidence.source_ref.clone()),
        flow_coverage: if request.external_flows.is_some() {
            AttributionCoverage::Verified
        } else {
            AttributionCoverage::Unverified
        },
        fee_source: request
            .fees
            .as_ref()
            .map(|fees| fees.evidence.source_ref.clone()),
        fee_coverage: request
            .fees
            .as_ref()
            .map_or(AttributionCoverage::Unverified, |fees| fees.coverage),
        fee_additivity_verified: request
            .fees
            .as_ref()
            .is_some_and(|fees| fees.additivity_verified),
        fee_fact_refs,
        actual_return: publish(actual)?,
        holdings_difference: publish(difference)?,
        fee_contribution: publish(fees)?,
        remaining_difference: publish(remaining)?,
    })
}

struct IndustryEvidence<'a> {
    classifications: BTreeMap<String, &'a IndustryClassification>,
    reference_returns: BTreeMap<IndustryGroup, (&'a IndustryBenchmarkReturn, BigDecimal)>,
}

fn validate_industry<'a>(
    input: &'a IndustryAttributionInput<'_>,
    holdings: &AttributionHoldingsInput<'_>,
    portfolio: &PreparedSide,
    benchmark: Option<&PreparedSide>,
) -> Result<IndustryEvidence<'a>, AnalyticsError> {
    validate_reference(&input.taxonomy, "invalid attribution taxonomy")?;
    validate_reference(&input.version, "invalid attribution taxonomy version")?;
    let mut classifications = BTreeMap::new();
    for row in input.classifications {
        let instrument = row.instrument.to_string();
        if row.taxonomy != input.taxonomy
            || row.version != input.version
            || (!portfolio.positions.contains_key(&instrument)
                && benchmark.is_none_or(|side| !side.positions.contains_key(&instrument)))
        {
            return Err(AnalyticsError::InvalidInput(
                "attribution classification scope mismatch",
            ));
        }
        validate_reference(&row.industry, "invalid attribution industry identifier")?;
        validate_reference(&row.source_ref, "invalid attribution classification source")?;
        if let Some(visibility) = &row.visibility {
            validate_initial_visibility(
                &holdings.period,
                &visibility.start,
                visibility.effective_at,
                visibility.known_at,
            )?;
        }
        if classifications.insert(instrument, row).is_some() {
            return Err(AnalyticsError::InvalidInput(
                "duplicate attribution classification",
            ));
        }
    }
    // Securities coverage and explicit cash each establish group membership
    // independently. A benchmark classification gap cannot change either.
    let portfolio_industries = if holdings.portfolio.coverage == AttributionCoverage::Verified
        && !input.off_benchmark_returns.is_empty()
    {
        portfolio
            .positions
            .keys()
            .map(|id| {
                let row = classifications.get(id)?;
                row.visibility.as_ref()?;
                Some(row.industry.as_str())
            })
            .collect::<Option<BTreeSet<_>>>()
    } else {
        None
    };
    let mut reference_returns = BTreeMap::new();
    for row in input.off_benchmark_returns {
        let Some(benchmark_input) = &holdings.benchmark else {
            return Err(AnalyticsError::InvalidInput(
                "industry reference return requires benchmark",
            ));
        };
        row.evidence
            .validate_for(&benchmark_input.scope, &holdings.period)?;
        if row.taxonomy != input.taxonomy || row.version != input.version {
            return Err(AnalyticsError::InvalidInput(
                "industry reference taxonomy mismatch",
            ));
        }
        let outside_portfolio = match &row.group {
            IndustryGroup::Industry(group) => {
                validate_reference(group, "invalid industry reference identifier")?;
                portfolio_industries
                    .as_ref()
                    .is_some_and(|industries| !industries.contains(group.as_str()))
            }
            IndustryGroup::Cash => portfolio
                .cash_value
                .as_ref()
                .is_some_and(|value| value == &BigDecimal::default()),
        };
        if outside_portfolio {
            return Err(AnalyticsError::InvalidInput(
                "industry reference group is outside portfolio",
            ));
        }
        if reference_returns
            .insert(row.group.clone(), (row, return_value(&row.value)?))
            .is_some()
        {
            return Err(AnalyticsError::InvalidInput(
                "duplicate industry reference return",
            ));
        }
    }
    // Reject contradictory references even if some other classifications are missing.
    if let Some(benchmark) = benchmark {
        for row in benchmark
            .positions
            .keys()
            .filter_map(|id| classifications.get(id))
            .filter(|row| row.visibility.is_some())
        {
            if reference_returns.contains_key(&IndustryGroup::Industry(row.industry.clone())) {
                return Err(AnalyticsError::InvalidInput(
                    "reference return replaces held benchmark industry",
                ));
            }
        }
        if benchmark
            .cash_value
            .as_ref()
            .is_some_and(|value| value > &BigDecimal::default())
            && reference_returns.contains_key(&IndustryGroup::Cash)
        {
            return Err(AnalyticsError::InvalidInput(
                "reference return replaces benchmark cash return",
            ));
        }
    }
    Ok(IndustryEvidence {
        classifications,
        reference_returns,
    })
}

struct GroupValue {
    market_value: BigDecimal,
    numerator: Option<BigDecimal>,
}

impl Default for GroupValue {
    fn default() -> Self {
        Self {
            market_value: BigDecimal::default(),
            numerator: Some(BigDecimal::default()),
        }
    }
}

fn group_holdings(
    side: &PreparedSide,
    evidence: &IndustryEvidence<'_>,
) -> Option<BTreeMap<IndustryGroup, GroupValue>> {
    let mut grouped: BTreeMap<IndustryGroup, GroupValue> = BTreeMap::new();
    for (id, position) in &side.positions {
        let classification = evidence.classifications.get(id)?;
        classification.visibility.as_ref()?;
        let group = grouped
            .entry(IndustryGroup::Industry(classification.industry.clone()))
            .or_default();
        group.market_value += &position.value;
        group.numerator = group
            .numerator
            .take()
            .zip(position.numerator.as_ref())
            .map(|(sum, item)| sum + item);
    }
    if let Some(value) = &side.cash_value {
        grouped.insert(
            IndustryGroup::Cash,
            GroupValue {
                market_value: value.clone(),
                numerator: side.cash_numerator.clone(),
            },
        );
    }
    Some(grouped)
}

fn industry_report(
    input: &IndustryAttributionInput<'_>,
    evidence: &IndustryEvidence<'_>,
    portfolio: &PreparedSide,
    benchmark: Option<&PreparedSide>,
) -> Result<Metric<IndustryAttributionReport>, AnalyticsError> {
    let Some(portfolio_groups) = group_holdings(portfolio, evidence) else {
        return Ok(Metric::Unavailable(
            UnavailableReason::MissingAttributionClassification,
        ));
    };
    let benchmark_groups = match benchmark {
        Some(side) => match group_holdings(side, evidence) {
            Some(groups) => groups,
            None => {
                return Ok(Metric::Unavailable(
                    UnavailableReason::MissingAttributionClassification,
                ));
            }
        },
        None => BTreeMap::new(),
    };
    let groups: BTreeSet<_> = portfolio_groups
        .keys()
        .chain(benchmark_groups.keys())
        .collect();
    let absent = GroupValue::default();
    let rows = groups
        .into_iter()
        .map(|group| {
            let portfolio_group = portfolio_groups.get(group).unwrap_or(&absent);
            let benchmark_group = benchmark_groups.get(group).unwrap_or(&absent);
            industry_row(
                group,
                portfolio,
                portfolio_group,
                benchmark,
                benchmark_group,
                evidence
                    .reference_returns
                    .get(group)
                    .map(|(_, value)| value),
            )
        })
        .collect::<Result<Vec<_>, AnalyticsError>>()?;
    let active_return = relative_contribution(
        portfolio,
        portfolio.return_numerator.as_ref(),
        benchmark,
        benchmark.and_then(|side| side.return_numerator.as_ref()),
    )?;
    let brinson_fachler_total = match &active_return {
        Metric::Unavailable(reason) => Metric::Unavailable(*reason),
        Metric::Value(_) => rows
            .iter()
            .find_map(|row| match (&row.allocation, &row.selection) {
                (Metric::Unavailable(reason), _) | (_, Metric::Unavailable(reason)) => {
                    Some(Metric::Unavailable(*reason))
                }
                _ => None,
            })
            .unwrap_or_else(|| active_return.clone()),
    };
    Ok(Metric::Value(IndustryAttributionReport {
        taxonomy: input.taxonomy.clone(),
        version: input.version.clone(),
        rows,
        active_return,
        brinson_fachler_total,
    }))
}

fn industry_row(
    group: &IndustryGroup,
    portfolio: &PreparedSide,
    pg: &GroupValue,
    benchmark: Option<&PreparedSide>,
    bg: &GroupValue,
    reference: Option<&BigDecimal>,
) -> Result<IndustryAttributionRow, AnalyticsError> {
    let missing_benchmark = Metric::Unavailable(UnavailableReason::MissingAttributionBenchmark);
    let (benchmark_weight, benchmark_contribution, allocation, selection) = match benchmark {
        Some(benchmark) => {
            let (allocation, selection) = brinson_fachler(portfolio, pg, benchmark, bg, reference)?;
            (
                publish_side(benchmark, Some(&bg.market_value))?,
                publish_side(benchmark, bg.numerator.as_ref())?,
                allocation,
                selection,
            )
        }
        None => (
            missing_benchmark.clone(),
            missing_benchmark.clone(),
            missing_benchmark.clone(),
            missing_benchmark,
        ),
    };
    Ok(IndustryAttributionRow {
        group: group.clone(),
        portfolio_weight: publish_side(portfolio, Some(&pg.market_value))?,
        benchmark_weight,
        portfolio_contribution: publish_side(portfolio, pg.numerator.as_ref())?,
        benchmark_contribution,
        active_contribution: relative_contribution(
            portfolio,
            pg.numerator.as_ref(),
            benchmark,
            bg.numerator.as_ref(),
        )?,
        allocation,
        selection,
    })
}

fn relative_contribution(
    portfolio: &PreparedSide,
    portfolio_numerator: Option<&BigDecimal>,
    benchmark: Option<&PreparedSide>,
    benchmark_numerator: Option<&BigDecimal>,
) -> Result<Metric<OnlyDecimal>, AnalyticsError> {
    let Some(benchmark) = benchmark else {
        return Ok(Metric::Unavailable(
            UnavailableReason::MissingAttributionBenchmark,
        ));
    };
    if !portfolio.weights_complete || !benchmark.weights_complete {
        return Ok(Metric::Unavailable(
            UnavailableReason::MissingAttributionCoverage,
        ));
    }
    match (portfolio_numerator, benchmark_numerator) {
        (Some(p), Some(b)) => portfolio.publish_ratio(
            &(p * &benchmark.total - b * &portfolio.total),
            &(&portfolio.total * &benchmark.total),
        ),
        _ => Ok(Metric::Unavailable(
            UnavailableReason::MissingAttributionReturn,
        )),
    }
}

fn brinson_fachler(
    portfolio: &PreparedSide,
    pg: &GroupValue,
    benchmark: &PreparedSide,
    bg: &GroupValue,
    reference: Option<&BigDecimal>,
) -> Result<(Metric<OnlyDecimal>, Metric<OnlyDecimal>), AnalyticsError> {
    if !portfolio.weights_complete || !benchmark.weights_complete {
        let missing = Metric::Unavailable(UnavailableReason::MissingAttributionCoverage);
        return Ok((missing.clone(), missing));
    }
    let zero = BigDecimal::default();
    let one = BigDecimal::from(1_u8);
    if pg.market_value == zero && bg.market_value == zero {
        let zero = portfolio.publish_ratio(&zero, &one)?;
        return Ok((zero.clone(), zero));
    }
    let missing = Metric::Unavailable(UnavailableReason::MissingAttributionReturn);
    let selection_if_no_holding = (pg.market_value == zero)
        .then(|| portfolio.publish_ratio(&zero, &one))
        .transpose()?;
    let reference = if bg.market_value == zero {
        reference.map(|rate| (rate, &one))
    } else {
        bg.numerator
            .as_ref()
            .map(|numerator| (numerator, &bg.market_value))
    };
    let Some((rbg_n, rbg_d)) = reference else {
        return Ok((missing.clone(), selection_if_no_holding.unwrap_or(missing)));
    };

    // Keep r_Bg and all weights as fractions until publication.
    let selection = match (selection_if_no_holding, &pg.numerator) {
        (Some(zero), _) => zero,
        (None, Some(p)) => portfolio.publish_ratio(
            &(p * rbg_d - &pg.market_value * rbg_n),
            &(&portfolio.total * rbg_d),
        )?,
        (None, None) => missing.clone(),
    };
    let allocation = match &benchmark.return_numerator {
        Some(b) => {
            let weight = &pg.market_value * &benchmark.total - &bg.market_value * &portfolio.total;
            let relative_return = rbg_n * &benchmark.total - b * rbg_d;
            portfolio.publish_ratio(
                &(weight * relative_return),
                &(&portfolio.total * &benchmark.total * rbg_d * &benchmark.total),
            )?
        }
        None => missing,
    };
    Ok((allocation, selection))
}

fn nonnegative(value: &OnlyDecimal, error: &'static str) -> Result<BigDecimal, AnalyticsError> {
    let amount = bounded_amount(value, error)?;
    if amount < BigDecimal::default() {
        return Err(AnalyticsError::InvalidInput(error));
    }
    Ok(amount)
}

fn return_value(value: &OnlyDecimal) -> Result<BigDecimal, AnalyticsError> {
    let rate = bounded_amount(value, "invalid attribution return")?;
    if rate < BigDecimal::from(-1_i8) {
        return Err(AnalyticsError::InvalidInput(
            "attribution return is below total loss",
        ));
    }
    Ok(rate)
}

#[cfg(test)]
#[path = "../tests/holdings_attribution.rs"]
mod tests;
