//! 正超额收益可行域上的最大 Sharpe 比率。

use super::{
    Allocation, Budget, MAX_WORKING_SET_STEPS, OnlyDecimal, Point, PortfolioError,
    QuadraticProblem, Selected, dot, matrix_product, numeric, only_add, only_divide, only_multiply,
    only_subtract,
};

const MAX_BISECTION_STEPS: usize = 96;

pub(crate) fn maximum_sharpe(
    selected: Vec<Selected<'_>>,
    budget: Budget,
    covariance: &[Vec<OnlyDecimal>],
    excess: &[OnlyDecimal],
) -> Result<Allocation, PortfolioError> {
    search(&selected, &budget, covariance, excess, MAX_BISECTION_STEPS)
}

struct SharpeValue {
    excess: OnlyDecimal,
    variance: OnlyDecimal,
}

impl SharpeValue {
    fn exceeds(&self, other: &Self) -> Result<bool, PortfolioError> {
        // 只有正超额收益参与比较，因此比较比率平方与比较比率等价。
        Ok(only_multiply(&square(&self.excess)?, &other.variance)?
            > only_multiply(&square(&other.excess)?, &self.variance)?)
    }
}

struct SharpeCandidate {
    allocation: Allocation,
    value: SharpeValue,
    gap: OnlyDecimal,
}

struct VarianceLowerBound {
    numerator: OnlyDecimal,
    denominator: OnlyDecimal,
}

struct SharpeSearch<'a, 'instrument> {
    selected: &'a [Selected<'instrument>],
    budget: &'a Budget,
    covariance: &'a [Vec<OnlyDecimal>],
    excess: &'a [OnlyDecimal],
    minimum_variance: QuadraticProblem,
    best: Option<SharpeCandidate>,
}

