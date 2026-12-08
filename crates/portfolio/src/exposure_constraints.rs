//! 冻结的行业分类与基准权重约束。

use super::capped_allocation::validate_weights;
use super::exposure_weights::{self, PreparedExposure};
use super::{
    ActiveWeightConstraint, ActiveWeightLimit, Budget, ExposureConstraints, GroupWeightConstraint,
    PortfolioError, Selected, canonical, numeric,
};
use onlyalpha_domain::numeric::{OnlyDecimal, only_add, only_multiply, only_subtract};
use std::collections::BTreeMap;

const MAX_GROUPS: usize = 256;
const MAX_BENCHMARK_ASSETS: usize = 256;

#[derive(Clone)]
pub(super) struct WeightBand {
    pub(super) lower: OnlyDecimal,
    pub(super) upper: OnlyDecimal,
}

#[derive(Clone)]
pub(super) struct ExposureGroup {
    pub(super) members: Vec<usize>,
    pub(super) band: WeightBand,
}

pub(super) struct ExposureGeometry {
    pub(super) assets: Vec<WeightBand>,
    pub(super) groups: Vec<ExposureGroup>,
}

pub(super) struct ExposureLimits {
    asset_count: usize,
    groups: Vec<ExposureGroup>,
    active: Option<BenchmarkWeights>,
    min_cash_weight: OnlyDecimal,
}

struct BenchmarkWeights {
    selected: Vec<ActiveWeightLimit>,
    excluded: Vec<ActiveWeightLimit>,
    cash: ActiveWeightLimit,
}

impl ExposureLimits {
    pub(super) fn new(
        selected: &[Selected<'_>],
        exposure: &ExposureConstraints<'_>,
        min_cash_weight: OnlyDecimal,
    ) -> Result<Self, PortfolioError> {
        let groups = exposure
            .group_weights
            .map(|group| normalize_groups(group, selected))
            .transpose()?
            .unwrap_or_default();
        let active = exposure
            .active_weights
            .map(|active| BenchmarkWeights::new(active, selected))
            .transpose()?;
        Ok(Self {
            asset_count: selected.len(),
            groups,
            active,
            min_cash_weight,
        })
    }

    pub(super) fn prepare(&self, budget: &Budget) -> Result<PreparedExposure, PortfolioError> {
        let one = "1".parse()?;
        if let Some(reason) = self.fixed_violation(budget, &one)? {
            return Err(PortfolioError::Infeasible(reason));
        }
        exposure_weights::prepare(self.geometry(budget)?, budget)
    }

    pub(super) fn allows_single_unit(
        &self,
        asset: usize,
        budget: &Budget,
    ) -> Result<bool, PortfolioError> {
        if budget.invested_weight > budget.max_weight {
            return Ok(false);
        }
        let mut weights = vec!["0".parse()?; self.asset_count];
        *weights
            .get_mut(asset)
            .ok_or_else(|| numeric("single-unit exposure asset is outside the selected axis"))? =
            budget.invested_weight.clone();
        Ok(self.violation(&weights, &"1".parse()?, budget)?.is_none())
    }

    pub(super) fn verify(
        &self,
        weights: &[OnlyDecimal],
        denominator: &OnlyDecimal,
        budget: &Budget,
    ) -> Result<(), PortfolioError> {
        validate_weights(weights, denominator, budget)?;
        if let Some(reason) = self.violation(weights, denominator, budget)? {
            return Err(numeric(reason));
        }
        Ok(())
    }

    fn geometry(&self, budget: &Budget) -> Result<ExposureGeometry, PortfolioError> {
        let zero: OnlyDecimal = "0".parse()?;
        let full_band = WeightBand {
            lower: zero.clone(),
            upper: budget.max_weight.clone(),
        };
        let assets = if let Some(active) = &self.active {
            active
                .selected
                .iter()
                .map(|limit| {
                    let mut lower = only_subtract(&limit.benchmark_weight, &limit.max_underweight)?;
                    let mut upper = only_add(&limit.benchmark_weight, &limit.max_overweight)?;
                    if lower < zero {
                        lower = zero.clone();
                    }
                    if upper > budget.max_weight {
                        upper = budget.max_weight.clone();
                    }
                    Ok(WeightBand { lower, upper })
                })
                .collect::<Result<_, PortfolioError>>()?
        } else {
            vec![full_band; self.asset_count]
        };
        let groups = if self.groups.is_empty() {
            vec![ExposureGroup {
                members: (0..self.asset_count).collect(),
                band: WeightBand {
                    lower: zero,
                    upper: "1".parse()?,
                },
            }]
        } else {
            self.groups.clone()
        };
        Ok(ExposureGeometry { assets, groups })
    }

    fn fixed_violation(
        &self,
        budget: &Budget,
        denominator: &OnlyDecimal,
    ) -> Result<Option<&'static str>, PortfolioError> {
        if budget.cash_weight < self.min_cash_weight {
            return Ok(Some("cash weight below minimum"));
        }
        let Some(active) = &self.active else {
            return Ok(None);
        };
        let cash = only_multiply(&budget.cash_weight, denominator)?;
        if !within_active(&active.cash, &cash, denominator)? {
            return Ok(Some("cash violates its active weight limits"));
        }
        // 未入选的基准标的目标为零，非负超配限额必然满足。
        if active
            .excluded
            .iter()
            .any(|limit| limit.benchmark_weight > limit.max_underweight)
        {
            return Ok(Some(
                "excluded benchmark asset violates its underweight limit",
            ));
        }
        Ok(None)
    }

