use crate::{
    AnalyticsError, CycleEventKey,
    numeric::{MAX_OBSERVATIONS, bounded_amount},
    position_cycle::validate_reference,
};
use bigdecimal::{BigDecimal, Zero};
use onlyalpha_domain::{
    enums::OnlyOrderSide,
    identifiers::{OnlyAccountId, OnlyClusterId, OnlyInstrumentId, OnlyOrderId, OnlyTradeId},
    numeric::OnlyDecimal,
    value::OnlyCurrency,
};
use std::collections::BTreeSet;

mod calculation;

pub use calculation::ExecutionCostMetrics;
use calculation::{CostTotals, calculate_costs};

pub const EXECUTION_COST_CALCULATION_VERSION: &str = "ANALYTICS_EXECUTION_COSTS@1";

/// Identifies whether the applied fills and fees come from live or simulated execution.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExecutionCostMode {
    Live,
    Simulated,
}

/// Caller-bound identity and price units of a single decision in a frozen run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExecutionCostScope {
    pub source_ref: String,
    pub decision_id: String,
    pub account_id: OnlyAccountId,
    pub cluster_id: Option<OnlyClusterId>,
    pub instrument: OnlyInstrumentId,
    pub side: OnlyOrderSide,
    pub currency: OnlyCurrency,
    /// Common economic price basis for fills and benchmarks.
    pub price_basis: String,
    pub mode: ExecutionCostMode,
}

/// An admitted order attributable to this decision, possibly for less than the original target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExecutionCostOrder {
    pub scope: ExecutionCostScope,
    pub order_id: OnlyOrderId,
    pub quantity: OnlyDecimal,
}

/// The use for which the caller has bound this price observation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExecutionCostPriceRole {
    Decision,
    Slippage(OnlyTradeId),
    Cutoff,
}

/// A positive, comparable price sampled as of a designated event.
/// The caller verifies raw source provenance, comparison basis, freshness and visibility.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExecutionCostPrice {
    pub role: ExecutionCostPriceRole,
    pub source_ref: String,
    pub instrument: OnlyInstrumentId,
    pub currency: OnlyCurrency,
    pub price_basis: String,
    pub sampling_basis: String,
    pub observed_at: CycleEventKey,
    pub visible_at: CycleEventKey,
    pub anchor: CycleEventKey,
    pub price: OnlyDecimal,
}

/// Applied incremental fee evidence for one fill in the report currency.
/// Supply explicit zero for a verified zero component. Estimates, funding,
/// deposits, withdrawals, unallocated charges, settlement rounding and later
/// reconciliation adjustments are outside this fee basis.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExecutionCostFee {
    /// Independently supplied binding of the applied fee to the frozen decision.
    pub scope: ExecutionCostScope,
    pub application_ref: String,
    pub order_id: OnlyOrderId,
    pub trade_id: OnlyTradeId,
    pub currency: OnlyCurrency,
    pub charges: Option<OnlyDecimal>,
    pub rebates: Option<OnlyDecimal>,
}

/// One uniquely applied fill, with its unrounded price and quantity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExecutionCostFill {
    pub scope: ExecutionCostScope,
    pub order_id: OnlyOrderId,
    pub trade_id: OnlyTradeId,
    pub at: CycleEventKey,
    pub quantity: OnlyDecimal,
    pub price: OnlyDecimal,
    /// Reference event bound by the caller for this fill, if established.
    pub reference_at: Option<CycleEventKey>,
    pub reference: Option<ExecutionCostPrice>,
    pub fee: Option<ExecutionCostFee>,
}

/// Caller-verified coverage of applied fills through the evaluation cutoff.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExecutionFillCoverage {
    Unverified,
    Verified,
}

/// Evidence of final disposition of the intent. The caller verifies its official source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExecutionCostCompletion {
    Unconfirmed,
    NeverDispatched {
        scope: ExecutionCostScope,
        at: CycleEventKey,
        source_ref: String,
    },
    OrderClosed {
        scope: ExecutionCostScope,
        at: CycleEventKey,
        source_ref: String,
        order_id: OnlyOrderId,
        filled_quantity: OnlyDecimal,
        unfilled_quantity: OnlyDecimal,
    },
}

