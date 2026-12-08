//! 固定投资比例和统一上限下的有理数二次优化。

use super::covariance::{dot, matrix_product};
use super::exact::{
    COEFFICIENT_MAX, COEFFICIENT_MIN, ensure_coefficient, exact_integer_divide, integer_multiplier,
    scale_to_integer,
};
use super::{
    Allocation, AllocationRule, Budget, PortfolioError, Selected, allocate, decimal_order, numeric,
};
use onlyalpha_domain::numeric::{
    OnlyDecimal, only_add, only_divide, only_multiply, only_remainder, only_subtract,
};
use std::{
    collections::HashSet,
    hash::{DefaultHasher, Hash, Hasher},
};

pub(super) const MAX_WORKING_SET_STEPS: usize = 512;

mod ratio;
pub(super) use ratio::{maximum_diversification, maximum_sharpe};

pub(super) fn construct(
    selected: Vec<Selected<'_>>,
    budget: Budget,
    covariance: &[Vec<OnlyDecimal>],
    linear: &[OnlyDecimal],
) -> Result<Allocation, PortfolioError> {
    let problem = QuadraticProblem::new(covariance, linear, &budget)?;
    let (point, certificate) = if problem.invested == problem.one {
        (problem.single_unit()?, None)
    } else {
        let solution = problem.solve(MAX_WORKING_SET_STEPS)?;
        (solution.point, Some(solution.certificate))
    };

    let (allocation, published) = problem.publish(&selected, &budget, &point)?;
    if let Some(certificate) = certificate {
        problem.verify_published(&published, &certificate)?;
    }
    Ok(allocation)
}

/// 以精确的一阶最优性证书求解，返回权重分子和公共正分母。
/// 内部整数权重单位在返回前乘以发布量子，供调用方按原风险单位复算。
pub(super) fn solve_exact(
    covariance: &[Vec<OnlyDecimal>],
    linear: &[OnlyDecimal],
    budget: &Budget,
    max_steps: usize,
) -> Result<(Vec<OnlyDecimal>, OnlyDecimal), PortfolioError> {
    let problem = QuadraticProblem::new(covariance, linear, budget)?;
    let point = problem
        .solve_with_certificate(max_steps, CertificateRequirement::Exact)?
        .point;
    let numerators = point
        .numerators
        .iter()
        .map(|units| only_multiply(units, &budget.quantum))
        .collect::<Result<_, _>>()?;
    Ok((numerators, point.denominator))
}

