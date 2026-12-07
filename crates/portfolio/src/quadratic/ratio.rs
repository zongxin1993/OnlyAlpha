//! 正线性分子与组合波动率比率的共享求解。

use super::{
    Allocation, Budget, MAX_WORKING_SET_STEPS, OnlyDecimal, Point, PortfolioError,
    QuadraticProblem, Selected, dot, matrix_product, numeric, only_add, only_divide, only_multiply,
    only_subtract,
};
use onlyalpha_domain::numeric::only_sqrt;

const MAX_BISECTION_STEPS: usize = 96;

pub(crate) fn maximum_sharpe(
    selected: Vec<Selected<'_>>,
    budget: Budget,
    covariance: &[Vec<OnlyDecimal>],
    excess: &[OnlyDecimal],
) -> Result<Allocation, PortfolioError> {
    search(
        &selected,
        &budget,
        covariance,
        RatioObjective::Sharpe(excess),
        MAX_BISECTION_STEPS,
    )
}

pub(crate) fn maximum_diversification(
    selected: Vec<Selected<'_>>,
    budget: Budget,
    covariance: &[Vec<OnlyDecimal>],
) -> Result<Allocation, PortfolioError> {
    search(
        &selected,
        &budget,
        covariance,
        RatioObjective::Diversification,
        MAX_BISECTION_STEPS,
    )
}

#[derive(Clone, Copy)]
enum RatioObjective<'a> {
    Sharpe(&'a [OnlyDecimal]),
    Diversification,
}

struct RatioValue {
    numerator: OnlyDecimal,
    variance: OnlyDecimal,
}

impl RatioValue {
    fn exceeds(&self, other: &Self) -> Result<bool, PortfolioError> {
        // 分子为正，比较比率平方与比较比率等价。
        Ok(only_multiply(&square(&self.numerator)?, &other.variance)?
            > only_multiply(&square(&other.numerator)?, &self.variance)?)
    }
}

struct RatioCandidate {
    allocation: Allocation,
    value: RatioValue,
    gap: OnlyDecimal,
}

struct VarianceLowerBound {
    numerator: OnlyDecimal,
    denominator: OnlyDecimal,
}

enum Certification {
    Unproven,
    WithinTolerance,
    Converged,
}

struct RatioSearch<'a, 'instrument> {
    selected: &'a [Selected<'instrument>],
    budget: &'a Budget,
    covariance: &'a [Vec<OnlyDecimal>],
    objective: RatioObjective<'a>,
    numerator_coefficients: &'a [OnlyDecimal],
    minimum_variance: QuadraticProblem,
    best: Option<RatioCandidate>,
}