    fn violation(
        &self,
        weights: &[OnlyDecimal],
        denominator: &OnlyDecimal,
        budget: &Budget,
    ) -> Result<Option<&'static str>, PortfolioError> {
        if weights.len() != self.asset_count {
            return Err(numeric("exposure weights do not match the selected axis"));
        }
        if let Some(reason) = self.fixed_violation(budget, denominator)? {
            return Ok(Some(reason));
        }
        if let Some(active) = &self.active {
            for (weight, limit) in weights.iter().zip(&active.selected) {
                if !within_active(limit, weight, denominator)? {
                    return Ok(Some("asset violates its active weight limits"));
                }
            }
        }
        for group in &self.groups {
            let total = group
                .members
                .iter()
                .try_fold("0".parse()?, |sum, &index| only_add(&sum, &weights[index]))?;
            if total < only_multiply(&group.band.lower, denominator)?
                || total > only_multiply(&group.band.upper, denominator)?
            {
                return Ok(Some("group violates its weight limits"));
            }
        }
        Ok(None)
    }
}

fn within_active(
    limit: &ActiveWeightLimit,
    weight: &OnlyDecimal,
    denominator: &OnlyDecimal,
) -> Result<bool, PortfolioError> {
    let benchmark = only_multiply(&limit.benchmark_weight, denominator)?;
    if weight < &benchmark {
        Ok(only_subtract(&benchmark, weight)?
            <= only_multiply(&limit.max_underweight, denominator)?)
    } else {
        Ok(
            only_subtract(weight, &benchmark)?
                <= only_multiply(&limit.max_overweight, denominator)?,
        )
    }
}

