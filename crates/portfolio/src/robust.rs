//! 具有收益下行预算的稳健收益最大化。

use super::{
    Allocation, Budget, PortfolioError, RobustReturnEstimate, Selected, canonical_risk,
    capped_allocation::{StartingWeights, publish, validate_weights},
    covariance::dot,
    decimal_order, linear, numeric,
    optimization_weights::{
        ConstrainedWeights, OptimizationStart, TradeOptimization, publish_fixed,
        publish_single_unit,
    },
};
use onlyalpha_domain::numeric::{OnlyDecimal, only_add, only_multiply, only_subtract};
use std::collections::BTreeMap;

const MAX_INSTRUMENTS: usize = 64;

struct ReturnModel {
    nominal: Vec<OnlyDecimal>,
    downside: Vec<OnlyDecimal>,
    uncertainty_budget: OnlyDecimal,
}

struct UpperBound {
    numerator: OnlyDecimal,
    denominator: OnlyDecimal,
}

pub(super) fn construct(
    selected: Vec<Selected<'_>>,
    budget: Budget,
    estimates: &[RobustReturnEstimate],
    uncertainty_budget: &OnlyDecimal,
    trading: Option<TradeOptimization<'_>>,
) -> Result<Allocation, PortfolioError> {
    let model = ReturnModel::new(&selected, estimates, uncertainty_budget)?;
    let prepared = OptimizationStart::new(selected.len(), &budget, trading)?;
    let (initial, constrained) = match &prepared {
        OptimizationStart::Unconstrained(initial) => (initial, None),
        OptimizationStart::Constrained(weights) => (weights.starting(), Some(weights)),
        OptimizationStart::Fixed(limits, weights) => {
            let (allocation, published) = publish_fixed(&selected, &budget, limits, weights)?;
            model.worst_return(&published)?;
            return Ok(allocation);
        }
    };
    if budget.invested_weight == budget.quantum {
        let weights = model.single_unit_weights(&budget, trading)?;
        return publish_single_unit(&selected, &budget, &weights, trading);
    }

    let (numerators, denominator, upper_bound) = model.solve(initial, &budget, constrained)?;
    let (allocation, published_weights) = if let Some(weights) = constrained {
        weights.publish(&selected, &budget, &numerators, &denominator)?
    } else {
        publish(&selected, &budget, &numerators)?
    };
    model.verify_published(&published_weights, &budget, &upper_bound)?;
    Ok(allocation)
}

