//! 在精确方差下界和硬风险上限下搜索可发布的权重。

use super::{MeasuredRisk, RiskModel};
use crate::{
    Allocation, Budget, PortfolioError, Selected,
    capped_allocation::{publish, validate_weights},
    decimal_order,
    exact::{COEFFICIENT_MAX, COEFFICIENT_MIN, ensure_coefficient},
    numeric, quadratic,
};
use onlyalpha_domain::numeric::{OnlyDecimal, only_add, only_multiply, only_subtract};
use std::cmp::Ordering;

const MAX_BISECTIONS: usize = 64;
const MAX_INTERPOLATIONS: usize = 64;

pub(super) fn construct(
    selected: &[Selected<'_>],
    budget: &Budget,
    model: &RiskModel,
) -> Result<Allocation, PortfolioError> {
    construct_with_working_set_steps(selected, budget, model, quadratic::MAX_WORKING_SET_STEPS)
}

pub(super) fn construct_with_working_set_steps(
    selected: &[Selected<'_>],
    budget: &Budget,
    model: &RiskModel,
    working_set_steps: usize,
) -> Result<Allocation, PortfolioError> {
    Search {
        selected,
        budget,
        model,
        working_set_steps,
        zero: "0".parse()?,
        one: "1".parse()?,
        half: ".5".parse()?,
        relative_gap: "1e-8".parse()?,
        coefficient_min: COEFFICIENT_MIN.parse()?,
        coefficient_max: COEFFICIENT_MAX.parse()?,
        best: None,
    }
    .solve()
}

struct Search<'a, 'instrument> {
    selected: &'a [Selected<'instrument>],
    budget: &'a Budget,
    model: &'a RiskModel,
    working_set_steps: usize,
    zero: OnlyDecimal,
    one: OnlyDecimal,
    half: OnlyDecimal,
    relative_gap: OnlyDecimal,
    coefficient_min: OnlyDecimal,
    coefficient_max: OnlyDecimal,
    best: Option<Published>,
}

struct Point {
    numerators: Vec<OnlyDecimal>,
    denominator: OnlyDecimal,
}

struct Trial {
    point: Point,
    risk: MeasuredRisk,
}

struct Published {
    allocation: Allocation,
    variance: OnlyDecimal,
}

struct VarianceBound {
    numerator: OnlyDecimal,
    denominator: OnlyDecimal,
}

impl Search<'_, '_> {
    fn solve(mut self) -> Result<Allocation, PortfolioError> {
        let count: OnlyDecimal = self.selected.len().to_string().parse()?;
        let total_capacity = only_multiply(&self.budget.max_weight, &count)?;
        if total_capacity < self.budget.invested_weight {
            return Err(PortfolioError::Infeasible(
                "maximum weights cannot fill investment budget",
            ));
        }
        if self.budget.invested_weight == self.budget.quantum {
            return self.solve_single_unit();
        }
        if self.selected.len() == 1 || total_capacity == self.budget.invested_weight {
            let weight = if self.selected.len() == 1 {
                self.budget.invested_weight.clone()
            } else {
                self.budget.max_weight.clone()
            };
            self.consider(&Point {
                numerators: vec![weight; self.selected.len()],
                denominator: self.one.clone(),
            })?;
            return self
                .best
                .map(|best| best.allocation)
                .ok_or(PortfolioError::Infeasible(
                    "the unique allocation exceeds a risk limit",
                ));
        }

        let minimum_variance = self.solve_trial(&self.zero)?;
        let mut lower = VarianceBound::from(&minimum_variance.risk);
        self.check_variance_cap(&lower)?;
        let first_published = self.consider(&minimum_variance.point)?;
        let Some(tracking_cap) = self.model.tracking_cap.as_ref() else {
            return self.finish(&lower);
        };
        let first_tracking = self.compare_tracking(&minimum_variance.risk, tracking_cap)?;
        if first_tracking != Ordering::Greater
            && self.candidate_is_certified(first_published.as_ref(), &lower)?
        {
            return self.finish(&lower);
        }

        let minimum_tracking = self.solve_trial(&self.one)?;
        match self.compare_tracking(&minimum_tracking.risk, tracking_cap)? {
            Ordering::Greater => {
                return Err(PortfolioError::Infeasible(
                    "minimum tracking error exceeds its limit",
                ));
            }
            Ordering::Equal => {
                // 严格凸性使可行域只含这个跟踪误差最小点。
                lower = VarianceBound::from(&minimum_tracking.risk);
                self.check_variance_cap(&lower)?;
                self.consider(&minimum_tracking.point)?;
                return self.finish(&lower);
            }
            Ordering::Less => {}
        }
        self.consider(&minimum_tracking.point)?;
        if first_tracking != Ordering::Greater {
            self.interpolate(&minimum_variance.point, &minimum_tracking.point, &lower)?;
            return self.finish(&lower);
        }

        let mut left = self.zero.clone();
        let mut right = self.one.clone();
        for _ in 0..MAX_BISECTIONS {
            let parameter = only_multiply(&only_add(&left, &right)?, &self.half)?;
            let trial = self.solve_trial(&parameter)?;
            let relation = self.compare_tracking(&trial.risk, tracking_cap)?;
            let dual_bound = self.dual_bound(&trial.risk, &parameter, tracking_cap)?;
            if self.bound_order(&dual_bound, &lower)? == Ordering::Greater {
                lower = dual_bound;
            }
            self.check_variance_cap(&lower)?;
            // 连续试点可以越限。量化后的实际权重仍须重新通过硬上限。
            let published = self.consider(&trial.point)?;
            if self.best_reaches_bound(&lower)? {
                return self.finish(&lower);
            }
            match relation {
                Ordering::Less => right = parameter,
                Ordering::Greater => left = parameter,
                Ordering::Equal => {
                    // 此处的拉格朗日下界正好等于该可行试点的方差。
                    if !self.candidate_is_certified(published.as_ref(), &lower)? {
                        self.interpolate(&trial.point, &minimum_tracking.point, &lower)?;
                    }
                    return self.finish(&lower);
                }
            }
        }
        self.finish(&lower)
    }

    fn solve_single_unit(mut self) -> Result<Allocation, PortfolioError> {
        // 精确枚举一单位所能发布的全部单资产组合。入选轴已按规范 ID 排序。
        for index in 0..self.selected.len() {
            let mut numerators = vec![self.zero.clone(); self.selected.len()];
            numerators[index] = self.budget.quantum.clone();
            self.consider(&Point {
                numerators,
                denominator: self.one.clone(),
            })?;
        }
        self.best
            .map(|best| best.allocation)
            .ok_or(PortfolioError::Infeasible(
                "no single-unit allocation satisfies the risk limits",
            ))
    }

    fn solve_trial(&self, parameter: &OnlyDecimal) -> Result<Trial, PortfolioError> {
        let linear = match &self.model.benchmark_exposures {
            Some(exposures) => exposures
                .iter()
                .map(|exposure| self.product(parameter, exposure))
                .collect::<Result<Vec<_>, _>>()?,
            None => vec![self.zero.clone(); self.selected.len()],
        };
        let (numerators, denominator) = quadratic::solve_exact(
            &self.model.covariance_selected,
            &linear,
            self.budget,
            self.working_set_steps,
        )?;
        self.validate_point(&numerators, &denominator)?;
        let risk = self.measure(&numerators, &denominator)?;
        Ok(Trial {
            point: Point {
                numerators,
                denominator,
            },
            risk,
        })
    }

    fn interpolate(
        &mut self,
        optimum: &Point,
        strict: &Point,
        lower: &VarianceBound,
    ) -> Result<(), PortfolioError> {
        let denominator = self.product(&optimum.denominator, &strict.denominator)?;
        let mut strict_share = self.half.clone();
        for _ in 0..MAX_INTERPOLATIONS {
            let best_factor = self.product(
                &only_subtract(&self.one, &strict_share)?,
                &strict.denominator,
            )?;
            let strict_factor = self.product(&strict_share, &optimum.denominator)?;
            let numerators = optimum
                .numerators
                .iter()
                .zip(&strict.numerators)
                .map(|(best, inward)| {
                    let weighted_best = self.product(best, &best_factor)?;
                    let weighted_inward = self.product(inward, &strict_factor)?;
                    self.checked(only_add(&weighted_best, &weighted_inward)?)
                })
                .collect::<Result<Vec<_>, _>>()?;
            self.consider(&Point {
                numerators,
                denominator: denominator.clone(),
            })?;
            if self.best_reaches_bound(lower)? {
                break;
            }
            strict_share = only_multiply(&strict_share, &self.half)?;
        }
        Ok(())
    }

    fn validate_point(
        &self,
        numerators: &[OnlyDecimal],
        denominator: &OnlyDecimal,
    ) -> Result<(), PortfolioError> {
        if numerators.len() != self.selected.len() {
            return Err(numeric("risk weights do not match the selected axis"));
        }
        for value in numerators.iter().chain(std::iter::once(denominator)) {
            ensure_coefficient(value, &self.coefficient_min, &self.coefficient_max)?;
        }
        validate_weights(numerators, denominator, self.budget)
    }

    fn measure(
        &self,
        numerators: &[OnlyDecimal],
        denominator: &OnlyDecimal,
    ) -> Result<MeasuredRisk, PortfolioError> {
        let risk = self.model.measure(numerators, denominator)?;
        if risk.denominator_squared <= self.zero || risk.variance <= self.zero {
            return Err(numeric("risk evidence has a nonpositive scale or variance"));
        }
        for value in [&risk.denominator_squared, &risk.variance]
            .into_iter()
            .chain(risk.tracking.as_ref())
        {
            ensure_coefficient(value, &self.coefficient_min, &self.coefficient_max)?;
        }
        Ok(risk)
    }

    fn consider(&mut self, point: &Point) -> Result<Option<OnlyDecimal>, PortfolioError> {
        self.validate_point(&point.numerators, &point.denominator)?;
        let (allocation, published) = publish(self.selected, self.budget, &point.numerators)?;
        let risk = self.measure(&published, &self.one)?;
        if !self.model.allows(&risk)? {
            return Ok(None);
        }
        if self
            .best
            .as_ref()
            .is_none_or(|best| risk.variance < best.variance)
        {
            self.best = Some(Published {
                allocation,
                variance: risk.variance.clone(),
            });
        }
        Ok(Some(risk.variance))
    }

    fn compare_tracking(
        &self,
        risk: &MeasuredRisk,
        cap: &OnlyDecimal,
    ) -> Result<Ordering, PortfolioError> {
        let limit = self.product(cap, &risk.denominator_squared)?;
        Ok(decimal_order(tracking(risk)?, &limit))
    }

    fn check_variance_cap(&self, lower: &VarianceBound) -> Result<(), PortfolioError> {
        if let Some(cap) = &self.model.variance_cap
            && lower.numerator > self.product(cap, &lower.denominator)?
        {
            return Err(PortfolioError::Infeasible(
                "certified minimum variance exceeds its limit",
            ));
        }
        Ok(())
    }

    fn dual_bound(
        &self,
        risk: &MeasuredRisk,
        parameter: &OnlyDecimal,
        tracking_cap: &OnlyDecimal,
    ) -> Result<VarianceBound, PortfolioError> {
        // (F_s(w_s)−s·τ²)/(1−s)，不把有理数下界转换为近似小数。
        let complement = only_subtract(&self.one, parameter)?;
        let excess_tracking = only_subtract(
            tracking(risk)?,
            &self.product(tracking_cap, &risk.denominator_squared)?,
        )?;
        let numerator = self.checked(only_add(
            &self.product(&complement, &risk.variance)?,
            &self.product(parameter, &excess_tracking)?,
        )?)?;
        Ok(VarianceBound {
            numerator,
            denominator: self.product(&risk.denominator_squared, &complement)?,
        })
    }

    fn bound_order(
        &self,
        left: &VarianceBound,
        right: &VarianceBound,
    ) -> Result<Ordering, PortfolioError> {
        Ok(decimal_order(
            &self.product(&left.numerator, &right.denominator)?,
            &self.product(&right.numerator, &left.denominator)?,
        ))
    }

    fn candidate_is_certified(
        &self,
        candidate: Option<&OnlyDecimal>,
        lower: &VarianceBound,
    ) -> Result<bool, PortfolioError> {
        let Some(variance) = candidate else {
            return Ok(false);
        };
        let bound_scale = self.product(variance, &lower.denominator)?;
        let gap = only_subtract(&bound_scale, &lower.numerator)?;
        if gap < self.zero {
            return Err(numeric(
                "published variance contradicts the certified lower bound",
            ));
        }
        Ok(gap <= self.product(&self.relative_gap, &lower.numerator)?)
    }

    fn best_reaches_bound(&self, lower: &VarianceBound) -> Result<bool, PortfolioError> {
        if let Some(best) = &self.best {
            return Ok(self.product(&best.variance, &lower.denominator)? == lower.numerator);
        }
        Ok(false)
    }

    fn finish(self, lower: &VarianceBound) -> Result<Allocation, PortfolioError> {
        let best = self
            .best
            .as_ref()
            .ok_or_else(|| numeric("no risk-feasible published allocation"))?;
        if !self.candidate_is_certified(Some(&best.variance), lower)? {
            return Err(numeric(
                "published variance exceeds the certified objective gap",
            ));
        }
        Ok(self
            .best
            .expect("the publication candidate was checked")
            .allocation)
    }

    fn checked(&self, value: OnlyDecimal) -> Result<OnlyDecimal, PortfolioError> {
        ensure_coefficient(&value, &self.coefficient_min, &self.coefficient_max)?;
        Ok(value)
    }

    fn product(
        &self,
        left: &OnlyDecimal,
        right: &OnlyDecimal,
    ) -> Result<OnlyDecimal, PortfolioError> {
        self.checked(only_multiply(left, right)?)
    }
}

impl From<&MeasuredRisk> for VarianceBound {
    fn from(risk: &MeasuredRisk) -> Self {
        Self {
            numerator: risk.variance.clone(),
            denominator: risk.denominator_squared.clone(),
        }
    }
}

fn tracking(risk: &MeasuredRisk) -> Result<&OnlyDecimal, PortfolioError> {
    risk.tracking
        .as_ref()
        .ok_or_else(|| numeric("tracking error evidence is missing"))
}