impl BenchmarkWeights {
    fn new(
        input: ActiveWeightConstraint<'_>,
        selected: &[Selected<'_>],
    ) -> Result<Self, PortfolioError> {
        if input.assets.len() > MAX_BENCHMARK_ASSETS + selected.len() {
            return Err(PortfolioError::InvalidInput(
                "benchmark asset axis exceeds its input limit",
            ));
        }
        let cash = normalize_active(input.cash)?;
        let mut sum = cash.benchmark_weight.clone();
        let mut positive = 0;
        let mut assets = BTreeMap::new();
        for (id, limit) in input.assets {
            let limit = normalize_active(limit)?;
            if !limit.benchmark_weight.is_zero() {
                positive += 1;
            }
            sum = only_add(&sum, &limit.benchmark_weight)?;
            if assets.insert(id.to_string(), limit).is_some() {
                return Err(PortfolioError::InvalidInput(
                    "duplicate active weight instrument",
                ));
            }
        }
        if positive > MAX_BENCHMARK_ASSETS {
            return Err(PortfolioError::InvalidInput(
                "benchmark snapshot exceeds 256 positive asset weights",
            ));
        }
        if sum != "1".parse()? {
            return Err(PortfolioError::InvalidInput(
                "benchmark asset weights and cash must sum to one",
            ));
        }
        let selected = selected
            .iter()
            .map(|asset| {
                assets
                    .remove(&asset.key)
                    .ok_or(PortfolioError::InvalidInput(
                        "active weight rows must cover all selected assets",
                    ))
            })
            .collect::<Result<_, _>>()?;
        if assets
            .values()
            .any(|limit| limit.benchmark_weight.is_zero())
        {
            return Err(PortfolioError::InvalidInput(
                "unselected active weight row must carry a positive benchmark weight",
            ));
        }
        Ok(Self {
            selected,
            excluded: assets.into_values().collect(),
            cash,
        })
    }
}

fn normalize_active(input: &ActiveWeightLimit) -> Result<ActiveWeightLimit, PortfolioError> {
    Ok(ActiveWeightLimit {
        benchmark_weight: proportion(
            &input.benchmark_weight,
            "benchmark weight outside [0, 1] or exceeds precision",
        )?,
        max_underweight: proportion(
            &input.max_underweight,
            "maximum underweight outside [0, 1] or exceeds precision",
        )?,
        max_overweight: proportion(
            &input.max_overweight,
            "maximum overweight outside [0, 1] or exceeds precision",
        )?,
    })
}

fn normalize_groups(
    input: GroupWeightConstraint<'_>,
    selected: &[Selected<'_>],
) -> Result<Vec<ExposureGroup>, PortfolioError> {
    if input.limits.len() > MAX_GROUPS {
        return Err(PortfolioError::InvalidInput(
            "group constraints exceed 256 groups",
        ));
    }
    let mut groups = BTreeMap::new();
    for (key, limit) in input.limits {
        if key.is_empty() || key.trim() != *key || key.chars().any(char::is_control) {
            return Err(PortfolioError::InvalidInput("invalid group key"));
        }
        let lower = proportion(
            &limit.min_weight,
            "group minimum outside [0, 1] or exceeds precision",
        )?;
        let upper = proportion(
            &limit.max_weight,
            "group maximum outside [0, 1] or exceeds precision",
        )?;
        if lower > upper {
            return Err(PortfolioError::InvalidInput(
                "group minimum exceeds its maximum",
            ));
        }
        if groups
            .insert(
                *key,
                ExposureGroup {
                    members: Vec::new(),
                    band: WeightBand { lower, upper },
                },
            )
            .is_some()
        {
            return Err(PortfolioError::InvalidInput("duplicate group limit"));
        }
    }
    if input.membership.len() != selected.len() {
        return Err(PortfolioError::InvalidInput(
            "group membership must cover selected assets exactly",
        ));
    }
    let mut unassigned: BTreeMap<_, _> = selected
        .iter()
        .enumerate()
        .map(|(index, asset)| (asset.key.as_str(), index))
        .collect();
    for (asset, key) in input.membership {
        let asset_key = asset.to_string();
        let index = unassigned
            .remove(asset_key.as_str())
            .ok_or(PortfolioError::InvalidInput(
                "unexpected or duplicate group member",
            ))?;
        let group = groups.get_mut(key).ok_or(PortfolioError::InvalidInput(
            "group member refers to an undeclared group",
        ))?;
        group.members.push(index);
    }
    for group in groups.values_mut() {
        group.members.sort_unstable();
    }
    Ok(groups.into_values().collect())
}

fn proportion(value: &OnlyDecimal, reason: &'static str) -> Result<OnlyDecimal, PortfolioError> {
    let value = canonical(value, reason)?;
    if value < "0".parse()? || value > "1".parse()? {
        return Err(PortfolioError::InvalidInput(reason));
    }
    Ok(value)
}

#[cfg(test)]
#[path = "tests/exposure_constraints.rs"]
mod tests;