fn search(
    selected: &[Selected<'_>],
    budget: &Budget,
    covariance: &[Vec<OnlyDecimal>],
    objective: RatioObjective<'_>,
    max_steps: usize,
) -> Result<Allocation, PortfolioError> {
    let zero = "0".parse()?;
    let minimum_variance = QuadraticProblem::new(covariance, &vec![zero; selected.len()], budget)?;
    let volatilities;
    let numerator_coefficients = match objective {
        RatioObjective::Sharpe(excess) => excess,
        RatioObjective::Diversification if minimum_variance.invested == minimum_variance.one => {
            // 单位预算的各单资产组合分散化比率均为 1，入选轴已按 ID 排序。
            return publish_single_unit(&minimum_variance, selected, budget, 0);
        }
        RatioObjective::Diversification => {
            volatilities = asset_volatilities(covariance)?;
            &volatilities
        }
    };
    let mut search = RatioSearch {
        selected,
        budget,
        covariance,
        objective,
        numerator_coefficients,
        minimum_variance,
        best: None,
    };
    let problem = &search.minimum_variance;
    let maximum_numerator_weights = problem.linear_vertex(numerator_coefficients, true)?;
    let maximum_numerator = dot(numerator_coefficients, &maximum_numerator_weights)?;
    if maximum_numerator <= problem.zero {
        return Err(match objective {
            RatioObjective::Sharpe(_) => {
                PortfolioError::Infeasible("maximum feasible Sharpe excess return must be positive")
            }
            RatioObjective::Diversification => {
                numeric("maximum feasible diversification numerator is not positive")
            }
        });
    }
    if problem.invested == problem.one {
        return search.single_unit_sharpe();
    }

    let start = Point::integer(maximum_numerator_weights, &problem.one);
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

    search.bisect(&maximum_numerator, variance_lower.as_ref(), max_steps)?;
    search.finish()
}

fn asset_volatilities(covariance: &[Vec<OnlyDecimal>]) -> Result<Vec<OnlyDecimal>, PortfolioError> {
    covariance
        .iter()
        .enumerate()
        .map(|(index, row)| {
            let variance = &row[index];
            let root = only_sqrt(variance)?;
            verify_volatility_root(variance, &root)?;
            Ok(root)
        })
        .collect()
}

fn verify_volatility_root(
    variance: &OnlyDecimal,
    root: &OnlyDecimal,
) -> Result<(), PortfolioError> {
    if root.is_negative() || root.is_zero() {
        return Err(numeric("asset volatility is not positive"));
    }
    let one = "1".parse()?;
    let epsilon = "1e-26".parse()?;
    let lower = square(&only_multiply(root, &only_subtract(&one, &epsilon)?)?)?;
    let upper = square(&only_multiply(root, &only_add(&one, &epsilon)?)?)?;
    if variance < &lower || variance > &upper {
        return Err(numeric("asset volatility exceeds the relative error bound"));
    }
    Ok(())
}

fn publish_single_unit(
    problem: &QuadraticProblem,
    selected: &[Selected<'_>],
    budget: &Budget,
    index: usize,
) -> Result<Allocation, PortfolioError> {
    let mut weights = vec![problem.zero.clone(); selected.len()];
    weights[index] = problem.one.clone();
    let point = Point::integer(weights, &problem.one);
    let (allocation, _) = problem.publish(selected, budget, &point)?;
    Ok(allocation)
}

impl RatioSearch<'_, '_> {
    fn single_unit_sharpe(&self) -> Result<Allocation, PortfolioError> {
        let problem = &self.minimum_variance;
        let mut best: Option<(usize, RatioValue)> = None;
        for (index, excess) in self.numerator_coefficients.iter().enumerate() {
            if *excess <= problem.zero {
                continue;
            }
            let value = RatioValue {
                numerator: excess.clone(),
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
        publish_single_unit(problem, self.selected, self.budget, index)
    }

    fn bisect(
        &mut self,
        maximum_numerator: &OnlyDecimal,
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
                    .map(|value| only_multiply(value, maximum_numerator))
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
                .numerator_coefficients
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
            let numerator = dot(self.numerator_coefficients, &point.numerators)?;
            let left = only_multiply(maximum_numerator, &variance_numerator)?;
            let right = only_multiply(&parameter, &only_multiply(&numerator, &point.denominator)?)?;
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
        let stop = match certify(
            self.objective,
            &candidate.value,
            &candidate.gap,
            lower_variance,
        )? {
            Certification::Unproven => return Ok(false),
            Certification::WithinTolerance => false,
            Certification::Converged => true,
        };

        // 零支持间隙已证明近似目标最优，可直接采用当前候选。
        if candidate.gap.is_zero()
            || match &self.best {
                Some(previous) => candidate.value.exceeds(&previous.value)?,
                None => true,
            }
        {
            self.best = Some(candidate);
        }
        Ok(stop)
    }

    fn assess(
        &self,
        allocation: Allocation,
        weights: &[OnlyDecimal],
    ) -> Result<Option<RatioCandidate>, PortfolioError> {
        let problem = &self.minimum_variance;
        let numerator = dot(self.numerator_coefficients, weights)?;
        if numerator <= problem.zero {
            return match self.objective {
                RatioObjective::Sharpe(_) => Ok(None),
                RatioObjective::Diversification => Err(numeric(
                    "published diversification numerator is not positive",
                )),
            };
        }
        let exposure = matrix_product(self.covariance, weights)?;
        let variance = dot(weights, &exposure)?;
        if variance <= problem.zero {
            return Err(numeric(match self.objective {
                RatioObjective::Sharpe(_) => "published Sharpe variance is not positive",
                RatioObjective::Diversification => {
                    "published diversification variance is not positive"
                }
            }));
        }

        let support = self
            .numerator_coefficients
            .iter()
            .zip(&exposure)
            .map(|(coefficient, marginal_risk)| {
                only_subtract(
                    &only_multiply(&variance, coefficient)?,
                    &only_multiply(&numerator, marginal_risk)?,
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
        let maximizer = problem.linear_vertex(&support, true)?;
        let gap = only_subtract(&dot(&maximizer, &support)?, &dot(weights, &support)?)?;
        if gap < problem.zero {
            return Err(numeric(match self.objective {
                RatioObjective::Sharpe(_) => "published Sharpe support gap is negative",
                RatioObjective::Diversification => {
                    "published diversification support gap is negative"
                }
            }));
        }
        Ok(Some(RatioCandidate {
            allocation,
            value: RatioValue {
                numerator,
                variance,
            },
            gap,
        }))
    }

    fn finish(self) -> Result<Allocation, PortfolioError> {
        self.best
            .map(|candidate| candidate.allocation)
            .ok_or_else(|| {
                numeric(match self.objective {
                    RatioObjective::Sharpe(_) => {
                        "maximum Sharpe search has no certified quantized solution"
                    }
                    RatioObjective::Diversification => {
                        "maximum diversification search has no certified quantized solution"
                    }
                })
            })
    }
}

fn certify(
    objective: RatioObjective<'_>,
    value: &RatioValue,
    gap: &OnlyDecimal,
    lower_variance: Option<&VarianceLowerBound>,
) -> Result<Certification, PortfolioError> {
    let gap_limit_squared = match objective {
        RatioObjective::Sharpe(_) => "1e-16",
        RatioObjective::Diversification => {
            // 真值误差还包含 2εm/√V。比较 (2ε)²·m² 与 (τ/4)²·V。
            let root_error_squared = only_multiply(&"4e-52".parse()?, &square(&value.numerator)?)?;
            let root_limit_squared = only_multiply(&"6.25e-18".parse()?, &value.variance)?;
            if root_error_squared > root_limit_squared {
                return Ok(Certification::Unproven);
            }
            "2.5e-17"
        }
    };
    if gap.is_zero() {
        return Ok(Certification::Converged);
    }
    let Some(lower) = lower_variance else {
        return Ok(Certification::Unproven);
    };

    // 方差、分子和支持间隙使用同一套权重单位，δ²/(V²·v_min) 无量纲。
    let left = only_multiply(&square(gap)?, &lower.denominator)?;
    let right = only_multiply(&square(&value.variance)?, &lower.numerator)?;
    if left > only_multiply(&right, &gap_limit_squared.parse()?)? {
        return Ok(Certification::Unproven);
    }
    if left <= only_multiply(&right, &"1e-24".parse()?)? {
        Ok(Certification::Converged)
    } else {
        Ok(Certification::WithinTolerance)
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
            search(
                &selected,
                &budget,
                &covariance,
                RatioObjective::Sharpe(&excess),
                0,
            ),
            Err(numeric(
                "maximum Sharpe search has no certified quantized solution"
            ))
        );
    }

    #[test]
    fn volatility_root_certificate_rejects_excess_relative_error() {
        let variance = "2".parse().unwrap();
        let root = only_sqrt(&variance).unwrap();
        assert!(verify_volatility_root(&variance, &root).is_ok());
        for approximation in [
            "0",
            "-1",
            "1.4142135623730950488016886",
            "1.4142135623730950488016889",
        ] {
            assert!(matches!(
                verify_volatility_root(&variance, &approximation.parse().unwrap()),
                Err(PortfolioError::Numeric(_))
            ));
        }
    }

    #[test]
    fn diversification_certificate_checks_the_stricter_support_gap() {
        let value = RatioValue {
            numerator: "1".parse().unwrap(),
            variance: "1".parse().unwrap(),
        };
        let lower = VarianceLowerBound {
            numerator: "1".parse().unwrap(),
            denominator: "1".parse().unwrap(),
        };
        let objective = RatioObjective::Diversification;
        assert!(matches!(
            certify(objective, &value, &"5e-9".parse().unwrap(), Some(&lower)).unwrap(),
            Certification::WithinTolerance
        ));
        assert!(matches!(
            certify(objective, &value, &"6e-9".parse().unwrap(), Some(&lower)).unwrap(),
            Certification::Unproven
        ));
    }

    #[test]
    fn zero_support_gap_still_requires_diversification_root_error_bound() {
        let value = RatioValue {
            numerator: "1".parse().unwrap(),
            variance: "1e-36".parse().unwrap(),
        };
        let gap = "0".parse().unwrap();
        assert!(matches!(
            certify(RatioObjective::Diversification, &value, &gap, None).unwrap(),
            Certification::Unproven
        ));
        assert!(matches!(
            certify(RatioObjective::Sharpe(&[]), &value, &gap, None).unwrap(),
            Certification::Converged
        ));
    }
}