/// One original decision with at most one admitted order. Event keys must be
/// comparable across the caller's decision, fills, completion and price evidence.
#[derive(Debug)]
pub struct ExecutionCostRequest<'a> {
    pub scope: ExecutionCostScope,
    pub target_quantity: OnlyDecimal,
    /// Positive linear contract multiplier. Use one for spot.
    pub multiplier: OnlyDecimal,
    pub decision_at: CycleEventKey,
    pub cutoff: CycleEventKey,
    pub order: Option<ExecutionCostOrder>,
    pub fills: &'a [ExecutionCostFill],
    pub fill_coverage: ExecutionFillCoverage,
    pub completion: ExecutionCostCompletion,
    pub decision_price: Option<ExecutionCostPrice>,
    pub cutoff_price: Option<ExecutionCostPrice>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExecutionCostFillEvidence {
    pub trade_id: OnlyTradeId,
    pub at: CycleEventKey,
    pub reference_at: Option<CycleEventKey>,
    pub reference: Option<ExecutionCostPrice>,
    pub fee_application_ref: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExecutionCostReport {
    pub calculation_version: &'static str,
    pub scope: ExecutionCostScope,
    pub target_quantity: OnlyDecimal,
    pub multiplier: OnlyDecimal,
    pub decision_at: CycleEventKey,
    pub cutoff: CycleEventKey,
    pub order: Option<ExecutionCostOrder>,
    pub fill_coverage: ExecutionFillCoverage,
    /// Submitted completion evidence. Confirmed quantities are published in `metrics`.
    pub completion: ExecutionCostCompletion,
    pub decision_price: Option<ExecutionCostPrice>,
    pub cutoff_price: Option<ExecutionCostPrice>,
    pub observed_fill_count: usize,
    /// References for the submitted rows, including when fill coverage is unverified.
    pub fill_evidence: Vec<ExecutionCostFillEvidence>,
    pub metrics: ExecutionCostMetrics,
}

/// Calculate signed slippage and implementation shortfall with positive values
/// denoting costs. The caller supplies the frozen source and verifies the economic facts.
/// Malformed supplied evidence is rejected even when another input is missing.
/// Cost amounts and basis points require magnitude below `10^16` after rounding.
/// Exceeding that range returns [`AnalyticsError::Numeric`].
pub fn analyze_execution_costs(
    request: &ExecutionCostRequest<'_>,
) -> Result<ExecutionCostReport, AnalyticsError> {
    if request.fills.len() > MAX_OBSERVATIONS {
        return Err(AnalyticsError::InvalidInput(
            "too many execution cost fills",
        ));
    }
    validate_scope(&request.scope)?;
    if request.decision_at >= request.cutoff {
        return Err(AnalyticsError::InvalidInput(
            "invalid execution cost window",
        ));
    }
    let target_quantity = positive(&request.target_quantity, "nonpositive decision quantity")?;
    let multiplier = positive(&request.multiplier, "nonpositive execution multiplier")?;
    let order_quantity = request
        .order
        .as_ref()
        .map(|order| validate_order(order, &request.scope, &target_quantity))
        .transpose()?;
    let decision_price = request
        .decision_price
        .as_ref()
        .map(|price| {
            validate_boundary_price(
                price,
                &request.scope,
                request.decision_at,
                ExecutionCostPriceRole::Decision,
            )
        })
        .transpose()?;
    let cutoff_price = request
        .cutoff_price
        .as_ref()
        .map(|price| {
            validate_boundary_price(
                price,
                &request.scope,
                request.cutoff,
                ExecutionCostPriceRole::Cutoff,
            )
        })
        .transpose()?;

    let mut totals = CostTotals {
        target_quantity,
        multiplier,
        filled_quantity: BigDecimal::zero(),
        actual_price_quantity: BigDecimal::zero(),
        reference_price_quantity: Some(BigDecimal::zero()),
        net_fees: Some(BigDecimal::zero()),
        decision_price,
        cutoff_price,
    };
    accumulate_fills(request, &mut totals)?;
    if let Some(quantity) = &order_quantity
        && &totals.filled_quantity > quantity
    {
        return Err(AnalyticsError::InvalidInput(
            "fills exceed admitted quantity",
        ));
    }
    let fill_coverage_verified = request.fill_coverage == ExecutionFillCoverage::Verified;
    let completion_verified = validate_completion(
        request,
        order_quantity.as_ref(),
        &totals.filled_quantity,
        fill_coverage_verified,
    )?;
    let metrics = calculate_costs(
        totals,
        request.scope.side,
        fill_coverage_verified,
        completion_verified,
    )?;

    Ok(ExecutionCostReport {
        calculation_version: EXECUTION_COST_CALCULATION_VERSION,
        scope: request.scope.clone(),
        target_quantity: request.target_quantity.clone(),
        multiplier: request.multiplier.clone(),
        decision_at: request.decision_at,
        cutoff: request.cutoff,
        order: request.order.clone(),
        fill_coverage: request.fill_coverage,
        completion: request.completion.clone(),
        decision_price: request.decision_price.clone(),
        cutoff_price: request.cutoff_price.clone(),
        observed_fill_count: request.fills.len(),
        fill_evidence: request
            .fills
            .iter()
            .map(|fill| ExecutionCostFillEvidence {
                trade_id: fill.trade_id.clone(),
                at: fill.at,
                reference_at: fill.reference_at,
                reference: fill.reference.clone(),
                fee_application_ref: fill.fee.as_ref().map(|fee| fee.application_ref.clone()),
            })
            .collect(),
        metrics,
    })
}

fn validate_scope(scope: &ExecutionCostScope) -> Result<(), AnalyticsError> {
    validate_reference(&scope.source_ref, "invalid execution source reference")?;
    validate_reference(&scope.decision_id, "invalid execution decision identifier")?;
    validate_reference(
        scope.account_id.value(),
        "invalid execution account identifier",
    )?;
    if let Some(cluster_id) = &scope.cluster_id {
        validate_reference(cluster_id.value(), "invalid execution cluster identifier")?;
    }
    validate_reference(
        &scope.instrument.to_string(),
        "invalid execution instrument identifier",
    )?;
    validate_reference(&scope.price_basis, "invalid execution price basis")
}

fn validate_order(
    order: &ExecutionCostOrder,
    scope: &ExecutionCostScope,
    target: &BigDecimal,
) -> Result<BigDecimal, AnalyticsError> {
    if order.scope != *scope {
        return Err(AnalyticsError::InvalidInput(
            "admitted order scope mismatch",
        ));
    }
    validate_reference(order.order_id.value(), "invalid execution order identifier")?;
    let quantity = positive(&order.quantity, "nonpositive admitted quantity")?;
    if &quantity > target {
        return Err(AnalyticsError::InvalidInput(
            "admitted quantity exceeds decision quantity",
        ));
    }
    Ok(quantity)
}

fn validate_boundary_price(
    price: &ExecutionCostPrice,
    scope: &ExecutionCostScope,
    boundary: CycleEventKey,
    role: ExecutionCostPriceRole,
) -> Result<BigDecimal, AnalyticsError> {
    if price.role != role || price.anchor != boundary {
        return Err(AnalyticsError::InvalidInput(
            "execution boundary price role or anchor mismatch",
        ));
    }
    validate_price(price, scope)
}

fn validate_price(
    price: &ExecutionCostPrice,
    scope: &ExecutionCostScope,
) -> Result<BigDecimal, AnalyticsError> {
    if price.instrument != scope.instrument
        || price.currency != scope.currency
        || price.price_basis != scope.price_basis
    {
        return Err(AnalyticsError::InvalidInput(
            "execution price basis or scope mismatch",
        ));
    }
    if price.observed_at > price.visible_at || price.visible_at > price.anchor {
        return Err(AnalyticsError::InvalidInput(
            "execution price was not visible at its anchor",
        ));
    }
    validate_reference(
        &price.source_ref,
        "invalid execution price source reference",
    )?;
    validate_reference(
        &price.sampling_basis,
        "invalid execution price sampling basis",
    )?;
    positive(&price.price, "nonpositive execution benchmark price")
}

fn accumulate_fills(
    request: &ExecutionCostRequest<'_>,
    totals: &mut CostTotals,
) -> Result<(), AnalyticsError> {
    let mut trades = BTreeSet::new();
    let mut applications = BTreeSet::new();
    let mut previous = request.decision_at;
    let mut reference_basis = None;
    for fill in request.fills {
        if request
            .order
            .as_ref()
            .is_none_or(|order| fill.order_id != order.order_id)
            || fill.scope != request.scope
        {
            return Err(AnalyticsError::InvalidInput(
                "execution fill scope or order mismatch",
            ));
        }
        if fill.at <= previous || fill.at > request.cutoff {
            return Err(AnalyticsError::InvalidInput(
                "execution fill order or time is invalid",
            ));
        }
        previous = fill.at;
        validate_reference(fill.trade_id.value(), "invalid execution trade identifier")?;
        if !trades.insert(&fill.trade_id) {
            return Err(AnalyticsError::InvalidInput(
                "duplicate execution trade identifier",
            ));
        }
        let quantity = positive(&fill.quantity, "nonpositive execution fill quantity")?;
        let price = positive(&fill.price, "nonpositive execution fill price")?;

        if fill.reference_at.is_some_and(|key| key > fill.at) {
            return Err(AnalyticsError::InvalidInput(
                "slippage reference anchor follows its fill",
            ));
        }
        let reference = if let Some(reference) = &fill.reference {
            if fill.reference_at != Some(reference.anchor)
                || !matches!(&reference.role, ExecutionCostPriceRole::Slippage(trade) if trade == &fill.trade_id)
            {
                return Err(AnalyticsError::InvalidInput(
                    "slippage price role or anchor mismatch",
                ));
            }
            let value = validate_price(reference, &request.scope)?;
            let sampling_basis = reference.sampling_basis.as_str();
            if *reference_basis.get_or_insert(sampling_basis) != sampling_basis {
                return Err(AnalyticsError::InvalidInput(
                    "inconsistent slippage sampling basis",
                ));
            }
            Some(value)
        } else {
            None
        };
        let net_fee = if let Some(fee) = &fill.fee {
            if !applications.insert(fee.application_ref.as_str()) {
                return Err(AnalyticsError::InvalidInput(
                    "duplicate execution fee application",
                ));
            }
            validate_fee(fee, fill)?
        } else {
            None
        };

        totals.actual_price_quantity += &quantity * price;
        totals.reference_price_quantity = totals
            .reference_price_quantity
            .take()
            .zip(reference)
            .map(|(sum, price)| sum + &quantity * price);
        totals.net_fees = totals
            .net_fees
            .take()
            .zip(net_fee)
            .map(|(sum, fee)| sum + fee);
        totals.filled_quantity += quantity;
    }
    Ok(())
}

fn validate_fee(
    fee: &ExecutionCostFee,
    fill: &ExecutionCostFill,
) -> Result<Option<BigDecimal>, AnalyticsError> {
    if fee.scope != fill.scope
        || fee.order_id != fill.order_id
        || fee.trade_id != fill.trade_id
        || fee.currency != fill.scope.currency
    {
        return Err(AnalyticsError::InvalidInput(
            "execution fee scope or trade mismatch",
        ));
    }
    validate_reference(
        &fee.application_ref,
        "invalid execution fee application reference",
    )?;
    let charges = fee.charges.as_ref().map(nonnegative).transpose()?;
    let rebates = fee.rebates.as_ref().map(nonnegative).transpose()?;
    Ok(charges
        .zip(rebates)
        .map(|(charges, rebates)| charges - rebates))
}

fn validate_completion(
    request: &ExecutionCostRequest<'_>,
    admitted_quantity: Option<&BigDecimal>,
    observed_quantity: &BigDecimal,
    fill_coverage_verified: bool,
) -> Result<bool, AnalyticsError> {
    let (scope, key, reference) = match &request.completion {
        ExecutionCostCompletion::Unconfirmed => return Ok(false),
        ExecutionCostCompletion::NeverDispatched {
            scope,
            at,
            source_ref,
        } => {
            if request.order.is_some() || !request.fills.is_empty() {
                return Err(AnalyticsError::InvalidInput(
                    "undispatched decision has an order or fills",
                ));
            }
            (scope, *at, source_ref)
        }
        ExecutionCostCompletion::OrderClosed {
            scope,
            at,
            source_ref,
            order_id,
            filled_quantity,
            unfilled_quantity,
        } => {
            let Some(admitted_quantity) = admitted_quantity.filter(|_| {
                request
                    .order
                    .as_ref()
                    .is_some_and(|order| &order.order_id == order_id)
            }) else {
                return Err(AnalyticsError::InvalidInput(
                    "closed order evidence does not match an admitted order",
                ));
            };
            let filled = nonnegative(filled_quantity)?;
            let unfilled = nonnegative(unfilled_quantity)?;
            if &filled + unfilled != *admitted_quantity
                || observed_quantity > &filled
                || (fill_coverage_verified && observed_quantity != &filled)
            {
                return Err(AnalyticsError::InvalidInput(
                    "closed order quantities contradict execution evidence",
                ));
            }
            (scope, *at, source_ref)
        }
    };
    if *scope != request.scope {
        return Err(AnalyticsError::InvalidInput(
            "execution completion scope mismatch",
        ));
    }
    if key < request.decision_at
        || key > request.cutoff
        || request.fills.last().is_some_and(|fill| fill.at > key)
    {
        return Err(AnalyticsError::InvalidInput(
            "invalid execution completion time",
        ));
    }
    validate_reference(reference, "invalid execution completion reference")?;
    Ok(true)
}

fn positive(value: &OnlyDecimal, reason: &'static str) -> Result<BigDecimal, AnalyticsError> {
    let value = bounded_amount(value, "execution amount outside input range")?;
    if value <= BigDecimal::zero() {
        return Err(AnalyticsError::InvalidInput(reason));
    }
    Ok(value)
}

fn nonnegative(value: &OnlyDecimal) -> Result<BigDecimal, AnalyticsError> {
    let value = bounded_amount(value, "execution amount outside input range")?;
    if value < BigDecimal::zero() {
        return Err(AnalyticsError::InvalidInput(
            "negative execution fee or quantity",
        ));
    }
    Ok(value)
}

#[cfg(test)]
#[path = "tests/execution_costs.rs"]
mod tests;