impl QuadraticProblem {
    fn publish(
        &self,
        selected: &[Selected<'_>],
        budget: &Budget,
        ideal: &Point,
    ) -> Result<(Allocation, Point), PortfolioError> {
        self.ensure_feasible(ideal)?;
        let publication = selected
            .iter()
            .zip(&ideal.numerators)
            .map(|(candidate, numerator)| Selected {
                instrument: candidate.instrument,
                key: candidate.key.clone(),
                basis: numerator.clone(),
            })
            .collect();
        // 共分母向量的分子已经与理想权重成正比。沿用组合库的精确尾差分配。
        let allocation = allocate(
            publication,
            Budget {
                invested_weight: budget.invested_weight.clone(),
                max_weight: budget.max_weight.clone(),
                cash_weight: budget.cash_weight.clone(),
                quantum: budget.quantum.clone(),
            },
            AllocationRule::Legacy,
        )?;
        let mut weights = allocation.weights.iter().peekable();
        let mut published = Vec::with_capacity(selected.len());
        for candidate in selected {
            if let Some((instrument, weight)) = weights.peek()
                && instrument == candidate.instrument
            {
                published.push(exact_integer_divide(weight, &budget.quantum)?);
                weights.next();
            } else {
                published.push(self.zero.clone());
            }
        }
        if weights.next().is_some() {
            return Err(numeric("published asset is outside quadratic axis"));
        }
        let published = Point::integer(published, &self.one);
        self.ensure_feasible(&published)?;
        Ok((allocation, published))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Point {
    numerators: Vec<OnlyDecimal>,
    denominator: OnlyDecimal,
}

impl Point {
    fn integer(numerators: Vec<OnlyDecimal>, one: &OnlyDecimal) -> Self {
        Self {
            numerators,
            denominator: one.clone(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Bound {
    Free,
    Lower,
    Upper,
}

struct BoundaryHit {
    index: usize,
    bound: Bound,
    distance: OnlyDecimal,
    change: OnlyDecimal,
}

struct Certificate {
    // 这里省略全局固定的目标缩放因子和常数分母 2。
    lower: OnlyDecimal,
    denominator_squared: OnlyDecimal,
}

#[derive(Clone, Copy)]
enum CertificateRequirement {
    RelativeGap,
    Exact,
}

struct Solution {
    point: Point,
    certificate: Certificate,
}

struct QuadraticProblem {
    covariance: Vec<Vec<OnlyDecimal>>,
    linear: Vec<OnlyDecimal>,
    integer_scale: OnlyDecimal,
    objective_shift: OnlyDecimal,
    invested: OnlyDecimal,
    cap: OnlyDecimal,
    zero: OnlyDecimal,
    one: OnlyDecimal,
    two: OnlyDecimal,
    coefficient_max: OnlyDecimal,
    coefficient_min: OnlyDecimal,
}

impl QuadraticProblem {
    fn new(
        covariance: &[Vec<OnlyDecimal>],
        linear: &[OnlyDecimal],
        budget: &Budget,
    ) -> Result<Self, PortfolioError> {
        let zero: OnlyDecimal = "0".parse()?;
        let one: OnlyDecimal = "1".parse()?;
        let invested = exact_integer_divide(&budget.invested_weight, &budget.quantum)?;
        let cap = exact_integer_divide(&budget.max_weight, &budget.quantum)?;
        let count: OnlyDecimal = linear.len().to_string().parse()?;
        if only_multiply(&cap, &count)? < invested {
            return Err(PortfolioError::Infeasible(
                "maximum weights cannot fill investment budget",
            ));
        }

        // 用权重单位 u=w/quantum 求解，线性项换成 a/quantum。
        // 整个目标同乘一个 10 的幂，各矩阵项与线性项都成为整数。
        let linear = linear
            .iter()
            .map(|coefficient| only_divide(coefficient, &budget.quantum))
            .collect::<Result<Vec<_>, _>>()?;
        let multiplier = integer_multiplier(covariance.iter().flatten().chain(&linear))?;
        let integerize = |value: &OnlyDecimal| -> Result<OnlyDecimal, PortfolioError> {
            scale_to_integer(value, &multiplier, &zero)
        };
        let covariance = covariance
            .iter()
            .map(|row| row.iter().map(integerize).collect::<Result<Vec<_>, _>>())
            .collect::<Result<Vec<_>, _>>()?;
        let linear = linear
            .iter()
            .map(integerize)
            .collect::<Result<Vec<_>, _>>()?;

        let mut problem = Self {
            covariance,
            linear,
            integer_scale: multiplier,
            objective_shift: zero.clone(),
            invested,
            cap,
            zero,
            one,
            two: "2".parse()?,
            coefficient_max: COEFFICIENT_MAX.parse()?,
            coefficient_min: COEFFICIENT_MIN.parse()?,
        };
        let maximum = problem.linear_vertex(&problem.linear, true)?;
        problem.objective_shift = dot(&problem.linear, &maximum)?;
        Ok(problem)
    }

    fn ensure_coefficient(&self, value: &OnlyDecimal) -> Result<(), PortfolioError> {
        ensure_coefficient(value, &self.coefficient_min, &self.coefficient_max)
    }

    fn normalized_point(
        &self,
        mut numerators: Vec<OnlyDecimal>,
        mut denominator: OnlyDecimal,
    ) -> Result<Point, PortfolioError> {
        if denominator <= self.zero {
            return Err(numeric("quadratic weights have nonpositive denominator"));
        }
        self.ensure_coefficient(&denominator)?;
        for numerator in &numerators {
            self.ensure_coefficient(numerator)?;
        }
        let divisor = common_divisor(&denominator, numerators.iter(), &self.zero, &self.one)?;
        if divisor != self.one {
            denominator = exact_integer_divide(&denominator, &divisor)?;
            for numerator in &mut numerators {
                *numerator = exact_integer_divide(numerator, &divisor)?;
            }
        }
        Ok(Point {
            numerators,
            denominator,
        })
    }

    fn ensure_feasible(&self, point: &Point) -> Result<(), PortfolioError> {
        let cap_numerator = only_multiply(&self.cap, &point.denominator)?;
        if point
            .numerators
            .iter()
            .any(|value| *value < self.zero || *value > cap_numerator)
        {
            return Err(numeric("quadratic weights violate the bounds"));
        }
        let total = sum(&point.numerators, &self.zero)?;
        if total != only_multiply(&self.invested, &point.denominator)? {
            return Err(numeric("quadratic weights violate the investment budget"));
        }
        Ok(())
    }

    fn linear_vertex(
        &self,
        coefficients: &[OnlyDecimal],
        maximize: bool,
    ) -> Result<Vec<OnlyDecimal>, PortfolioError> {
        let mut order: Vec<_> = (0..coefficients.len()).collect();
        order.sort_unstable_by(|&left, &right| {
            let ordered = decimal_order(&coefficients[left], &coefficients[right]);
            let ordered = if maximize { ordered.reverse() } else { ordered };
            ordered.then_with(|| left.cmp(&right))
        });
        let mut point = vec![self.zero.clone(); order.len()];
        let mut remaining = self.invested.clone();
        for index in order {
            let weight = if remaining < self.cap {
                remaining.clone()
            } else {
                self.cap.clone()
            };
            remaining = only_subtract(&remaining, &weight)?;
            point[index] = weight;
            if remaining.is_zero() {
                break;
            }
        }
        Ok(point)
    }

    fn single_unit(&self) -> Result<Point, PortfolioError> {
        let mut best = None;
        for (index, row) in self.covariance.iter().enumerate() {
            let objective =
                only_subtract(&row[index], &only_multiply(&self.two, &self.linear[index])?)?;
            if best
                .as_ref()
                .is_none_or(|(_, previous)| objective < *previous)
            {
                best = Some((index, objective));
            }
        }
        let (winner, _) =
            best.ok_or_else(|| numeric("single-unit optimization has no candidate"))?;
        let mut weights = vec![self.zero.clone(); self.linear.len()];
        weights[winner] = self.one.clone();
        Ok(Point::integer(weights, &self.one))
    }

    fn solve(&self, max_steps: usize) -> Result<Solution, PortfolioError> {
        self.solve_with_certificate(max_steps, CertificateRequirement::RelativeGap)
    }

    fn solve_with_certificate(
        &self,
        max_steps: usize,
        requirement: CertificateRequirement,
    ) -> Result<Solution, PortfolioError> {
        let mut point = Point::integer(
            self.linear_vertex(&vec![self.zero.clone(); self.covariance.len()], false)?,
            &self.one,
        );
        self.ensure_feasible(&point)?;
        let capacity = only_multiply(&self.cap, &self.linear.len().to_string().parse()?)?;
        if capacity == self.invested {
            return self.finish(point, requirement);
        }

        let mut active = vec![Bound::Free; point.numerators.len()];
        let mut seen = HashSet::new();
        for _ in 0..max_steps {
            // 状态摘要保持常量级存储。碰撞也只会拒绝求解。
            let mut state = DefaultHasher::new();
            active.hash(&mut state);
            point.hash(&mut state);
            if !seen.insert(state.finish()) {
                return Err(numeric("quadratic working set repeated a state"));
            }

            let free: Vec<_> = active
                .iter()
                .enumerate()
                .filter_map(|(index, bound)| (*bound == Bound::Free).then_some(index))
                .collect();
            if let Some((&anchor, others)) = free.split_first() {
                let trial = self.face_minimum(&active, anchor, others)?;
                if let Some((hit, boundary)) = self.move_to_first_boundary(&point, &trial)? {
                    active[hit.index] = hit.bound;
                    point = boundary;
                    continue;
                }
                point = trial;
            }

            self.ensure_feasible(&point)?;
            let exposure = matrix_product(&self.covariance, &point.numerators)?;
            let gradient = self.gradient(&exposure, &point.denominator)?;
            if let Some(certificate) =
                self.certificate(&point, &exposure, &gradient, requirement)?
            {
                return Ok(Solution { point, certificate });
            }
            self.release_bound(&mut active, free.first().copied(), &gradient)?;
        }
        self.finish(point, requirement)
    }

    fn finish(
        &self,
        point: Point,
        requirement: CertificateRequirement,
    ) -> Result<Solution, PortfolioError> {
        self.ensure_feasible(&point)?;
        let exposure = matrix_product(&self.covariance, &point.numerators)?;
        let gradient = self.gradient(&exposure, &point.denominator)?;
        let certificate = self
            .certificate(&point, &exposure, &gradient, requirement)?
            .ok_or_else(|| numeric("quadratic working set exhausted its step budget"))?;
        Ok(Solution { point, certificate })
    }

    fn face_minimum(
        &self,
        active: &[Bound],
        anchor: usize,
        others: &[usize],
    ) -> Result<Point, PortfolioError> {
        let mut base = vec![self.zero.clone(); active.len()];
        for (weight, bound) in base.iter_mut().zip(active) {
            if *bound == Bound::Upper {
                *weight = self.cap.clone();
            }
        }
        base[anchor] = only_subtract(&self.invested, &sum(&base, &self.zero)?)?;
        if others.is_empty() {
            return Ok(Point::integer(base, &self.one));
        }

        let exposure = matrix_product(&self.covariance, &base)?;
        let gradient = self.gradient(&exposure, &self.one)?;
        let anchor_row = &self.covariance[anchor];
        let mut system = Vec::with_capacity(others.len());
        for &i in others {
            let anchor_term = only_subtract(&anchor_row[anchor], &self.covariance[i][anchor])?;
            let mut row = others
                .iter()
                .map(|&j| {
                    let row_difference = only_subtract(&self.covariance[i][j], &anchor_row[j])?;
                    only_add(&row_difference, &anchor_term)
                })
                .collect::<Result<Vec<_>, _>>()?;
            row.push(only_subtract(&gradient[anchor], &gradient[i])?);
            system.push(row);
        }
        let (relative_numerators, denominator) = self.bareiss_solve(system)?;
        let mut numerators = base
            .iter()
            .map(|weight| only_multiply(weight, &denominator))
            .collect::<Result<Vec<_>, _>>()?;
        numerators[anchor] =
            only_subtract(&numerators[anchor], &sum(&relative_numerators, &self.zero)?)?;
        for (&asset, weight) in others.iter().zip(relative_numerators) {
            numerators[asset] = weight;
        }
        self.normalized_point(numerators, denominator)
    }

    fn bareiss_solve(
        &self,
        system: Vec<Vec<OnlyDecimal>>,
    ) -> Result<(Vec<OnlyDecimal>, OnlyDecimal), PortfolioError> {
        let (mut columns, denominator) =
            bareiss_solve_columns(system, 1, &self.zero, &self.one, |value| {
                self.ensure_coefficient(value)
            })?;
        Ok((columns.remove(0), denominator))
    }

    fn move_to_first_boundary(
        &self,
        current: &Point,
        trial: &Point,
    ) -> Result<Option<(BoundaryHit, Point)>, PortfolioError> {
        let current_cap = only_multiply(&self.cap, &current.denominator)?;
        let trial_cap = only_multiply(&self.cap, &trial.denominator)?;
        let current_on_trial = current
            .numerators
            .iter()
            .map(|weight| only_multiply(weight, &trial.denominator))
            .collect::<Result<Vec<_>, _>>()?;
        let direction = current_on_trial
            .iter()
            .zip(&trial.numerators)
            .map(|(old, new)| only_subtract(&only_multiply(new, &current.denominator)?, old))
            .collect::<Result<Vec<_>, _>>()?;
        let mut first: Option<BoundaryHit> = None;
        for (index, value) in trial.numerators.iter().enumerate() {
            let (bound, distance, change) = if *value < self.zero {
                (
                    Bound::Lower,
                    current.numerators[index].clone(),
                    only_subtract(&self.zero, &direction[index])?,
                )
            } else if *value > trial_cap {
                (
                    Bound::Upper,
                    only_subtract(&current_cap, &current.numerators[index])?,
                    direction[index].clone(),
                )
            } else {
                continue;
            };
            if distance < self.zero || change <= self.zero {
                return Err(numeric("quadratic boundary direction is invalid"));
            }
            if let Some(earlier) = &first
                && only_multiply(&distance, &earlier.change)?
                    >= only_multiply(&earlier.distance, &change)?
            {
                continue;
            }
            first = Some(BoundaryHit {
                index,
                bound,
                distance,
                change,
            });
        }
        let Some(hit) = first else { return Ok(None) };
        if hit.distance.is_zero() {
            return Ok(Some((hit, current.clone())));
        }
        // 两个步长比较时共同的 trial.denominator 可约去。插值后也约去它。
        let numerators = current
            .numerators
            .iter()
            .zip(direction)
            .map(|(old, delta)| {
                only_add(
                    &only_multiply(old, &hit.change)?,
                    &only_multiply(&hit.distance, &delta)?,
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
        let denominator = only_multiply(&current.denominator, &hit.change)?;
        let boundary = self.normalized_point(numerators, denominator)?;
        self.ensure_feasible(&boundary)?;
        Ok(Some((hit, boundary)))
    }

    fn release_bound(
        &self,
        active: &mut [Bound],
        anchor: Option<usize>,
        gradient: &[OnlyDecimal],
    ) -> Result<(), PortfolioError> {
        if let Some(anchor) = anchor {
            let reference = &gradient[anchor];
            let mut maximum = self.zero.clone();
            let mut release = None;
            for (index, bound) in active.iter().enumerate() {
                let violation = match bound {
                    Bound::Lower => only_subtract(reference, &gradient[index])?,
                    Bound::Upper => only_subtract(&gradient[index], reference)?,
                    Bound::Free => continue,
                };
                if violation > maximum {
                    maximum = violation;
                    release = Some(index);
                }
            }
            let release = release
                .ok_or_else(|| numeric("quadratic certificate failed on the working face"))?;
            active[release] = Bound::Free;
            return Ok(());
        }

        let lower = active
            .iter()
            .enumerate()
            .filter(|(_, bound)| **bound == Bound::Lower)
            .min_by(|(a, _), (b, _)| decimal_order(&gradient[*a], &gradient[*b]).then(a.cmp(b)));
        let upper = active
            .iter()
            .enumerate()
            .filter(|(_, bound)| **bound == Bound::Upper)
            .min_by(|(a, _), (b, _)| decimal_order(&gradient[*b], &gradient[*a]).then(a.cmp(b)));
        if let (Some((lower, _)), Some((upper, _))) = (lower, upper)
            && gradient[upper] > gradient[lower]
        {
            active[lower] = Bound::Free;
            active[upper] = Bound::Free;
            return Ok(());
        }
        Err(numeric(
            "quadratic working set has no certified descent direction",
        ))
    }

    fn gradient(
        &self,
        exposure: &[OnlyDecimal],
        denominator: &OnlyDecimal,
    ) -> Result<Vec<OnlyDecimal>, PortfolioError> {
        exposure
            .iter()
            .zip(&self.linear)
            .map(|(value, linear)| Ok(only_subtract(value, &only_multiply(linear, denominator)?)?))
            .collect()
    }

    fn objective_numerator(
        &self,
        point: &Point,
        exposure: &[OnlyDecimal],
        denominator_squared: &OnlyDecimal,
    ) -> Result<OnlyDecimal, PortfolioError> {
        let quadratic = dot(&point.numerators, exposure)?;
        let linear = only_multiply(&dot(&point.numerators, &self.linear)?, &point.denominator)?;
        let shift = only_multiply(denominator_squared, &self.objective_shift)?;
        let objective = only_add(
            &quadratic,
            &only_multiply(&self.two, &only_subtract(&shift, &linear)?)?,
        )?;
        self.ensure_coefficient(&objective)?;
        Ok(objective)
    }

    fn certificate(
        &self,
        point: &Point,
        exposure: &[OnlyDecimal],
        gradient: &[OnlyDecimal],
        requirement: CertificateRequirement,
    ) -> Result<Option<Certificate>, PortfolioError> {
        let oracle = self.linear_vertex(gradient, false)?;
        let gradient_at_point = dot(&point.numerators, gradient)?;
        let gradient_at_oracle = only_multiply(&dot(&oracle, gradient)?, &point.denominator)?;
        let gap = only_multiply(
            &self.two,
            &only_subtract(&gradient_at_point, &gradient_at_oracle)?,
        )?;
        self.ensure_coefficient(&gap)?;
        let denominator_squared = only_multiply(&point.denominator, &point.denominator)?;
        self.ensure_coefficient(&denominator_squared)?;
        let objective = self.objective_numerator(point, exposure, &denominator_squared)?;
        let lower = only_subtract(&objective, &gap)?;
        self.ensure_coefficient(&lower)?;
        // 风险路径用精确最优点证明可行性和全局下界，任何正差值均不能作为证书。
        let within_gap = match requirement {
            CertificateRequirement::RelativeGap => gap <= only_multiply(&lower, &"1e-14".parse()?)?,
            CertificateRequirement::Exact => gap.is_zero(),
        };
        if lower <= self.zero || gap < self.zero || !within_gap {
            return Ok(None);
        }
        Ok(Some(Certificate {
            lower,
            denominator_squared,
        }))
    }

    fn verify_published(
        &self,
        published: &Point,
        certificate: &Certificate,
    ) -> Result<(), PortfolioError> {
        let exposure = matrix_product(&self.covariance, &published.numerators)?;
        let objective = self.objective_numerator(published, &exposure, &self.one)?;
        let on_lower_bound_scale = only_multiply(&objective, &certificate.denominator_squared)?;
        let difference = only_subtract(&on_lower_bound_scale, &certificate.lower)?;
        let tolerance = only_multiply(&certificate.lower, &"1e-8".parse()?)?;
        if difference < self.zero || difference > tolerance {
            return Err(numeric(
                "quantized quadratic objective exceeds the certified bound",
            ));
        }
        Ok(())
    }
}

/// 精确求解正定系统 matrix × X = rhs，返回同轴分子与公共正分母。
pub(super) fn solve_spd_system(
    matrix: &[Vec<OnlyDecimal>],
    rhs: &[Vec<OnlyDecimal>],
) -> Result<(Vec<Vec<OnlyDecimal>>, OnlyDecimal), PortfolioError> {
    let size = matrix.len();
    let right_columns = rhs.first().map_or(0, Vec::len);
    if right_columns == 0
        || rhs.len() != size
        || matrix.iter().any(|row| row.len() != size)
        || rhs.iter().any(|row| row.len() != right_columns)
    {
        return Err(numeric("quadratic linear system dimensions do not match"));
    }

    let zero = "0".parse()?;
    let one = "1".parse()?;
    let minimum = COEFFICIENT_MIN.parse()?;
    let maximum = COEFFICIENT_MAX.parse()?;
    let check_coefficient = |value: &OnlyDecimal| ensure_coefficient(value, &minimum, &maximum);
    let multiplier = integer_multiplier(matrix.iter().chain(rhs).flatten())?;
    let system = matrix
        .iter()
        .zip(rhs)
        .map(|(coefficients, right)| {
            coefficients
                .iter()
                .chain(right)
                .map(|value| {
                    let value = scale_to_integer(value, &multiplier, &zero)?;
                    check_coefficient(&value)?;
                    Ok(value)
                })
                .collect::<Result<Vec<_>, PortfolioError>>()
        })
        .collect::<Result<Vec<_>, _>>()?;
    let (mut columns, mut denominator) =
        bareiss_solve_columns(system, right_columns, &zero, &one, check_coefficient)?;
    let divisor = common_divisor(&denominator, columns.iter().flatten(), &zero, &one)?;
    if divisor != one {
        denominator = exact_integer_divide(&denominator, &divisor)?;
        for value in columns.iter_mut().flatten() {
            *value = exact_integer_divide(value, &divisor)?;
        }
    }

    let mut numerators = vec![Vec::new(); size];
    for (index, column) in columns.into_iter().enumerate() {
        for (coefficients, right) in matrix.iter().zip(rhs) {
            if dot(coefficients, &column)? != only_multiply(&denominator, &right[index])? {
                return Err(numeric(
                    "quadratic linear system has a nonzero exact residual",
                ));
            }
        }
        for (row, value) in numerators.iter_mut().zip(column) {
            row.push(value);
        }
    }
    Ok((numerators, denominator))
}

fn bareiss_solve_columns(
    mut system: Vec<Vec<OnlyDecimal>>,
    right_columns: usize,
    zero: &OnlyDecimal,
    one: &OnlyDecimal,
    check_coefficient: impl Fn(&OnlyDecimal) -> Result<(), PortfolioError>,
) -> Result<(Vec<Vec<OnlyDecimal>>, OnlyDecimal), PortfolioError> {
    let width = system.len();
    let mut previous_pivot = one.clone();
    // 正定矩阵按规范顺序消元时各枢轴为正，所有右端共用一次消元。
    for column in 0..width {
        let (prefix, trailing) = system.split_at_mut(column + 1);
        let pivot_row = &prefix[column];
        let pivot = &pivot_row[column];
        if pivot <= zero {
            return Err(numeric("quadratic reduced matrix has a nonpositive pivot"));
        }
        for row in trailing {
            let eliminated = row[column].clone();
            for index in column + 1..width + right_columns {
                let numerator = only_subtract(
                    &only_multiply(pivot, &row[index])?,
                    &only_multiply(&eliminated, &pivot_row[index])?,
                )?;
                row[index] = exact_integer_divide(&numerator, &previous_pivot)?;
                check_coefficient(&row[index])?;
            }
        }
        previous_pivot = pivot.clone();
    }

    // 末枢轴等于行列式。以它缩放每列右端后，回代所得各项均是整数分子。
    let denominator = previous_pivot;
    let mut columns = vec![vec![zero.clone(); width]; right_columns];
    for (right, numerators) in columns.iter_mut().enumerate() {
        for (index, row) in system.iter().enumerate().rev() {
            let scaled_right = only_multiply(&denominator, &row[width + right])?;
            let known = dot(&row[index + 1..width], &numerators[index + 1..])?;
            numerators[index] =
                exact_integer_divide(&only_subtract(&scaled_right, &known)?, &row[index])?;
            check_coefficient(&numerators[index])?;
        }
    }
    Ok((columns, denominator))
}

fn common_divisor<'a>(
    denominator: &OnlyDecimal,
    numerators: impl Iterator<Item = &'a OnlyDecimal>,
    zero: &OnlyDecimal,
    one: &OnlyDecimal,
) -> Result<OnlyDecimal, PortfolioError> {
    let mut divisor = denominator.clone();
    for numerator in numerators {
        if divisor == *one {
            break;
        }
        let mut remainder = only_remainder(numerator, &divisor)?;
        while !remainder.is_zero() {
            let next = only_remainder(&divisor, &remainder)?;
            divisor = remainder;
            remainder = next;
        }
        if divisor < *zero {
            divisor = only_subtract(zero, &divisor)?;
        }
    }
    Ok(divisor)
}

fn sum(values: &[OnlyDecimal], zero: &OnlyDecimal) -> Result<OnlyDecimal, PortfolioError> {
    Ok(values
        .iter()
        .try_fold(zero.clone(), |total, value| only_add(&total, value))?)
}

#[cfg(test)]
#[path = "tests/quadratic.rs"]
mod tests;
