use bigdecimal::{BigDecimal, Zero};
use onlyalpha_domain::{enums::OnlyOrderSide, numeric::OnlyDecimal};

use crate::{
    AnalyticsError, Metric, UnavailableReason,
    numeric::{domain, output, output_ratio},
};

const BASIS_POINTS_PER_UNIT: u32 = 10_000;

/// Execution costs for one decision, with positive amounts denoting costs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExecutionCostMetrics {
    /// Exact quantity filled through the evaluation cutoff.
    pub filled_quantity: Metric<OnlyDecimal>,
    /// Exact residual of the original decision after confirmed completion.
    pub unexecuted_quantity: Metric<OnlyDecimal>,
    /// Signed price difference from the per-fill reference prices.
    pub slippage_amount: Metric<OnlyDecimal>,
    /// Slippage divided by the reference notional of the filled quantity.
    pub slippage_bps: Metric<OnlyDecimal>,
    /// Signed difference between execution prices and the decision price.
    pub executed_price_cost: Metric<OnlyDecimal>,
    /// Signed change from decision to cutoff price on the decision residual.
    pub opportunity_cost: Metric<OnlyDecimal>,
    /// Sum of applied per-fill charges less rebates.
    pub net_fees: Metric<OnlyDecimal>,
    /// Executed price cost, opportunity cost and net fees combined.
    pub implementation_shortfall: Metric<OnlyDecimal>,
    /// Implementation shortfall divided by the original decision notional.
    pub implementation_shortfall_bps: Metric<OnlyDecimal>,
}

pub(super) struct CostTotals {
    pub(super) target_quantity: BigDecimal,
    pub(super) multiplier: BigDecimal,
    pub(super) filled_quantity: BigDecimal,
    pub(super) actual_price_quantity: BigDecimal,
    pub(super) reference_price_quantity: Option<BigDecimal>,
    pub(super) net_fees: Option<BigDecimal>,
    pub(super) decision_price: Option<BigDecimal>,
    pub(super) cutoff_price: Option<BigDecimal>,
}

pub(super) fn calculate_costs(
    totals: CostTotals,
    side: OnlyOrderSide,
    fill_coverage_verified: bool,
    completion_verified: bool,
) -> Result<ExecutionCostMetrics, AnalyticsError> {
    if !fill_coverage_verified {
        let unavailable = Metric::Unavailable(UnavailableReason::MissingFillCoverage);
        return Ok(ExecutionCostMetrics {
            filled_quantity: unavailable.clone(),
            unexecuted_quantity: unavailable.clone(),
            slippage_amount: unavailable.clone(),
            slippage_bps: unavailable.clone(),
            executed_price_cost: unavailable.clone(),
            opportunity_cost: unavailable.clone(),
            net_fees: unavailable.clone(),
            implementation_shortfall: unavailable.clone(),
            implementation_shortfall_bps: unavailable,
        });
    }

    let signed_multiplier = match side {
        OnlyOrderSide::Buy => totals.multiplier.clone(),
        OnlyOrderSide::Sell => -&totals.multiplier,
    };
    let unexecuted_quantity = completion_verified
        .then(|| &totals.target_quantity - &totals.filled_quantity)
        .ok_or(UnavailableReason::MissingCompletion);
    let decision_price = totals
        .decision_price
        .as_ref()
        .ok_or(UnavailableReason::MissingDecisionPrice);

    let slippage = if totals.filled_quantity.is_zero() {
        Err(UnavailableReason::EmptySample)
    } else {
        totals
            .reference_price_quantity
            .as_ref()
            .map(|reference| {
                (
                    (&totals.actual_price_quantity - reference) * &signed_multiplier,
                    reference * &totals.multiplier,
                )
            })
            .ok_or(UnavailableReason::MissingExecutionReference)
    };
    let executed_price_cost = if totals.filled_quantity.is_zero() {
        Ok(BigDecimal::zero())
    } else {
        decision_price.map(|price| {
            (&totals.actual_price_quantity - &totals.filled_quantity * price) * &signed_multiplier
        })
    };
    let opportunity_cost = unexecuted_quantity
        .as_ref()
        .map_err(|&reason| reason)
        .and_then(|quantity| {
            if quantity.is_zero() {
                return Ok(BigDecimal::zero());
            }
            let price = decision_price?;
            let cutoff = totals
                .cutoff_price
                .as_ref()
                .ok_or(UnavailableReason::MissingCutoffPrice)?;
            Ok(quantity * (cutoff - price) * &signed_multiplier)
        });
    let net_fees = totals.net_fees.ok_or(UnavailableReason::MissingFeeEvidence);

    // Compute the total and both denominators before rounding any of the published amounts.
    let shortfall = unexecuted_quantity
        .as_ref()
        .map_err(|&reason| reason)
        .and_then(|_| {
            let price = decision_price?;
            let executed = executed_price_cost.as_ref().map_err(|&reason| reason)?;
            let opportunity = opportunity_cost.as_ref().map_err(|&reason| reason)?;
            let fees = net_fees.as_ref().map_err(|&reason| reason)?;
            Ok((
                executed + opportunity + fees,
                &totals.target_quantity * price * &totals.multiplier,
            ))
        });

    let (slippage_amount, slippage_bps) = publish_with_bps(slippage)?;
    let (implementation_shortfall, implementation_shortfall_bps) = publish_with_bps(shortfall)?;
    Ok(ExecutionCostMetrics {
        filled_quantity: Metric::Value(domain(&totals.filled_quantity)?),
        unexecuted_quantity: publish(unexecuted_quantity, |quantity| domain(&quantity))?,
        slippage_amount,
        slippage_bps,
        executed_price_cost: publish(executed_price_cost, output)?,
        opportunity_cost: publish(opportunity_cost, output)?,
        net_fees: publish(net_fees, output)?,
        implementation_shortfall,
        implementation_shortfall_bps,
    })
}

fn publish(
    value: Result<BigDecimal, UnavailableReason>,
    format: impl FnOnce(BigDecimal) -> Result<OnlyDecimal, AnalyticsError>,
) -> Result<Metric<OnlyDecimal>, AnalyticsError> {
    match value {
        Ok(value) => Ok(Metric::Value(format(value)?)),
        Err(reason) => Ok(Metric::Unavailable(reason)),
    }
}

fn publish_with_bps(
    cost: Result<(BigDecimal, BigDecimal), UnavailableReason>,
) -> Result<(Metric<OnlyDecimal>, Metric<OnlyDecimal>), AnalyticsError> {
    match cost {
        Ok((amount, basis)) => {
            let bps = output_ratio(&(&amount * BASIS_POINTS_PER_UNIT), &basis)?;
            Ok((Metric::Value(output(amount)?), Metric::Value(bps)))
        }
        Err(reason) => Ok((Metric::Unavailable(reason), Metric::Unavailable(reason))),
    }
}
