use super::capped_allocation::{StartingWeights, publish, validate_weights};
use super::covariance::{dot, matrix_product};
use super::optimization_weights::{
    ConstrainedWeights, OptimizationStart, TradeOptimization, publish_fixed, publish_single_unit,
};
use super::{
    Allocation, Budget, PortfolioError, Selected, canonical_risk, decimal_order, linear, numeric,
};
use onlyalpha_domain::{
    identifiers::OnlyInstrumentId,
    numeric::{OnlyDecimal, only_add, only_multiply, only_subtract},
};
use std::collections::BTreeMap;

const MAX_INSTRUMENTS: usize = 64;
const MAX_SCENARIOS: usize = 256;

struct Scenarios {
    losses: Vec<Vec<OnlyDecimal>>,
    tail_mass: OnlyDecimal,
}

struct LowerBound {
    numerator: OnlyDecimal,
    denominator: OnlyDecimal,
}

pub(super) fn construct(
    selected: Vec<Selected<'_>>,
    budget: Budget,
    instruments: &[OnlyInstrumentId],
    scenario_losses: &[Vec<OnlyDecimal>],
    confidence: &OnlyDecimal,
    trading: Option<TradeOptimization<'_>>,
) -> Result<Allocation, PortfolioError> {
    let scenarios = Scenarios::new(&selected, instruments, scenario_losses, confidence)?;
    let prepared = OptimizationStart::new(selected.len(), &budget, trading)?;
    let (initial, constrained) = match &prepared {
        OptimizationStart::Unconstrained(initial) => (initial, None),
        OptimizationStart::Constrained(weights) => (weights.starting(), Some(weights)),
        OptimizationStart::Fixed(limits, weights) => {
            let (allocation, published) = publish_fixed(&selected, &budget, limits, weights)?;
            scenarios.tail_numerator(&published)?;
            return Ok(allocation);
        }
    };
    if budget.invested_weight == budget.quantum {
        let weights = scenarios.single_unit_weights(selected.len(), &budget, trading)?;
        return publish_single_unit(&selected, &budget, &weights, trading);
    }

    let (numerators, denominator, lower_bound) = scenarios.solve(initial, &budget, constrained)?;
    let (allocation, published_weights) = if let Some(weights) = constrained {
        weights.publish(&selected, &budget, &numerators, &denominator)?
    } else {
        publish(&selected, &budget, &numerators)?
    };
    scenarios.verify_published(&published_weights, &budget, &lower_bound)?;
    Ok(allocation)
}