fn search(
    selected: &[Selected<'_>],
    budget: &Budget,
    covariance: &[Vec<OnlyDecimal>],
    excess: &[OnlyDecimal],
    max_steps: usize,
) -> Result<Allocation, PortfolioError> {
    let zero = "0".parse()?;
    let minimum_variance = QuadraticProblem::new(covariance, &vec![zero; selected.len()], budget)?;
    let mut search = SharpeSearch {
        selected,
        budget,
        covariance,
        excess,
        minimum_variance,
        best: None,
    };
    let problem = &search.minimum_variance;
    let maximum_excess_weights = problem.linear_vertex(excess, true)?;
    let maximum_excess = dot(excess, &maximum_excess_weights)?;
    if maximum_excess <= problem.zero {
        return Err(PortfolioError::Infeasible(
            "maximum feasible Sharpe excess return must be positive",
        ));
    }
    if problem.invested == problem.one {
        return search.single_unit();
    }

    let start = Point::integer(maximum_excess_weights, &problem.one);
    if search.consider(&start, None)? {
        return search.finish();
    }
    let variance_lower = match search.minimum_variance.solve(MAX_WORKING_SET_STEPS) {
        Ok(solution) => {
            let certificate = solution.certificate;
            let lower = VarianceLowerBound {
                numerator: certificate.lower,
                denominator: only_multiply(
                    &certificate.denominator_squared,
                    &search.minimum_variance.integer_scale,
                )?,
            };
            if search.consider(&start, Some(&lower))?
                || search.consider(&solution.point, Some(&lower))?
            {
                return search.finish();
            }
            Some(lower)
        }
        // 若方差下界暂时无法证明，仍可由零支持间隙直接证明候选最优。
        Err(PortfolioError::Numeric(_)) => None,
        Err(other) => return Err(other),
    };

    search.bisect(&maximum_excess, variance_lower.as_ref(), max_steps)?;
    search.finish()
}

impl SharpeSearch<'_, '_> {
    fn single_unit(&self) -> Result<Allocation, PortfolioError> {
        let problem = &self.minimum_variance;
        let mut best: Option<(usize, SharpeValue)> = None;
        for (index, excess) in self.excess.iter().enumerate() {
            if *excess <= problem.zero {
                continue;
            }
            let value = SharpeValue {
                excess: excess.clone(),
                variance: self.covariance[index][index].clone(),
            };
            if let Some((_, previous)) = &best
                && !value.exceeds(previous)?
            {
                continue;
            }
            best = Some((index, value));
        }
        let (index, _) =
            best.ok_or_else(|| numeric("single-unit Sharpe search has no positive candidate"))?;
        let mut weights = vec![problem.zero.clone(); self.selected.len()];
        weights[index] = problem.one.clone();
        let point = Point::integer(weights, &problem.one);
        let (allocation, _) = problem.publish(self.selected, self.budget, &point)?;
        Ok(allocation)
    }

    fn bisect(
        &mut self,
        maximum_excess: &OnlyDecimal,
        lower_variance: Option<&VarianceLowerBound>,
        max_steps: usize,
    ) -> Result<(), PortfolioError> {
        let problem = &self.minimum_variance;
        let mut max_covariance = problem.zero.clone();
        for coefficient in self.covariance.iter().flatten() {
            let magnitude = if coefficient < &problem.zero {
                only_subtract(&problem.zero, coefficient)?
            } else {
                coefficient.clone()
            };
            if magnitude > max_covariance {
                max_covariance = magnitude;
            }
        }
        let mut low = problem.zero.clone();
        let mut high = only_multiply(
            &problem.two,
            &only_multiply(&max_covariance, &square(&problem.invested)?)?,
        )?;

        // 使用 t=λ·m_max，并把内层目标同乘 m_max。这样二分的端点、
        // 中点及内层目标的系数都可精确表示，不需要舍入 λ 的除法。
        let scaled_covariance = self
            .covariance
            .iter()
            .map(|row| {
                row.iter()
                    .map(|value| only_multiply(value, maximum_excess))
                    .collect::<Result<Vec<_>, _>>()
            })
            .collect::<Result<Vec<_>, _>>()?;
        let two = problem.two.clone();
        let zero = problem.zero.clone();
        for _ in 0..max_steps {
            let parameter = only_divide(&only_add(&low, &high)?, &two)?;
            if parameter == low || parameter == high {
                break;
            }
            // 二次模块以真实权重接收线性项，内部才换算为权重单位。
            let weight_factor = only_multiply(&parameter, &self.budget.quantum)?;
            let linear = self
                .excess
                .iter()
                .map(|value| only_multiply(value, &weight_factor))
                .collect::<Result<Vec<_>, _>>()?;
            let inner = QuadraticProblem::new(&scaled_covariance, &linear, self.budget)?;
            let solution = match inner.solve(MAX_WORKING_SET_STEPS) {
                Ok(solution) => solution,
                Err(PortfolioError::Numeric(_)) if self.best.is_some() => break,
                Err(error) => return Err(error),
            };

            if self.consider(&solution.point, lower_variance)? {
                break;
            }
            let point = solution.point;
            let exposures = matrix_product(self.covariance, &point.numerators)?;
            let variance_numerator = dot(&point.numerators, &exposures)?;
            let excess_numerator = dot(self.excess, &point.numerators)?;
            let left = only_multiply(maximum_excess, &variance_numerator)?;
            let right = only_multiply(
                &parameter,
                &only_multiply(&excess_numerator, &point.denominator)?,
            )?;
            let sign = only_subtract(&left, &right)?;
            if sign >= zero {
                low = parameter;
            } else {
                high = parameter;
            }
        }
        Ok(())
    }

    fn consider(
        &mut self,
        point: &Point,
        lower_variance: Option<&VarianceLowerBound>,
    ) -> Result<bool, PortfolioError> {
        let problem = &self.minimum_variance;
        let (allocation, published) = problem.publish(self.selected, self.budget, point)?;
        let Some(candidate) = self.assess(allocation, &published.numerators)? else {
            return Ok(false);
        };
        if candidate.gap.is_zero() {
            self.best = Some(candidate);
            return Ok(true);
        }
        let Some(lower) = lower_variance else {
            return Ok(false);
        };

        // δ²/(V²·v_min) 是当前 Sharpe 与最优值差距的平方上界。
        let left = only_multiply(&square(&candidate.gap)?, &lower.denominator)?;
        let right = only_multiply(&square(&candidate.value.variance)?, &lower.numerator)?;
        if left > only_multiply(&right, &"1e-16".parse()?)? {
            return Ok(false);
        }
        let early_stop = left <= only_multiply(&right, &"1e-24".parse()?)?;
        if let Some(previous) = &self.best {
            if candidate.value.exceeds(&previous.value)? {
                self.best = Some(candidate);
            }
        } else {
            self.best = Some(candidate);
        }
        Ok(early_stop)
    }

    fn assess(
        &self,
        allocation: Allocation,
        weights: &[OnlyDecimal],
    ) -> Result<Option<SharpeCandidate>, PortfolioError> {
        let problem = &self.minimum_variance;
        let excess = dot(self.excess, weights)?;
        if excess <= problem.zero {
            return Ok(None);
        }
        let exposure = matrix_product(self.covariance, weights)?;
        let variance = dot(weights, &exposure)?;
        if variance <= problem.zero {
            return Err(numeric("published Sharpe variance is not positive"));
        }

        let support = self
            .excess
            .iter()
            .zip(&exposure)
            .map(|(expected, marginal_risk)| {
                only_subtract(
                    &only_multiply(&variance, expected)?,
                    &only_multiply(&excess, marginal_risk)?,
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
        let maximizer = problem.linear_vertex(&support, true)?;
        let gap = only_subtract(&dot(&maximizer, &support)?, &dot(weights, &support)?)?;
        if gap < problem.zero {
            return Err(numeric("published Sharpe support gap is negative"));
        }
        Ok(Some(SharpeCandidate {
            allocation,
            value: SharpeValue { excess, variance },
            gap,
        }))
    }

    fn finish(self) -> Result<Allocation, PortfolioError> {
        self.best
            .map(|candidate| candidate.allocation)
            .ok_or_else(|| numeric("maximum Sharpe search has no certified quantized solution"))
    }
}

fn square(value: &OnlyDecimal) -> Result<OnlyDecimal, PortfolioError> {
    Ok(only_multiply(value, value)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Constraints;

    #[test]
    fn exhausted_search_does_not_publish_an_uncertified_positive_candidate() {
        let first = "A.XNYS".parse().unwrap();
        let second = "B.XNYS".parse().unwrap();
        let selected = [
            Selected {
                instrument: &first,
                key: first.to_string(),
                basis: "1".parse().unwrap(),
            },
            Selected {
                instrument: &second,
                key: second.to_string(),
                basis: "1".parse().unwrap(),
            },
        ];
        let covariance = [
            vec!["1".parse().unwrap(), "0".parse().unwrap()],
            vec!["0".parse().unwrap(), "4".parse().unwrap()],
        ];
        let excess = ["0.02".parse().unwrap(), "0.04".parse().unwrap()];
        let budget = Budget::new(&Constraints {
            invested_weight: "0.9".parse().unwrap(),
            max_weight: "1".parse().unwrap(),
            min_cash_weight: "0.1".parse().unwrap(),
        })
        .unwrap();
        assert_eq!(
            search(&selected, &budget, &covariance, &excess, 0),
            Err(numeric(
                "maximum Sharpe search has no certified quantized solution"
            ))
        );
    }
}
