//! 共享协方差、完整基准与事前风险上限。

use super::covariance::{
    MAX_INSTRUMENTS, align_covariance, check_positive_definite, dot, matrix_product,
};
use super::exact::{COEFFICIENT_MAX, COEFFICIENT_MIN, ensure_coefficient};
use super::{
    Allocation, Budget, PortfolioError, RiskCap, RiskCovariance, RiskLimits, Selected,
    TrackingErrorLimit, canonical, canonical_risk, numeric,
};
use onlyalpha_domain::numeric::{OnlyDecimal, only_add, only_multiply, only_subtract};
use std::collections::BTreeMap;

mod solver;

struct RiskModel {
    covariance: Vec<Vec<OnlyDecimal>>,
    covariance_selected: Vec<Vec<OnlyDecimal>>,
    selected_indices: Vec<usize>,
    benchmark: Option<Vec<OnlyDecimal>>,
    benchmark_exposures: Option<Vec<OnlyDecimal>>,
    variance_cap: Option<OnlyDecimal>,
    tracking_cap: Option<OnlyDecimal>,
}

struct MeasuredRisk {
    variance: OnlyDecimal,
    tracking: Option<OnlyDecimal>,
    denominator_squared: OnlyDecimal,
}

pub(super) fn construct(
    selected: &[Selected<'_>],
    budget: &Budget,
    min_cash_weight: &OnlyDecimal,
    covariance: &RiskCovariance<'_>,
    limits: &RiskLimits<'_>,
) -> Result<Allocation, PortfolioError> {
    let model = RiskModel::new(selected, covariance, limits)?;
    budget.require_minimum_cash(min_cash_weight)?;
    solver::construct(selected, budget, &model)
}

impl RiskModel {
    fn new(
        selected: &[Selected<'_>],
        input: &RiskCovariance<'_>,
        limits: &RiskLimits<'_>,
    ) -> Result<Self, PortfolioError> {
        if input.period.is_empty()
            || input.period.trim() != input.period
            || input.period.chars().any(char::is_control)
        {
            return Err(PortfolioError::InvalidInput(
                "invalid covariance risk period",
            ));
        }
        let variance_cap = limits
            .max_volatility
            .map(|cap| cap_squared(cap, input.period))
            .transpose()?;
        let tracking_cap = limits
            .tracking_error
            .map(|tracking| cap_squared(tracking.cap, input.period))
            .transpose()?;
        let mut weights = limits
            .tracking_error
            .map(benchmark_weights)
            .transpose()?
            .unwrap_or_default();
        let zero: OnlyDecimal = "0".parse()?;
        for asset in selected {
            weights
                .entry(asset.key.clone())
                .or_insert_with(|| zero.clone());
        }
        if weights.len() > MAX_INSTRUMENTS || input.instruments.len() != weights.len() {
            return Err(PortfolioError::InvalidInput(
                "risk covariance must cover the selected and benchmark asset union",
            ));
        }
        let keys: Vec<_> = weights.keys().map(String::as_str).collect();
        let covariance = align_covariance(&keys, input.instruments, input.covariance)?;
        check_positive_definite(&covariance)?;
        let selected_indices = selected
            .iter()
            .map(|asset| {
                keys.binary_search(&asset.key.as_str())
                    .map_err(|_| numeric("selected asset lost from the risk axis"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let covariance_selected = selected_indices
            .iter()
            .map(|&row| {
                selected_indices
                    .iter()
                    .map(|&column| covariance[row][column].clone())
                    .collect()
            })
            .collect();
        let benchmark = limits
            .tracking_error
            .map(|_| weights.into_values().collect::<Vec<_>>());
        let benchmark_exposures = benchmark
            .as_ref()
            .map(|benchmark| {
                selected_indices
                    .iter()
                    .map(|&row| dot(&covariance[row], benchmark))
                    .collect::<Result<Vec<_>, _>>()
            })
            .transpose()?;
        Ok(Self {
            covariance,
            covariance_selected,
            selected_indices,
            benchmark,
            benchmark_exposures,
            variance_cap,
            tracking_cap,
        })
    }

    fn measure(
        &self,
        numerators: &[OnlyDecimal],
        denominator: &OnlyDecimal,
    ) -> Result<MeasuredRisk, PortfolioError> {
        let zero: OnlyDecimal = "0".parse()?;
        if denominator <= &zero || numerators.len() != self.selected_indices.len() {
            return Err(numeric("risk weights have an invalid shape or denominator"));
        }
        let mut weights = vec![zero; self.covariance.len()];
        for (&index, numerator) in self.selected_indices.iter().zip(numerators) {
            weights[index] = numerator.clone();
        }
        let variance = self.quadratic_form(&weights)?;
        let tracking = self
            .benchmark
            .as_ref()
            .map(|benchmark| {
                let active = weights
                    .iter()
                    .zip(benchmark)
                    .map(|(weight, base)| only_subtract(weight, &only_multiply(base, denominator)?))
                    .collect::<Result<Vec<_>, _>>()?;
                self.quadratic_form(&active)
            })
            .transpose()?;
        let denominator_squared = only_multiply(denominator, denominator)?;
        ensure_risk_coefficient(&denominator_squared)?;
        Ok(MeasuredRisk {
            variance,
            tracking,
            denominator_squared,
        })
    }

    fn quadratic_form(&self, weights: &[OnlyDecimal]) -> Result<OnlyDecimal, PortfolioError> {
        let product = matrix_product(&self.covariance, weights)?;
        let squared_risk = dot(weights, &product)?;
        if squared_risk < "0".parse()? {
            return Err(numeric(
                "positive definite covariance produced negative squared risk",
            ));
        }
        ensure_risk_coefficient(&squared_risk)?;
        Ok(squared_risk)
    }

    fn allows(&self, risk: &MeasuredRisk) -> Result<bool, PortfolioError> {
        if let Some(cap) = &self.variance_cap
            && risk.variance > only_multiply(cap, &risk.denominator_squared)?
        {
            return Ok(false);
        }
        if let Some(cap) = &self.tracking_cap {
            let tracking = risk
                .tracking
                .as_ref()
                .ok_or_else(|| numeric("missing tracking risk"))?;
            return Ok(tracking <= &only_multiply(cap, &risk.denominator_squared)?);
        }
        Ok(true)
    }
}

fn ensure_risk_coefficient(value: &OnlyDecimal) -> Result<(), PortfolioError> {
    ensure_coefficient(value, &COEFFICIENT_MIN.parse()?, &COEFFICIENT_MAX.parse()?)
}

fn cap_squared(cap: RiskCap<'_>, period: &str) -> Result<OnlyDecimal, PortfolioError> {
    if cap.period != period {
        return Err(PortfolioError::InvalidInput(
            "risk cap period does not match covariance",
        ));
    }
    let maximum = canonical_risk(cap.limit, "risk cap precision")?;
    if maximum < "0".parse()? {
        return Err(PortfolioError::InvalidInput("risk cap must be nonnegative"));
    }
    Ok(only_multiply(&maximum, &maximum)?)
}

fn benchmark_weights(
    input: TrackingErrorLimit<'_>,
) -> Result<BTreeMap<String, OnlyDecimal>, PortfolioError> {
    if input.benchmark_weights.len() > MAX_INSTRUMENTS {
        return Err(PortfolioError::InvalidInput(
            "benchmark axis exceeds 128 instruments",
        ));
    }
    let zero: OnlyDecimal = "0".parse()?;
    let one: OnlyDecimal = "1".parse()?;
    let mut sum = canonical(input.benchmark_cash_weight, "benchmark cash precision")?;
    if sum < zero || sum > one {
        return Err(PortfolioError::InvalidInput(
            "benchmark cash outside [0, 1]",
        ));
    }
    let mut weights = BTreeMap::new();
    for (asset, weight) in input.benchmark_weights {
        let weight = canonical(weight, "benchmark weight precision")?;
        if weight <= zero || weight > one {
            return Err(PortfolioError::InvalidInput(
                "benchmark weight outside (0, 1]",
            ));
        }
        sum = only_add(&sum, &weight)?;
        if weights.insert(asset.to_string(), weight).is_some() {
            return Err(PortfolioError::InvalidInput(
                "duplicate benchmark instrument",
            ));
        }
    }
    if sum != one {
        return Err(PortfolioError::InvalidInput(
            "benchmark asset weights and cash must sum to one",
        ));
    }
    Ok(weights)
}

#[cfg(test)]
#[path = "tests/risk_limits.rs"]
mod tests;