impl ReturnModel {
    fn new(
        selected: &[Selected<'_>],
        estimates: &[RobustReturnEstimate],
        uncertainty_budget: &OnlyDecimal,
    ) -> Result<Self, PortfolioError> {
        if selected.is_empty() || selected.len() > MAX_INSTRUMENTS {
            return Err(PortfolioError::InvalidInput(
                "robust optimization requires 1 to 64 selected instruments",
            ));
        }
        let wrong_axis =
            PortfolioError::InvalidInput("robust return estimates must match selected instruments");
        if estimates.len() != selected.len() {
            return Err(wrong_axis);
        }
        let zero: OnlyDecimal = "0".parse()?;
        let limit = selected.len().to_string().parse()?;
        let uncertainty_budget =
            canonical_risk(uncertainty_budget, "robust uncertainty budget precision")?;
        if uncertainty_budget < zero || uncertainty_budget > limit {
            return Err(PortfolioError::InvalidInput(
                "robust uncertainty budget outside selected instrument count",
            ));
        }

        let mut by_id = BTreeMap::new();
        for estimate in estimates {
            let nominal =
                canonical_risk(&estimate.nominal_return, "robust nominal return precision")?;
            let downside = canonical_risk(
                &estimate.downside_deviation,
                "robust downside deviation precision",
            )?;
            if downside < zero {
                return Err(PortfolioError::InvalidInput(
                    "robust downside deviation must be nonnegative",
                ));
            }
            if by_id
                .insert(estimate.instrument.to_string(), (nominal, downside))
                .is_some()
            {
                return Err(PortfolioError::InvalidInput(
                    "duplicate robust return estimate instrument",
                ));
            }
        }
        let mut nominal = Vec::with_capacity(selected.len());
        let mut downside = Vec::with_capacity(selected.len());
        for asset in selected {
            let (expected, deviation) =
                by_id.remove(&asset.key).ok_or_else(|| wrong_axis.clone())?;
            nominal.push(expected);
            downside.push(deviation);
        }
        Ok(Self {
            nominal,
            downside,
            uncertainty_budget,
        })
    }

    fn solve(
        &self,
        initial: &StartingWeights,
        budget: &Budget,
        constrained: Option<&ConstrainedWeights<'_>>,
    ) -> Result<(Vec<OnlyDecimal>, OnlyDecimal, UpperBound), PortfolioError> {
        let zero: OnlyDecimal = "0".parse()?;
        let one: OnlyDecimal = "1".parse()?;
        let negative_one: OnlyDecimal = "-1".parse()?;
        let threshold_index = initial.movements.len();
        let excess_start = threshold_index + 1;
        let width = excess_start + self.downside.len();
        let maximum_weight = decimal_min(&budget.invested_weight, &budget.max_weight);
        let maximum_exposure = only_multiply(maximum_weight, self.maximum_downside()?)?;
        let (mut coefficients, mut bounds) = match constrained {
            Some(weights) => weights.constraints(width)?,
            None => initial.constraints(width)?,
        };
        let asset_at = |coordinate| constrained.map_or(coordinate, |w| w.asset_at(coordinate));
        let anchor = asset_at(initial.anchor);
        let initial_aggregate;
        let initial_assets = if let Some(tranches) = constrained {
            initial_aggregate = tranches.aggregate(&initial.weights, &one)?;
            &initial_aggregate
        } else {
            &initial.weights
        };

        // 令惩罚阈值 p=H−t。位移、t 和各资产的超额下行暴露都从 0 起步。
        let mut threshold_limit = vec![zero.clone(); width];
        threshold_limit[threshold_index] = one.clone();
        coefficients.push(threshold_limit);
        bounds.push(maximum_exposure.clone());

        let mut downside_rows = vec![vec![zero.clone(); width]; self.downside.len()];
        let mut objective = vec![zero.clone(); width];
        for (column, (coordinate, direction)) in initial.movements.iter().enumerate() {
            let asset = asset_at(*coordinate);
            // 同一标的的保留量与新增量互相移动时，标的总权重和下行暴露保持不变。
            if asset == anchor {
                continue;
            }
            downside_rows[asset][column] = only_multiply(&self.downside[asset], direction)?;
            downside_rows[anchor][column] =
                only_subtract(&zero, &only_multiply(&self.downside[anchor], direction)?)?;
            let spread = only_subtract(&self.nominal[asset], &self.nominal[anchor])?;
            objective[column] = only_multiply(&spread, direction)?;
        }
        for (asset, mut row) in downside_rows.into_iter().enumerate() {
            row[threshold_index] = one.clone();
            row[excess_start + asset] = negative_one.clone();
            coefficients.push(row);
            let exposure = only_multiply(&self.downside[asset], &initial_assets[asset])?;
            bounds.push(only_subtract(&maximum_exposure, &exposure)?);
        }
        objective[threshold_index] = self.uncertainty_budget.clone();
        objective[excess_start..].fill(negative_one);

        let solution = linear::maximize(coefficients, bounds, objective)?;
        if solution.variables.len() != width {
            return Err(numeric("invalid robust linear solution dimension"));
        }
        let numerators = initial.recover(
            &solution.variables[..threshold_index],
            &solution.denominator,
        )?;
        let aggregated;
        let weights = if let Some(tranches) = constrained {
            aggregated = tranches.aggregate(&numerators, &solution.denominator)?;
            tranches.verify(&aggregated, &solution.denominator, budget)?;
            &aggregated
        } else {
            &numerators
        };
        let constant = only_subtract(
            &dot(&self.nominal, initial_assets)?,
            &only_multiply(&self.uncertainty_budget, &maximum_exposure)?,
        )?;
        let upper_bound = UpperBound {
            numerator: only_add(
                &only_multiply(&constant, &solution.gain_denominator)?,
                &solution.gain_numerator,
            )?,
            denominator: solution.gain_denominator,
        };
        self.verify_continuous(weights, &solution.denominator, budget, &upper_bound)?;
        Ok((numerators, solution.denominator, upper_bound))
    }

    fn worst_return(&self, weights: &[OnlyDecimal]) -> Result<OnlyDecimal, PortfolioError> {
        if weights.len() != self.nominal.len() {
            return Err(numeric("robust weight axis does not match estimates"));
        }
        Ok(only_subtract(
            &dot(&self.nominal, weights)?,
            &self.downside_penalty(weights)?,
        )?)
    }

    fn downside_penalty(&self, weights: &[OnlyDecimal]) -> Result<OnlyDecimal, PortfolioError> {
        let mut exposures = self
            .downside
            .iter()
            .zip(weights)
            .map(|(deviation, weight)| only_multiply(deviation, weight))
            .collect::<Result<Vec<_>, _>>()?;
        exposures.sort_unstable_by(|left, right| decimal_order(right, left));

        // 预算按下行暴露降序分配。同值暴露分别占用额度。
        let one: OnlyDecimal = "1".parse()?;
        let mut remaining = self.uncertainty_budget.clone();
        let mut penalty: OnlyDecimal = "0".parse()?;
        for exposure in exposures {
            if remaining.is_zero() {
                break;
            }
            let shock = decimal_min(&one, &remaining);
            penalty = only_add(&penalty, &only_multiply(shock, &exposure)?)?;
            remaining = only_subtract(&remaining, shock)?;
        }
        if !remaining.is_zero() {
            return Err(numeric("robust downside budget exceeds the exposure axis"));
        }
        Ok(penalty)
    }

    fn maximum_downside(&self) -> Result<&OnlyDecimal, PortfolioError> {
        self.downside
            .iter()
            .max_by(|left, right| decimal_order(left, right))
            .ok_or_else(|| numeric("robust downside estimates are empty"))
    }

    fn verify_continuous(
        &self,
        weights: &[OnlyDecimal],
        denominator: &OnlyDecimal,
        budget: &Budget,
        upper_bound: &UpperBound,
    ) -> Result<(), PortfolioError> {
        validate_weights(weights, denominator, budget)?;
        if upper_bound.denominator <= "0".parse()? {
            return Err(numeric("robust upper bound denominator must be positive"));
        }
        let return_numerator = self.worst_return(weights)?;
        if only_multiply(&return_numerator, &upper_bound.denominator)?
            != only_multiply(&upper_bound.numerator, denominator)?
        {
            return Err(numeric(
                "robust continuous objective does not match the upper bound",
            ));
        }
        Ok(())
    }

    fn verify_published(
        &self,
        weights: &[OnlyDecimal],
        budget: &Budget,
        upper_bound: &UpperBound,
    ) -> Result<(), PortfolioError> {
        let zero: OnlyDecimal = "0".parse()?;
        let one: OnlyDecimal = "1".parse()?;
        let (minimum, maximum) = self.nominal.iter().fold(
            (&self.nominal[0], &self.nominal[0]),
            |(minimum, maximum), value| {
                if value < minimum {
                    (value, maximum)
                } else if value > maximum {
                    (minimum, value)
                } else {
                    (minimum, maximum)
                }
            },
        );
        let spread = only_subtract(maximum, minimum)?;
        let penalty_limit = only_multiply(
            decimal_min(&one, &self.uncertainty_budget),
            self.maximum_downside()?,
        )?;
        // 比较时保留上界的分母，并以可行域内目标变化幅度为误差标度。
        let scale = only_multiply(&budget.invested_weight, &only_add(&spread, &penalty_limit)?)?;
        let tolerance = only_multiply(&scale, &"1e-8".parse()?)?;
        let gap = only_subtract(
            &upper_bound.numerator,
            &only_multiply(&upper_bound.denominator, &self.worst_return(weights)?)?,
        )?;
        if gap < zero || gap > only_multiply(&upper_bound.denominator, &tolerance)? {
            return Err(numeric(
                "published robust objective exceeds the certified objective gap",
            ));
        }
        Ok(())
    }

    fn single_unit_weights(
        &self,
        budget: &Budget,
        trading: Option<TradeOptimization<'_>>,
    ) -> Result<Vec<OnlyDecimal>, PortfolioError> {
        let one: OnlyDecimal = "1".parse()?;
        let shock = decimal_min(&one, &self.uncertainty_budget);
        let mut best: Option<(usize, OnlyDecimal)> = None;
        for (index, (nominal, downside)) in self.nominal.iter().zip(&self.downside).enumerate() {
            if let Some(limit) = trading
                && !limit.allows_single_unit(index, budget)?
            {
                continue;
            }
            // 单笔配置的投资额相同，比较每单位权重的最坏收益。
            let value = only_subtract(nominal, &only_multiply(shock, downside)?)?;
            if best
                .as_ref()
                .is_none_or(|(_, incumbent)| &value > incumbent)
            {
                best = Some((index, value));
            }
        }
        let (index, _) =
            best.ok_or_else(|| numeric("robust optimization has no selected asset"))?;
        let mut weights = vec!["0".parse()?; self.nominal.len()];
        weights[index] = budget.invested_weight.clone();
        Ok(weights)
    }
}

fn decimal_min<'a>(left: &'a OnlyDecimal, right: &'a OnlyDecimal) -> &'a OnlyDecimal {
    if left <= right { left } else { right }
}

#[cfg(test)]
#[path = "tests/robust.rs"]
mod tests;