impl Scenarios {
    fn new(
        selected: &[Selected<'_>],
        instruments: &[OnlyInstrumentId],
        losses: &[Vec<OnlyDecimal>],
        confidence: &OnlyDecimal,
    ) -> Result<Self, PortfolioError> {
        if instruments.len() > MAX_INSTRUMENTS {
            return Err(PortfolioError::InvalidInput(
                "CVaR axis exceeds 64 instruments",
            ));
        }
        if losses.is_empty() || losses.len() > MAX_SCENARIOS {
            return Err(PortfolioError::InvalidInput(
                "CVaR requires 1 to 256 loss scenarios",
            ));
        }
        let one: OnlyDecimal = "1".parse()?;
        let confidence = canonical_risk(confidence, "CVaR confidence precision")?;
        if confidence <= "0.5".parse()? || confidence >= one {
            return Err(PortfolioError::InvalidInput(
                "CVaR confidence must be greater than 0.5 and less than 1",
            ));
        }
        let mut positions = BTreeMap::new();
        for (position, instrument) in instruments.iter().enumerate() {
            if positions.insert(instrument.to_string(), position).is_some() {
                return Err(PortfolioError::InvalidInput("duplicate CVaR instrument"));
            }
        }
        let columns: Vec<_> = selected
            .iter()
            .map(|candidate| {
                positions
                    .get(&candidate.key)
                    .copied()
                    .ok_or(PortfolioError::InvalidInput(
                        "missing CVaR loss column for selected instrument",
                    ))
            })
            .collect::<Result<_, _>>()?;
        let mut projected = Vec::with_capacity(losses.len());
        for row in losses {
            if row.len() != instruments.len() {
                return Err(PortfolioError::InvalidInput(
                    "CVaR loss row width does not match the instrument axis",
                ));
            }
            let canonical: Vec<_> = row
                .iter()
                .map(|value| canonical_risk(value, "CVaR scenario loss precision"))
                .collect::<Result<_, _>>()?;
            projected.push(
                columns
                    .iter()
                    .map(|&column| canonical[column].clone())
                    .collect::<Vec<_>>(),
            );
        }
        projected.sort_unstable_by(|left, right| {
            left.iter()
                .zip(right)
                .map(|(a, b)| decimal_order(a, b))
                .find(|order| !order.is_eq())
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let sample_count = losses.len().to_string().parse()?;
        let tail_mass = only_multiply(&sample_count, &only_subtract(&one, &confidence)?)?;
        Ok(Self {
            losses: projected,
            tail_mass,
        })
    }

    fn maximum_loss(&self, budget: &Budget) -> Result<OnlyDecimal, PortfolioError> {
        let maximum = self
            .losses
            .iter()
            .flatten()
            .max_by(|a, b| decimal_order(a, b))
            .ok_or_else(|| numeric("CVaR has no selected scenario losses"))?;
        Ok(only_multiply(maximum, &budget.invested_weight)?)
    }

    fn solve(
        &self,
        initial: &StartingWeights,
        budget: &Budget,
        constrained: Option<&ConstrainedWeights<'_>>,
    ) -> Result<(Vec<OnlyDecimal>, OnlyDecimal, LowerBound), PortfolioError> {
        let zero: OnlyDecimal = "0".parse()?;
        let one: OnlyDecimal = "1".parse()?;
        let negative_one: OnlyDecimal = "-1".parse()?;
        let maximum_loss = self.maximum_loss(budget)?;
        let threshold_index = initial.movements.len();
        let excess_start = threshold_index + 1;
        let width = excess_start + self.losses.len();
        let (mut coefficients, mut bounds) = match constrained {
            Some(weights) => weights.constraints(width)?,
            None => initial.constraints(width)?,
        };
        let asset_at = |coordinate| constrained.map_or(coordinate, |w| w.asset_at(coordinate));
        let anchor = asset_at(initial.anchor);
        let start_weights;
        let started = if let Some(weights) = constrained {
            start_weights = weights.aggregate(&initial.weights, &one)?;
            &start_weights
        } else {
            &initial.weights
        };

        // 阈值以 H−t 表示。t 与各场景的超额损失都为非负变量。
        for (scenario, loss) in self.losses.iter().enumerate() {
            let mut row = vec![zero.clone(); width];
            for (column, (coordinate, direction)) in initial.movements.iter().enumerate() {
                let spread = only_subtract(&loss[asset_at(*coordinate)], &loss[anchor])?;
                row[column] = only_multiply(direction, &spread)?;
            }
            row[threshold_index] = one.clone();
            row[excess_start + scenario] = negative_one.clone();
            coefficients.push(row);
            bounds.push(only_subtract(&maximum_loss, &dot(loss, started)?)?);
        }
        let mut objective = vec![zero.clone(); width];
        objective[threshold_index] = self.tail_mass.clone();
        objective[excess_start..].fill(negative_one);
        let solution = linear::maximize(coefficients, bounds, objective)?;
        if solution.variables.len() != width || solution.gain_denominator <= zero {
            return Err(numeric("invalid CVaR linear solution shape or denominator"));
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
            validate_weights(&numerators, &solution.denominator, budget)?;
            &numerators
        };
        let lower_bound = LowerBound {
            numerator: only_subtract(
                &only_multiply(
                    &only_multiply(&self.tail_mass, &maximum_loss)?,
                    &solution.gain_denominator,
                )?,
                &solution.gain_numerator,
            )?,
            denominator: solution.gain_denominator,
        };
        let tail_numerator = self.tail_numerator(weights)?;
        if only_multiply(&tail_numerator, &lower_bound.denominator)?
            != only_multiply(&lower_bound.numerator, &solution.denominator)?
        {
            return Err(numeric(
                "CVaR continuous tail does not match the lower bound",
            ));
        }
        Ok((numerators, solution.denominator, lower_bound))
    }

    fn tail_numerator(&self, weights: &[OnlyDecimal]) -> Result<OnlyDecimal, PortfolioError> {
        tail_sum(matrix_product(&self.losses, weights)?, &self.tail_mass)
    }

    fn single_unit_weights(
        &self,
        asset_count: usize,
        budget: &Budget,
        trading: Option<TradeOptimization<'_>>,
    ) -> Result<Vec<OnlyDecimal>, PortfolioError> {
        let zero: OnlyDecimal = "0".parse()?;
        let mut best: Option<(usize, OnlyDecimal)> = None;
        for asset in 0..asset_count {
            if let Some(limit) = trading
                && !limit.allows_single_unit(asset, budget)?
            {
                continue;
            }
            let losses = self
                .losses
                .iter()
                .map(|scenario| scenario[asset].clone())
                .collect();
            // 所有标的的可投权重相同，比较单位权重下的尾部目标即可。
            let loss = tail_sum(losses, &self.tail_mass)?;
            if best.as_ref().is_none_or(|(_, current)| &loss < current) {
                best = Some((asset, loss));
            }
        }
        let (asset, _) = best.ok_or_else(|| numeric("CVaR has no feasible single asset"))?;
        let mut weights = vec![zero; asset_count];
        weights[asset] = budget.invested_weight.clone();
        Ok(weights)
    }

    fn verify_published(
        &self,
        weights: &[OnlyDecimal],
        budget: &Budget,
        lower_bound: &LowerBound,
    ) -> Result<(), PortfolioError> {
        let zero: OnlyDecimal = "0".parse()?;
        let mut width = zero.clone();
        for row in &self.losses {
            let (minimum, maximum) = row.iter().fold((&row[0], &row[0]), |(min, max), loss| {
                (
                    if loss < min { loss } else { min },
                    if loss > max { loss } else { max },
                )
            });
            let spread = only_subtract(maximum, minimum)?;
            if spread > width {
                width = spread;
            }
        }
        let scale = only_multiply(&budget.invested_weight, &width)?;
        let tolerance = only_multiply(&only_multiply(&self.tail_mass, &scale)?, &"1e-8".parse()?)?;
        let gap = only_subtract(
            &only_multiply(&self.tail_numerator(weights)?, &lower_bound.denominator)?,
            &lower_bound.numerator,
        )?;
        if gap < zero || gap > only_multiply(&tolerance, &lower_bound.denominator)? {
            return Err(numeric(
                "published CVaR exceeds the certified objective gap",
            ));
        }
        Ok(())
    }
}

fn tail_sum(
    mut losses: Vec<OnlyDecimal>,
    tail_mass: &OnlyDecimal,
) -> Result<OnlyDecimal, PortfolioError> {
    let one: OnlyDecimal = "1".parse()?;
    let mut remaining = tail_mass.clone();
    let mut total: OnlyDecimal = "0".parse()?;
    losses.sort_unstable_by(|a, b| decimal_order(b, a));
    for loss in losses {
        let mass = if remaining < one { &remaining } else { &one };
        total = only_add(&total, &only_multiply(mass, &loss)?)?;
        remaining = only_subtract(&remaining, mass)?;
        if remaining.is_zero() {
            return Ok(total);
        }
    }
    Err(numeric("CVaR tail mass exceeds the available scenarios"))
}

#[cfg(test)]
#[path = "tests/cvar.rs"]
mod tests;
