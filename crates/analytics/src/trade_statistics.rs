use crate::{
    AnalyticsError, Metric, PositionCycle, PositionCycleScope, UnavailableReason,
    numeric::{MAX_OBSERVATIONS, output_ratio},
    position_cycle::bounded_position_amount,
};
use bigdecimal::{BigDecimal, Signed, Zero};
use onlyalpha_domain::numeric::OnlyDecimal;
use std::{cmp::Ordering, collections::BTreeSet};

pub const TRADE_STATISTICS_VERSION: &str = "ANALYTICS_TRADE_STATISTICS@2";

/// A caller-verified flat-to-flat cycle and its economic amounts in the report currency.
/// The caller verifies the currency projection when a fee component comes from another currency.
/// `None` records missing evidence. Use `Some` with zero for a verified zero amount.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClosedPositionCycle {
    pub cycle: PositionCycle,
    /// Exact gross realized PnL for the full cycle, excluding funding, deposits, withdrawals,
    /// settlement accounting rounding adjustments, and costs outside the cycle attribution.
    pub gross_realized_pnl: Option<OnlyDecimal>,
    /// Nonnegative total of actual charges, counting each applied opening and closing fill once.
    pub charges: Option<OnlyDecimal>,
    /// Nonnegative total of actual rebates, counting each applied opening and closing fill once.
    pub rebates: Option<OnlyDecimal>,
}

/// The supplied cycles must be the complete sample closing in `[start_ns, end_ns)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TradeStatisticsSettings {
    pub scope: PositionCycleScope,
    pub start_ns: i128,
    pub end_ns: i128,
}

