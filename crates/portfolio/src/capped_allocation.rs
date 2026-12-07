//! 线性配权共用的固定投资额、单标的上限与权重发布。

use super::{Allocation, AllocationRule, Budget, PortfolioError, Selected, allocate, numeric};
use onlyalpha_domain::numeric::{
    OnlyDecimal, only_add, only_multiply, only_remainder, only_subtract,
};

pub(super) struct StartingWeights {
    pub(super) weights: Vec<OnlyDecimal>,
    pub(super) caps: Vec<OnlyDecimal>,
    pub(super) anchor: usize,
    pub(super) movements: Vec<(usize, OnlyDecimal)>,
}

impl StartingWeights {
    pub(super) fn new(asset_count: usize, budget: &Budget) -> Result<Self, PortfolioError> {
        Self::with_caps(vec![budget.max_weight.clone(); asset_count], budget)
    }

    pub(super) fn with_caps(
        caps: Vec<OnlyDecimal>,
        budget: &Budget,
    ) -> Result<Self, PortfolioError> {
        let zero: OnlyDecimal = "0".parse()?;
        let one: OnlyDecimal = "1".parse()?;
        let negative_one: OnlyDecimal = "-1".parse()?;
        let mut remaining = budget.invested_weight.clone();
        let mut weights = Vec::with_capacity(caps.len());
        for cap in &caps {
            let weight = if &remaining < cap {
                remaining.clone()
            } else {
                cap.clone()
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
            .ok_or_else(|| numeric("allocation has no positive starting weight"))?;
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
            caps,
            anchor,
            movements,
        })
    }

    pub(super) fn constraints(
        &self,
        width: usize,
    ) -> Result<(Vec<Vec<OnlyDecimal>>, Vec<OnlyDecimal>), PortfolioError> {
        let zero: OnlyDecimal = "0".parse()?;
        let one: OnlyDecimal = "1".parse()?;
        let mut coefficients = Vec::with_capacity(width + 1);
        let mut bounds = Vec::with_capacity(width + 1);
        // 非锚点的变量从其原有权重边界向内移动。锚点吸收这些净变化。
        for (column, (coordinate, _)) in self.movements.iter().enumerate() {
            let mut row = vec![zero.clone(); width];
            row[column] = one.clone();
            coefficients.push(row);
            bounds.push(self.caps[*coordinate].clone());
        }
        let mut anchor_lower = vec![zero.clone(); width];
        let mut anchor_upper = anchor_lower.clone();
        for (column, (_, direction)) in self.movements.iter().enumerate() {
            anchor_lower[column] = direction.clone();
            anchor_upper[column] = only_subtract(&zero, direction)?;
        }
        coefficients.extend([anchor_lower, anchor_upper]);
        let anchor_weight = &self.weights[self.anchor];
        bounds.push(anchor_weight.clone());
        bounds.push(only_subtract(&self.caps[self.anchor], anchor_weight)?);
        Ok((coefficients, bounds))
    }

    pub(super) fn recover(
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

pub(super) fn validate_weights(
    weights: &[OnlyDecimal],
    denominator: &OnlyDecimal,
    budget: &Budget,
) -> Result<(), PortfolioError> {
    let zero: OnlyDecimal = "0".parse()?;
    if denominator <= &zero {
        return Err(numeric("weight denominator must be positive"));
    }
    let cap = only_multiply(&budget.max_weight, denominator)?;
    let mut total = zero.clone();
    for weight in weights {
        if weight < &zero || weight > &cap {
            return Err(numeric("weights are outside the feasible bounds"));
        }
        total = only_add(&total, weight)?;
    }
    if total != only_multiply(&budget.invested_weight, denominator)? {
        return Err(numeric("weights do not sum to the investment budget"));
    }
    Ok(())
}

pub(super) fn publish(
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
        _ => numeric("could not publish the certified allocation"),
    })?;
    let zero: OnlyDecimal = "0".parse()?;
    let mut published = allocation.weights.iter().peekable();
    let mut weights = Vec::with_capacity(selected.len());
    for candidate in selected {
        match published.peek() {
            Some((instrument, weight)) if instrument == candidate.instrument => {
                if weight <= &zero || !only_remainder(weight, &budget.quantum)?.is_zero() {
                    return Err(numeric("published weight is not a positive whole unit"));
                }
                weights.push(weight.clone());
                published.next();
            }
            _ => weights.push(zero.clone()),
        }
    }
    if published.next().is_some() || allocation.cash_weight != budget.cash_weight {
        return Err(numeric(
            "published allocation has inconsistent assets or cash",
        ));
    }
    validate_weights(&weights, &"1".parse()?, budget)?;
    Ok((allocation, weights))
}
