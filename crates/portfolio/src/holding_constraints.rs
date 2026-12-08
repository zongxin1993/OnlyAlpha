//! 正持仓权重、数量、有限支持集合及跨集合最优性证书。

use super::{
    Allocation, Budget, HoldingConstraints, HoldingMode, PortfolioError, Selected, canonical,
    capped_allocation::{publish, validate_weights},
    decimal_order,
    exposure_constraints::{ExposureGeometry, ExposureGroup, WeightBand},
    exposure_weights::{self, PreparedExposure},
    linear::WorkBudget,
    numeric,
    optimization_weights::{ObjectiveBound, OptimizationWeights},
};
use onlyalpha_domain::numeric::{OnlyDecimal, only_multiply};
use std::cmp::Ordering;

const MAX_SUPPORTS: usize = 256;
const MAX_WORK_CELLS: usize = 16_000_000;

pub(super) struct HoldingLimits {
    mode: HoldingMode,
    min_position_weight: Option<OnlyDecimal>,
    min_holdings: usize,
    max_holdings: usize,
    min_cash_weight: OnlyDecimal,
}

struct PublishedCandidate {
    allocation: Allocation,
    weights: Vec<OnlyDecimal>,
    objective: OnlyDecimal,
}

struct HoldingSearch<E, S, V> {
    best_order: Ordering,
    evaluate: E,
    solve: S,
    verify_published: V,
    work: WorkBudget,
}

impl HoldingLimits {
    pub(super) fn new(
        input: &HoldingConstraints,
        min_cash_weight: OnlyDecimal,
    ) -> Result<Self, PortfolioError> {
        let min_holdings = input.min_holdings.unwrap_or(0);
        let max_holdings = input.max_holdings.unwrap_or(usize::MAX);
        if min_holdings > max_holdings {
            return Err(PortfolioError::InvalidInput(
                "minimum holdings exceeds maximum holdings",
            ));
        }
        let min_position_weight = input
            .min_position_weight
            .as_ref()
            .map(|value| {
                let value = canonical(value, "minimum position weight precision")?;
                if value <= "0".parse()? || value > "1".parse()? {
                    return Err(PortfolioError::InvalidInput(
                        "minimum position weight outside (0, 1]",
                    ));
                }
                Ok(value)
            })
            .transpose()?;
        Ok(Self {
            mode: input.mode,
            min_position_weight,
            min_holdings,
            max_holdings,
            min_cash_weight,
        })
    }