impl TradeStatisticsSettings {
    /// Maximum number of closed cycles in a single complete report.
    pub const MAX_CYCLES: usize = MAX_OBSERVATIONS;
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TradeOutcomeCounts {
    pub winning: usize,
    pub losing: usize,
    pub break_even: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HoldingPeriod {
    pub cycle: PositionCycle,
    pub elapsed_nanos: u128,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TradeStatisticsReport {
    pub calculation_version: &'static str,
    pub settings: TradeStatisticsSettings,
    pub sample_count: usize,
    pub complete_pnl_count: usize,
    pub outcomes: Metric<TradeOutcomeCounts>,
    /// One observation for each input cycle, in input order, even if its PnL is unknown.
    pub holding_periods: Vec<HoldingPeriod>,
    pub win_rate: Metric<OnlyDecimal>,
    pub profit_factor: Metric<OnlyDecimal>,
    /// Mean positive net PnL divided by the magnitude of mean negative net PnL.
    /// Break-even cycles are excluded from both groups.
    pub payoff_ratio: Metric<OnlyDecimal>,
    /// Mean net realized PnL in the report currency per closed cycle.
    pub expectancy: Metric<OnlyDecimal>,
}

/// Calculate trading statistics for a single frozen, caller-verified scope and close window.
/// This checks the supplied cycle shape and amounts. The caller establishes that cycle and fee
/// evidence belongs to the scope and that the submitted sample covers the window.
/// Published decimal results must have magnitude below `10^16` after rounding. Results outside
/// this range return [`AnalyticsError::Numeric`].
pub fn analyze_closed_trades(
    cycles: &[ClosedPositionCycle],
    settings: &TradeStatisticsSettings,
) -> Result<TradeStatisticsReport, AnalyticsError> {
    settings.scope.validate()?;
    if settings.start_ns >= settings.end_ns {
        return Err(AnalyticsError::InvalidInput(
            "invalid trade statistics window",
        ));
    }
    if cycles.len() > TradeStatisticsSettings::MAX_CYCLES {
        return Err(AnalyticsError::InvalidInput(
            "too many closed position cycles",
        ));
    }

    let mut periods = Vec::with_capacity(cycles.len());
    let mut cycle_ids = BTreeSet::new();
    let mut ordered_cycles = Vec::with_capacity(cycles.len());
    let mut outcomes = TradeOutcomeCounts::default();
    let mut gains = BigDecimal::zero();
    let mut losses = BigDecimal::zero();
    for sample in cycles {
        let cycle = &sample.cycle;
        let elapsed_nanos = cycle.holding_period_nanos()?;
        if cycle.scope != settings.scope {
            return Err(AnalyticsError::InvalidInput(
                "trade statistics scope mismatch",
            ));
        }
        if !(settings.start_ns..settings.end_ns).contains(&cycle.closed.unix_nanos) {
            return Err(AnalyticsError::InvalidInput(
                "position cycle closes outside report window",
            ));
        }
        if !cycle_ids.insert((
            cycle.instrument.symbol(),
            cycle.instrument.venue(),
            &cycle.cycle_id,
        )) {
            return Err(AnalyticsError::InvalidInput("duplicate position cycle"));
        }

        ordered_cycles.push(cycle);
        periods.push(HoldingPeriod {
            cycle: cycle.clone(),
            elapsed_nanos,
        });
        if let Some(net) = net_realized_pnl(sample)? {
            match net.cmp(&BigDecimal::zero()) {
                Ordering::Greater => {
                    outcomes.winning += 1;
                    gains += net;
                }
                Ordering::Less => {
                    outcomes.losing += 1;
                    losses -= net;
                }
                Ordering::Equal => outcomes.break_even += 1,
            }
        }
    }

    ordered_cycles.sort_unstable_by_key(|&cycle| {
        (
            cycle.instrument.symbol(),
            cycle.instrument.venue(),
            cycle.opened,
        )
    });
    if ordered_cycles
        .windows(2)
        .any(|pair| pair[0].instrument == pair[1].instrument && pair[0].closed >= pair[1].opened)
    {
        return Err(AnalyticsError::InvalidInput("overlapping position cycles"));
    }

    let sample_count = cycles.len();
    let complete_pnl_count = outcomes.winning + outcomes.losing + outcomes.break_even;
    let outcomes_metric = if complete_pnl_count == sample_count {
        Metric::Value(outcomes)
    } else {
        Metric::Unavailable(UnavailableReason::MissingTradePnl)
    };
    let [win_rate, profit_factor, payoff_ratio, expectancy] =
        if sample_count == 0 || complete_pnl_count < sample_count {
            let reason = if sample_count == 0 {
                UnavailableReason::EmptySample
            } else {
                UnavailableReason::MissingTradePnl
            };
            std::array::from_fn(|_| Metric::Unavailable(reason))
        } else {
            let count = BigDecimal::from(sample_count as u64);
            let winning = BigDecimal::from(outcomes.winning as u64);
            let win_rate = Metric::Value(output_ratio(&winning, &count)?);
            let profit_factor = if losses.is_zero() {
                Metric::Unavailable(UnavailableReason::ZeroDenominator)
            } else {
                Metric::Value(output_ratio(&gains, &losses)?)
            };
            let payoff_ratio = if outcomes.winning == 0 || outcomes.losing == 0 {
                Metric::Unavailable(UnavailableReason::InsufficientSample)
            } else {
                // Use the original totals so neither group mean is rounded before division.
                Metric::Value(output_ratio(
                    &(&gains * BigDecimal::from(outcomes.losing as u64)),
                    &(&losses * &winning),
                )?)
            };
            let expectancy = Metric::Value(output_ratio(&(gains - losses), &count)?);
            [win_rate, profit_factor, payoff_ratio, expectancy]
        };

    Ok(TradeStatisticsReport {
        calculation_version: TRADE_STATISTICS_VERSION,
        settings: settings.clone(),
        sample_count,
        complete_pnl_count,
        outcomes: outcomes_metric,
        holding_periods: periods,
        win_rate,
        profit_factor,
        payoff_ratio,
        expectancy,
    })
}

fn net_realized_pnl(sample: &ClosedPositionCycle) -> Result<Option<BigDecimal>, AnalyticsError> {
    let gross = sample
        .gross_realized_pnl
        .as_ref()
        .map(bounded_position_amount)
        .transpose()?;
    let charges = sample
        .charges
        .as_ref()
        .map(bounded_position_amount)
        .transpose()?;
    let rebates = sample
        .rebates
        .as_ref()
        .map(bounded_position_amount)
        .transpose()?;
    if charges.as_ref().is_some_and(BigDecimal::is_negative)
        || rebates.as_ref().is_some_and(BigDecimal::is_negative)
    {
        return Err(AnalyticsError::InvalidInput(
            "position cycle fee amounts must be nonnegative",
        ));
    }
    match (gross, charges, rebates) {
        (Some(gross), Some(charges), Some(rebates)) => Ok(Some(gross - charges + rebates)),
        _ => Ok(None),
    }
}

#[cfg(test)]
#[path = "tests/trade_statistics.rs"]
mod tests;
