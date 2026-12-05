use crate::{
    AnalyticsError, Metric, UnavailableReason,
    money_weighted::money_weighted,
    numeric::{MAX_OBSERVATIONS, bounded_input, compound, divide, output, work},
};
use bigdecimal::{BigDecimal, One, Signed, Zero};
use onlyalpha_domain::{numeric::OnlyDecimal, value::OnlyCurrency};
use std::collections::BTreeMap;

const DAY_NANOS: i128 = 86_400_000_000_000;
const MAX_MWR_DAYS: i128 = 36_600;
const MAX_MWR_FLOWS: usize = 4_096;
pub const CASH_FLOW_RETURN_VERSION: &str = "ANALYTICS_CASH_FLOW_RETURNS@1";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CashFlowBoundary {
    pub time_nanos: i128,
    pub sequence: u64,
    /// Missing evidence is carried as None.
    pub equity: Option<OnlyDecimal>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CashFlowValuation {
    pub before: OnlyDecimal,
    pub after: OnlyDecimal,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExternalCashFlow {
    pub time_nanos: i128,
    pub sequence: u64,
    /// Deposits are positive and withdrawals are negative in account units.
    pub amount: OnlyDecimal,
    pub valuation: Option<CashFlowValuation>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CashFlowDayCount {
    UtcAct365Fixed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CashFlowReturnReport {
    pub calculation_version: &'static str,
    pub currency: OnlyCurrency,
    pub start: CashFlowBoundary,
    pub end: CashFlowBoundary,
    pub flow_count: usize,
    pub day_count: CashFlowDayCount,
    pub time_weighted: Metric<OnlyDecimal>,
    pub money_weighted: Metric<OnlyDecimal>,
}

struct Flow {
    day: i128,
    amount: BigDecimal,
    valuation: Option<(BigDecimal, BigDecimal)>,
}

fn nonnegative(value: &OnlyDecimal) -> Result<BigDecimal, AnalyticsError> {
    let value = bounded_input(value)?;
    if value.is_negative() {
        return Err(AnalyticsError::InvalidInput("negative boundary equity"));
    }
    Ok(value)
}

/// Compute window TWR and annualized MWR for a single currency.
/// The caller establishes provenance for the supplied amounts and valuations.
pub fn analyze_cash_flows(
    currency: OnlyCurrency,
    start: CashFlowBoundary,
    end: CashFlowBoundary,
    flows: &[ExternalCashFlow],
) -> Result<CashFlowReturnReport, AnalyticsError> {
    let elapsed = end
        .time_nanos
        .checked_sub(start.time_nanos)
        .filter(|elapsed| *elapsed >= 0)
        .ok_or(AnalyticsError::InvalidInput(
            "unrepresentable or negative cash-flow window",
        ))?;
    if end.sequence < start.sequence || (elapsed > 0 && end.sequence == start.sequence) {
        return Err(AnalyticsError::InvalidInput(
            "invalid cash-flow boundary sequence",
        ));
    }
    if flows.len() > MAX_OBSERVATIONS {
        return Err(AnalyticsError::InvalidInput(
            "too many cash-flow observations",
        ));
    }
    let entry_equity = start.equity.as_ref().map(nonnegative).transpose()?;
    let exit_equity = end.equity.as_ref().map(nonnegative).transpose()?;
    let mut normalized = Vec::with_capacity(flows.len());
    let mut previous_time = start.time_nanos;
    let mut previous_sequence = start.sequence;
    for flow in flows {
        if flow.time_nanos < previous_time
            || flow.time_nanos > end.time_nanos
            || flow.sequence <= previous_sequence
            || flow.sequence >= end.sequence
        {
            return Err(AnalyticsError::InvalidInput(
                "cash flow outside window or out of order",
            ));
        }
        previous_time = flow.time_nanos;
        previous_sequence = flow.sequence;
        let amount = bounded_input(&flow.amount)?;
        let valuation = flow
            .valuation
            .as_ref()
            .map(|value| {
                let before = nonnegative(&value.before)?;
                let after = nonnegative(&value.after)?;
                if &before + &amount != after {
                    return Err(AnalyticsError::InvalidInput(
                        "flow valuation does not reconcile",
                    ));
                }
                Ok((before, after))
            })
            .transpose()?;
        if !amount.is_zero() {
            normalized.push(Flow {
                day: flow.time_nanos.div_euclid(DAY_NANOS),
                amount,
                valuation,
            });
        }
    }
    let (time_weighted, money_weighted) = match (entry_equity, exit_equity) {
        (Some(_), Some(_)) if elapsed == 0 => unavailable_pair(UnavailableReason::EmptyWindow),
        (Some(entry), Some(exit)) => (
            time_weighted(&entry, &exit, &normalized)
                .unwrap_or(Metric::Unavailable(UnavailableReason::NumericUncertain)),
            by_investor_days(
                start.time_nanos.div_euclid(DAY_NANOS),
                end.time_nanos.div_euclid(DAY_NANOS),
                entry,
                exit,
                &normalized,
            ),
        ),
        _ => unavailable_pair(UnavailableReason::MissingValuation),
    };
    Ok(CashFlowReturnReport {
        calculation_version: CASH_FLOW_RETURN_VERSION,
        currency,
        start,
        end,
        flow_count: normalized.len(),
        day_count: CashFlowDayCount::UtcAct365Fixed,
        time_weighted,
        money_weighted,
    })
}

type Metrics = (Metric<OnlyDecimal>, Metric<OnlyDecimal>);

fn unavailable_pair(reason: UnavailableReason) -> Metrics {
    (Metric::Unavailable(reason), Metric::Unavailable(reason))
}

fn time_weighted(
    entry: &BigDecimal,
    exit: &BigDecimal,
    flows: &[Flow],
) -> Result<Metric<OnlyDecimal>, AnalyticsError> {
    if entry.is_zero() {
        return Ok(Metric::Unavailable(UnavailableReason::NonPositiveBasis));
    }
    let mut wealth = BigDecimal::one();
    let mut base = entry;
    for flow in flows {
        let Some((before, after)) = &flow.valuation else {
            return Ok(Metric::Unavailable(UnavailableReason::MissingValuation));
        };
        if before.is_zero() || after.is_zero() {
            return Ok(Metric::Unavailable(UnavailableReason::NonPositiveBasis));
        }
        wealth = compound(&wealth, divide(before, base)?)?;
        base = after;
    }
    let wealth = compound(&wealth, divide(exit, base)?)?;
    Ok(Metric::Value(output(work(wealth - BigDecimal::one())?)?))
}

fn by_investor_days(
    first_day: i128,
    last_day: i128,
    entry: BigDecimal,
    exit: BigDecimal,
    flows: &[Flow],
) -> Metric<OnlyDecimal> {
    let days = last_day - first_day;
    if days == 0 {
        return Metric::Unavailable(UnavailableReason::SameUtcDay);
    }
    if days > MAX_MWR_DAYS || flows.len() > MAX_MWR_FLOWS {
        return Metric::Unavailable(UnavailableReason::ResourceLimit);
    }
    let mut daily = BTreeMap::from([(0, -entry), (days as u32, exit)]);
    for flow in flows {
        *daily.entry((flow.day - first_day) as u32).or_default() -= &flow.amount;
    }
    let polynomial: Vec<_> = daily
        .into_iter()
        .filter(|(_, amount)| !amount.is_zero())
        .collect();
    money_weighted(&polynomial)
}

#[cfg(test)]
#[path = "tests/cash_flows.rs"]
mod tests;