    pub(super) fn optimize(
        &self,
        selected: &[Selected<'_>],
        budget: &Budget,
        best_order: Ordering,
        evaluate: impl Fn(&[OnlyDecimal]) -> Result<OnlyDecimal, PortfolioError>,
        solve: impl Fn(
            &OptimizationWeights<'_>,
            &mut WorkBudget,
        )
            -> Result<(Vec<OnlyDecimal>, OnlyDecimal, ObjectiveBound), PortfolioError>,
        verify_published: impl Fn(&[OnlyDecimal], &ObjectiveBound) -> Result<(), PortfolioError>,
    ) -> Result<Allocation, PortfolioError> {
        self.search(
            selected,
            budget,
            HoldingSearch {
                best_order,
                evaluate,
                solve,
                verify_published,
                work: WorkBudget::new(MAX_WORK_CELLS),
            },
        )
    }

    fn search(
        &self,
        selected: &[Selected<'_>],
        budget: &Budget,
        search: HoldingSearch<
            impl Fn(&[OnlyDecimal]) -> Result<OnlyDecimal, PortfolioError>,
            impl Fn(
                &OptimizationWeights<'_>,
                &mut WorkBudget,
            )
                -> Result<(Vec<OnlyDecimal>, OnlyDecimal, ObjectiveBound), PortfolioError>,
            impl Fn(&[OnlyDecimal], &ObjectiveBound) -> Result<(), PortfolioError>,
        >,
    ) -> Result<Allocation, PortfolioError> {
        let HoldingSearch {
            best_order,
            evaluate,
            solve,
            verify_published,
            mut work,
        } = search;
        if budget.cash_weight < self.min_cash_weight {
            return Err(PortfolioError::Infeasible("cash weight below minimum"));
        }
        let supports = self.supports(selected.len(), budget)?;
        let one: OnlyDecimal = "1".parse()?;
        let mut best: Option<PublishedCandidate> = None;
        let mut best_continuous: Option<ObjectiveBound> = None;

        for support in supports {
            let (allocation, published, bound) = if let Some(weight) =
                self.unique_weight(support.len(), budget)?
            {
                let mut weights = vec!["0".parse()?; selected.len()];
                for &asset in &support {
                    weights[asset] = weight.clone();
                }
                self.verify_support(selected.len(), &support, &weights, &one, budget)?;
                let bound = ObjectiveBound {
                    numerator: evaluate(&weights)?,
                    denominator: one.clone(),
                };
                let (allocation, published) = publish(selected, budget, &weights)?;
                if published != weights {
                    return Err(numeric("publication changed the unique holding weights"));
                }
                (allocation, published, bound)
            } else {
                let weights = self.prepare(selected.len(), &support, budget)?;
                let (numerators, denominator, bound) = solve(&weights, &mut work)?;
                self.verify_support(selected.len(), &support, &numerators, &denominator, budget)?;
                let (allocation, published) =
                    weights.publish(selected, budget, &numerators, &denominator)?;
                (allocation, published, bound)
            };
            if allocation.cash_weight != budget.cash_weight {
                return Err(numeric("published cash differs from the holding budget"));
            }
            self.verify_support(selected.len(), &support, &published, &one, budget)?;
            if bound.denominator <= "0".parse()? {
                return Err(numeric(
                    "holding objective bound has a nonpositive denominator",
                ));
            }
            let better_bound = match &best_continuous {
                Some(current) => {
                    let left = only_multiply(&bound.numerator, &current.denominator)?;
                    let right = only_multiply(&current.numerator, &bound.denominator)?;
                    decimal_order(&left, &right) == best_order
                }
                None => true,
            };
            if better_bound {
                best_continuous = Some(bound);
            }
            // 连续最优集合可能在量化后落败。只用每个集合发布权重的原目标比较候选。
            let objective = evaluate(&published)?;
            if best
                .as_ref()
                .is_none_or(|current| decimal_order(&objective, &current.objective) == best_order)
            {
                best = Some(PublishedCandidate {
                    allocation,
                    weights: published,
                    objective,
                });
            }
        }
        let best = best.ok_or_else(|| numeric("no certified holding allocation"))?;
        let bound = best_continuous.ok_or_else(|| numeric("no global holding objective bound"))?;
        verify_published(&best.weights, &bound)?;
        Ok(best.allocation)
    }

    fn floor<'a>(&'a self, budget: &'a Budget) -> &'a OnlyDecimal {
        self.min_position_weight.as_ref().unwrap_or(&budget.quantum)
    }

    fn supports(&self, n: usize, budget: &Budget) -> Result<Vec<Vec<usize>>, PortfolioError> {
        let floor = self.floor(budget);
        if floor > &budget.max_weight {
            return Err(PortfolioError::Infeasible(
                "minimum positive weight exceeds the asset cap",
            ));
        }
        let first = match self.mode {
            HoldingMode::Fixed => n,
            HoldingMode::Optimize => 1,
        };
        let mut counts = Vec::new();
        for count in first.max(self.min_holdings)..=n.min(self.max_holdings) {
            let k: OnlyDecimal = count.to_string().parse()?;
            if only_multiply(floor, &k)? <= budget.invested_weight
                && budget.invested_weight <= only_multiply(&budget.max_weight, &k)?
            {
                counts.push(count);
            }
        }
        if counts.is_empty() {
            return Err(PortfolioError::Infeasible(
                "no permitted holding count can fill the investment budget",
            ));
        }
        if self.mode == HoldingMode::Fixed {
            return Ok(vec![(0..n).collect()]);
        }

        let total = support_count(n, &counts);
        if total > MAX_SUPPORTS {
            return Err(numeric("holding support enumeration exceeds its limit"));
        }
        let mut supports = Vec::with_capacity(total);
        for count in counts {
            let mut support: Vec<_> = (0..count).collect();
            loop {
                supports.push(support.clone());
                let Some(pivot) = (0..count)
                    .rev()
                    .find(|&index| support[index] < n - count + index)
                else {
                    break;
                };
                support[pivot] += 1;
                for index in pivot + 1..count {
                    support[index] = support[index - 1] + 1;
                }
            }
        }
        if supports.len() != total {
            return Err(numeric("holding support enumeration is incomplete"));
        }
        Ok(supports)
    }

    fn unique_weight<'a>(
        &'a self,
        count: usize,
        budget: &'a Budget,
    ) -> Result<Option<&'a OnlyDecimal>, PortfolioError> {
        if count == 1 {
            return Ok(Some(&budget.invested_weight));
        }
        let k = count.to_string().parse()?;
        let floor = self.floor(budget);
        if only_multiply(floor, &k)? == budget.invested_weight {
            Ok(Some(floor))
        } else if only_multiply(&budget.max_weight, &k)? == budget.invested_weight {
            Ok(Some(&budget.max_weight))
        } else {
            Ok(None)
        }
    }

