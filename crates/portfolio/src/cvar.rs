use super::covariance::{dot, matrix_product};
use super::{
    Allocation, AllocationRule, Budget, PortfolioError, Selected, allocate, canonical_risk,
    decimal_order, linear, numeric,
};
use onlyalpha_domain::{
    identifiers::OnlyInstrumentId,
    numeric::{OnlyDecimal, only_add, only_multiply, only_remainder, only_subtract},
};
use std::collections::BTreeMap;

const MAX_INSTRUMENTS: usize = 64;
const MAX_SCENARIOS: usize = 256;

struct Scenarios {
    losses: Vec<Vec<OnlyDecimal>>,
    tail_mass: OnlyDecimal,
}

struct StartingWeights {
    weights: Vec<OnlyDecimal>,
    anchor: usize,
    movements: Vec<(usize, OnlyDecimal)>,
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
) -> Result<Allocation, PortfolioError> {
    let scenarios = Scenarios::new(&selected, instruments, scenario_losses, confidence)?;
    let initial = StartingWeights::new(selected.len(), &budget)?;
    if budget.invested_weight == budget.quantum {
        let weights = scenarios.single_unit_weights(selected.len(), &budget.invested_weight)?;
        return publish(&selected, &budget, &weights).map(|(allocation, _)| allocation);
    }

    let (numerators, lower_bound) = scenarios.solve(&initial, &budget)?;
    let (allocation, published_weights) = publish(&selected, &budget, &numerators)?;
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
    ) -> Result<(Vec<OnlyDecimal>, LowerBound), PortfolioError> {
        let zero: OnlyDecimal = "0".parse()?;
        let one: OnlyDecimal = "1".parse()?;
        let negative_one: OnlyDecimal = "-1".parse()?;
        let maximum_loss = self.maximum_loss(budget)?;
        let threshold_index = initial.movements.len();
        let excess_start = threshold_index + 1;
        let width = excess_start + self.losses.len();
        let mut coefficients = Vec::with_capacity(width + 1);
        let mut bounds = Vec::with_capacity(width + 1);

        // 非锚点的变量从其原有权重边界向内移动。锚点吸收这些净变化。
        for column in 0..threshold_index {
            let mut row = vec![zero.clone(); width];
            row[column] = one.clone();
            coefficients.push(row);
            bounds.push(budget.max_weight.clone());
        }
        let mut anchor_lower = vec![zero.clone(); width];
        let mut anchor_upper = anchor_lower.clone();
        for (column, (_, direction)) in initial.movements.iter().enumerate() {
            anchor_lower[column] = direction.clone();
            anchor_upper[column] = only_subtract(&zero, direction)?;
        }
        coefficients.extend([anchor_lower, anchor_upper]);
        let anchor_weight = &initial.weights[initial.anchor];
        bounds.push(anchor_weight.clone());
        bounds.push(only_subtract(&budget.max_weight, anchor_weight)?);

        // 阈值以 H−t 表示。t 与各场景的超额损失都为非负变量。
        for (scenario, loss) in self.losses.iter().enumerate() {
            let mut row = vec![zero.clone(); width];
            for (column, (asset, direction)) in initial.movements.iter().enumerate() {
                let spread = only_subtract(&loss[*asset], &loss[initial.anchor])?;
                row[column] = only_multiply(direction, &spread)?;
            }
            row[threshold_index] = one.clone();
            row[excess_start + scenario] = negative_one.clone();
            coefficients.push(row);
            bounds.push(only_subtract(&maximum_loss, &dot(loss, &initial.weights)?)?);
        }
        let mut objective = vec![zero.clone(); width];
        objective[threshold_index] = self.tail_mass.clone();
        objective[excess_start..].fill(negative_one);
        let solution = linear::maximize(coefficients, bounds, objective)?;
        if solution.variables.len() != width || solution.gain_denominator <= zero {
            return Err(numeric("invalid CVaR linear solution shape or denominator"));
        }

        let weights = initial.recover(
            &solution.variables[..threshold_index],
            &solution.denominator,
        )?;
        validate_weights(&weights, &solution.denominator, budget)?;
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
        let tail_numerator = self.tail_numerator(&weights)?;
        if only_multiply(&tail_numerator, &lower_bound.denominator)?
            != only_multiply(&lower_bound.numerator, &solution.denominator)?
        {
            return Err(numeric(
                "CVaR continuous tail does not match the lower bound",
            ));
        }
        Ok((weights, lower_bound))
    }

    fn tail_numerator(&self, weights: &[OnlyDecimal]) -> Result<OnlyDecimal, PortfolioError> {
        tail_sum(matrix_product(&self.losses, weights)?, &self.tail_mass)
    }

    fn single_unit_weights(
        &self,
        asset_count: usize,
        weight: &OnlyDecimal,
    ) -> Result<Vec<OnlyDecimal>, PortfolioError> {
        let zero: OnlyDecimal = "0".parse()?;
        let mut best: Option<(usize, OnlyDecimal)> = None;
        for asset in 0..asset_count {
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
        weights[asset] = weight.clone();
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

impl StartingWeights {
    fn new(asset_count: usize, budget: &Budget) -> Result<Self, PortfolioError> {
        let zero: OnlyDecimal = "0".parse()?;
        let one: OnlyDecimal = "1".parse()?;
        let negative_one: OnlyDecimal = "-1".parse()?;
        let mut remaining = budget.invested_weight.clone();
        let mut weights = Vec::with_capacity(asset_count);
        for _ in 0..asset_count {
            let weight = if remaining < budget.max_weight {
                remaining.clone()
            } else {
                budget.max_weight.clone()
            };
            remaining = only_subtract(&remaining, &weight)?;
            weights.push(weight);
        }
        if !remaining.is_zero() {
            return Err(PortfolioError::Infeasible(
                "maximum weights cannot fill investment budget",
            ));
        }
        let anchor = weights
            .iter()
            .rposition(|weight| weight > &zero)
            .ok_or_else(|| numeric("CVaR has no positive starting weight"))?;
        let movements = weights
            .iter()
            .enumerate()
            .filter(|(index, _)| *index != anchor)
            .map(|(index, weight)| {
                let direction = if weight.is_zero() {
                    &one
                } else {
                    &negative_one
                };
                (index, direction.clone())
            })
            .collect();
        Ok(Self {
            weights,
            anchor,
            movements,
        })
    }

    fn recover(
        &self,
        displacements: &[OnlyDecimal],
        denominator: &OnlyDecimal,
    ) -> Result<Vec<OnlyDecimal>, PortfolioError> {
        let mut weights = self
            .weights
            .iter()
            .map(|weight| only_multiply(weight, denominator))
            .collect::<Result<Vec<_>, _>>()?;
        for ((asset, direction), displacement) in self.movements.iter().zip(displacements) {
            let movement = only_multiply(direction, displacement)?;
            weights[*asset] = only_add(&weights[*asset], &movement)?;
            weights[self.anchor] = only_subtract(&weights[self.anchor], &movement)?;
        }
        Ok(weights)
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

fn validate_weights(
    weights: &[OnlyDecimal],
    denominator: &OnlyDecimal,
    budget: &Budget,
) -> Result<(), PortfolioError> {
    let zero: OnlyDecimal = "0".parse()?;
    if denominator <= &zero {
        return Err(numeric("CVaR weight denominator must be positive"));
    }
    let cap = only_multiply(&budget.max_weight, denominator)?;
    let mut total = zero.clone();
    for weight in weights {
        if weight < &zero || weight > &cap {
            return Err(numeric("CVaR weights are outside the feasible bounds"));
        }
        total = only_add(&total, weight)?;
    }
    if total != only_multiply(&budget.invested_weight, denominator)? {
        return Err(numeric("CVaR weights do not sum to the investment budget"));
    }
    Ok(())
}

fn publish(
    selected: &[Selected<'_>],
    budget: &Budget,
    numerators: &[OnlyDecimal],
) -> Result<(Allocation, Vec<OnlyDecimal>), PortfolioError> {
    let publication = selected
        .iter()
        .zip(numerators)
        .map(|(candidate, numerator)| Selected {
            instrument: candidate.instrument,
            key: candidate.key.clone(),
            basis: numerator.clone(),
        })
        .collect();
    let allocation = allocate(
        publication,
        Budget {
            invested_weight: budget.invested_weight.clone(),
            max_weight: budget.max_weight.clone(),
            cash_weight: budget.cash_weight.clone(),
            quantum: budget.quantum.clone(),
        },
        AllocationRule::Legacy,
    )
    .map_err(|error| match error {
        PortfolioError::Numeric(_) => error,
        _ => numeric("CVaR could not publish the certified allocation"),
    })?;
    let zero: OnlyDecimal = "0".parse()?;
    let mut published = allocation.weights.iter().peekable();
    let mut weights = Vec::with_capacity(selected.len());
    for candidate in selected {
        match published.peek() {
            Some((instrument, weight)) if instrument == candidate.instrument => {
                if weight <= &zero || !only_remainder(weight, &budget.quantum)?.is_zero() {
                    return Err(numeric(
                        "published CVaR weight is not a positive whole unit",
                    ));
                }
                weights.push(weight.clone());
                published.next();
            }
            _ => weights.push(zero.clone()),
        }
    }
    if published.next().is_some() || allocation.cash_weight != budget.cash_weight {
        return Err(numeric(
            "published CVaR allocation has inconsistent assets or cash",
        ));
    }
    validate_weights(&weights, &"1".parse()?, budget)?;
    Ok((allocation, weights))
}

#[cfg(test)]
#[path = "tests/cvar.rs"]
mod tests;