    fn prepare<'a>(
        &self,
        n: usize,
        support: &[usize],
        budget: &Budget,
    ) -> Result<OptimizationWeights<'a>, PortfolioError> {
        let zero: OnlyDecimal = "0".parse()?;
        let mut assets = vec![
            WeightBand {
                lower: zero.clone(),
                upper: zero.clone()
            };
            n
        ];
        for &index in support {
            assets[index] = WeightBand {
                lower: self.floor(budget).clone(),
                upper: budget.max_weight.clone(),
            };
        }
        let geometry = ExposureGeometry {
            assets,
            groups: vec![ExposureGroup {
                members: (0..n).collect(),
                band: WeightBand {
                    lower: zero,
                    upper: "1".parse()?,
                },
            }],
        };
        match exposure_weights::prepare(geometry, budget) {
            Ok(PreparedExposure::Variable(weights)) => Ok(OptimizationWeights::Holding(weights)),
            Ok(PreparedExposure::Fixed(_)) | Err(PortfolioError::Infeasible(_)) => Err(numeric(
                "holding solver contradicted the certified support capacity",
            )),
            Err(error) => Err(error),
        }
    }

    fn verify_support(
        &self,
        asset_count: usize,
        support: &[usize],
        weights: &[OnlyDecimal],
        denominator: &OnlyDecimal,
        budget: &Budget,
    ) -> Result<(), PortfolioError> {
        if weights.len() != asset_count {
            return Err(numeric("holding weights do not match the selected axis"));
        }
        validate_weights(weights, denominator, budget)?;
        let count = weights.iter().filter(|weight| !weight.is_zero()).count();
        if count < self.min_holdings
            || count > self.max_holdings
            || (self.mode == HoldingMode::Fixed && count != asset_count)
        {
            return Err(numeric("positive holding count violates its limits"));
        }
        let minimum = only_multiply(self.floor(budget), denominator)?;
        let mut supported = support.iter().copied().peekable();
        for (index, weight) in weights.iter().enumerate() {
            let expected = supported.next_if_eq(&index).is_some();
            if expected == weight.is_zero() {
                return Err(numeric(
                    "holding weights do not match the certified support",
                ));
            }
            if expected && weight < &minimum {
                return Err(numeric("positive holding weight is below its minimum"));
            }
        }
        if supported.next().is_some() {
            return Err(numeric("holding support exceeds the selected axis"));
        }
        Ok(())
    }
}

fn support_count(n: usize, feasible_counts: &[usize]) -> usize {
    // 饱和的 Pascal 递推避免大组合数溢出或影响较大 k 的独立计数。
    let mut row = vec![0; n + 1];
    row[0] = 1;
    let stop = MAX_SUPPORTS + 1;
    for size in 1..=n {
        for count in (1..=size).rev() {
            row[count] = (row[count] + row[count - 1]).min(stop);
        }
    }
    feasible_counts
        .iter()
        .fold(0, |total, &count| (total + row[count]).min(stop))
}

#[cfg(test)]
#[path = "tests/holding_constraints.rs"]
mod tests;
