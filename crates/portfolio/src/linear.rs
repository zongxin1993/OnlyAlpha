//! 从可行松弛基出发的有界精确线性规划。

use super::{
    PortfolioError,
    covariance::dot,
    exact::{
        COEFFICIENT_MAX, COEFFICIENT_MIN, ensure_coefficient, exact_integer_divide,
        integer_multiplier, scale_to_integer,
    },
    numeric,
};
use onlyalpha_domain::numeric::{OnlyDecimal, only_add, only_multiply, only_subtract};
use std::cmp::Ordering;

#[derive(Debug)]
pub(super) struct LinearSolution {
    pub(super) variables: Vec<OnlyDecimal>,
    pub(super) denominator: OnlyDecimal,
    pub(super) gain_numerator: OnlyDecimal,
    pub(super) gain_denominator: OnlyDecimal,
}

pub(super) fn maximize(
    coefficients: Vec<Vec<OnlyDecimal>>,
    bounds: Vec<OnlyDecimal>,
    objective: Vec<OnlyDecimal>,
) -> Result<LinearSolution, PortfolioError> {
    maximize_program(coefficients, bounds, objective, None)
}

pub(super) fn maximize_with_work(
    coefficients: Vec<Vec<OnlyDecimal>>,
    bounds: Vec<OnlyDecimal>,
    objective: Vec<OnlyDecimal>,
    work: &mut WorkBudget,
) -> Result<LinearSolution, PortfolioError> {
    maximize_program(coefficients, bounds, objective, Some(work))
}

fn maximize_program(
    coefficients: Vec<Vec<OnlyDecimal>>,
    bounds: Vec<OnlyDecimal>,
    objective: Vec<OnlyDecimal>,
    mut work: Option<&mut WorkBudget>,
) -> Result<LinearSolution, PortfolioError> {
    let program = IntegerProgram::new(coefficients, bounds, objective)?;
    if let Some(work) = work.as_deref_mut() {
        work.charge_dictionary(program.bounds.len(), program.objective.len())?;
    }
    let certificate = Dictionary::new(&program)?.solve(DEFAULT_LIMITS, work)?;
    let gain_numerator = program.certify(&certificate)?;
    let gain_denominator = only_multiply(&certificate.denominator, &program.objective_multiplier)?;
    Ok(LinearSolution {
        variables: certificate.primal,
        denominator: certificate.denominator,
        gain_numerator,
        gain_denominator,
    })
}

pub(super) struct WorkBudget {
    remaining: usize,
}

impl WorkBudget {
    pub(super) fn new(cells: usize) -> Self {
        Self { remaining: cells }
    }

    fn charge_dictionary(
        &mut self,
        constraints: usize,
        variables: usize,
    ) -> Result<(), PortfolioError> {
        // 共享限额按字典的完整面积计量，包含目标行与右端列。
        let cells = constraints
            .checked_add(1)
            .zip(variables.checked_add(1))
            .and_then(|(rows, columns)| rows.checked_mul(columns))
            .ok_or_else(|| numeric("linear dictionary cell count exceeded"))?;
        self.remaining = self
            .remaining
            .checked_sub(cells)
            .ok_or_else(|| numeric("shared linear work budget exceeded"))?;
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct Limits {
    pivots: usize,
    cells: usize,
}

const DEFAULT_LIMITS: Limits = Limits {
    pivots: 2_048,
    cells: 16_000_000,
};

#[derive(Debug)]
struct Certificate {
    primal: Vec<OnlyDecimal>,
    dual: Vec<OnlyDecimal>,
    denominator: OnlyDecimal,
}

struct IntegerProgram {
    coefficients: Vec<Vec<OnlyDecimal>>,
    bounds: Vec<OnlyDecimal>,
    objective: Vec<OnlyDecimal>,
    objective_multiplier: OnlyDecimal,
}

impl IntegerProgram {
    fn new(
        mut coefficients: Vec<Vec<OnlyDecimal>>,
        mut bounds: Vec<OnlyDecimal>,
        mut objective: Vec<OnlyDecimal>,
    ) -> Result<Self, PortfolioError> {
        if coefficients.is_empty()
            || objective.is_empty()
            || coefficients.len() != bounds.len()
            || coefficients.iter().any(|row| row.len() != objective.len())
        {
            return Err(numeric("linear program dimensions do not match"));
        }
        let zero = "0".parse()?;
        let minimum = COEFFICIENT_MIN.parse()?;
        let maximum = COEFFICIENT_MAX.parse()?;
        let integerize = |value: &mut OnlyDecimal, multiplier: &OnlyDecimal| {
            *value = scale_to_integer(value, multiplier, &zero)?;
            ensure_coefficient(value, &minimum, &maximum)
        };

        for (row, bound) in coefficients.iter_mut().zip(&mut bounds) {
            if *bound < zero {
                return Err(numeric("linear program origin is infeasible"));
            }
            let multiplier = integer_multiplier(row.iter().chain(std::iter::once(&*bound)))?;
            for value in row.iter_mut().chain(std::iter::once(bound)) {
                integerize(value, &multiplier)?;
            }
        }
        let objective_multiplier = integer_multiplier(objective.iter())?;
        for value in &mut objective {
            integerize(value, &objective_multiplier)?;
        }

        Ok(Self {
            coefficients,
            bounds,
            objective,
            objective_multiplier,
        })
    }

    fn certify(&self, certificate: &Certificate) -> Result<OnlyDecimal, PortfolioError> {
        let zero = "0".parse()?;
        let Certificate {
            primal,
            dual,
            denominator,
        } = certificate;
        if primal.len() != self.objective.len() || dual.len() != self.bounds.len() {
            return Err(numeric("linear certificate dimensions do not match"));
        }
        if *denominator <= zero {
            return Err(numeric("linear certificate denominator is nonpositive"));
        }
        if primal.iter().chain(dual).any(|value| value < &zero) {
            return Err(numeric("linear certificate has a negative value"));
        }

        for (row, bound) in self.coefficients.iter().zip(&self.bounds) {
            if dot(row, primal)? > only_multiply(bound, denominator)? {
                return Err(numeric("linear certificate violates a primal inequality"));
            }
        }
        for (column, coefficient) in self.objective.iter().enumerate() {
            let dual_coefficient = self.coefficients.iter().zip(dual).try_fold(
                zero.clone(),
                |total, (row, multiplier)| {
                    only_add(&total, &only_multiply(&row[column], multiplier)?)
                },
            )?;
            if dual_coefficient < only_multiply(coefficient, denominator)? {
                return Err(numeric("linear certificate violates a dual inequality"));
            }
        }

        let dual_gain = dot(&self.bounds, dual)?;
        if dot(&self.objective, primal)? != dual_gain {
            return Err(numeric("linear certificate objective values differ"));
        }
        Ok(dual_gain)
    }
}

struct Dictionary {
    /// 末行是目标。每行的末列是右端，其余列依次为非基变量的系数。
    rows: Vec<Vec<OnlyDecimal>>,
    basic: Vec<usize>,
    nonbasic: Vec<usize>,
    denominator: OnlyDecimal,
    zero: OnlyDecimal,
    minimum: OnlyDecimal,
    maximum: OnlyDecimal,
}

impl Dictionary {
    fn new(program: &IntegerProgram) -> Result<Self, PortfolioError> {
        let zero = "0".parse()?;
        let variable_count = program.objective.len();
        let constraint_count = program.bounds.len();
        let mut rows = Vec::with_capacity(constraint_count + 1);
        for (coefficients, bound) in program.coefficients.iter().zip(&program.bounds) {
            let mut row = coefficients
                .iter()
                .map(|value| only_subtract(&zero, value))
                .collect::<Result<Vec<_>, _>>()?;
            row.push(bound.clone());
            rows.push(row);
        }
        let mut objective = program.objective.clone();
        objective.push(zero.clone());
        rows.push(objective);

        Ok(Self {
            rows,
            basic: (variable_count..variable_count + constraint_count).collect(),
            nonbasic: (0..variable_count).collect(),
            denominator: "1".parse()?,
            zero,
            minimum: COEFFICIENT_MIN.parse()?,
            maximum: COEFFICIENT_MAX.parse()?,
        })
    }

    fn solve(
        &mut self,
        mut limits: Limits,
        mut work: Option<&mut WorkBudget>,
    ) -> Result<Certificate, PortfolioError> {
        let right = self.nonbasic.len();
        let cells_per_pivot = self
            .basic
            .len()
            .checked_mul(right + 1)
            .and_then(|count| count.checked_add(1))
            .ok_or_else(|| numeric("linear dictionary cell count exceeded"))?;
        while let Some(entering) = self.entering() {
            limits.pivots = limits
                .pivots
                .checked_sub(1)
                .ok_or_else(|| numeric("linear pivot budget exceeded"))?;
            limits.cells = limits
                .cells
                .checked_sub(cells_per_pivot)
                .ok_or_else(|| numeric("linear cell update budget exceeded"))?;
            if let Some(work) = work.as_deref_mut() {
                work.charge_dictionary(self.basic.len(), right)?;
            }
            let leaving = self.leaving(entering)?;
            self.pivot(entering, leaving)?;
        }

        let mut primal = vec![self.zero.clone(); right];
        for (row, &variable) in self.basic.iter().enumerate() {
            if variable < right {
                primal[variable] = self.rows[row][right].clone();
            }
        }
        let mut dual = vec![self.zero.clone(); self.basic.len()];
        let reduced_costs = &self.rows[self.basic.len()];
        for (column, &variable) in self.nonbasic.iter().enumerate() {
            if variable >= right {
                dual[variable - right] = only_subtract(&self.zero, &reduced_costs[column])?;
            }
        }

        Ok(Certificate {
            primal,
            dual,
            denominator: self.denominator.clone(),
        })
    }

    fn entering(&self) -> Option<usize> {
        let objective = &self.rows[self.basic.len()];
        self.nonbasic
            .iter()
            .enumerate()
            .filter(|(column, _)| objective[*column] > self.zero)
            .min_by_key(|(_, variable)| *variable)
            .map(|(column, _)| column)
    }

    fn leaving(&self, entering: usize) -> Result<usize, PortfolioError> {
        let right = self.nonbasic.len();
        let mut leaving: Option<usize> = None;
        for (index, row) in self.rows[..self.basic.len()].iter().enumerate() {
            if row[entering] >= self.zero {
                continue;
            }
            if let Some(previous) = leaving {
                let former = &self.rows[previous];
                // 两个枢轴系数均为负，因此交换乘积顺序再比较等价于比较非负比值。
                let candidate = only_multiply(&former[right], &row[entering])?;
                let incumbent = only_multiply(&row[right], &former[entering])?;
                let order = candidate
                    .partial_cmp(&incumbent)
                    .ok_or_else(|| numeric("linear pivot ratios cannot be compared"))?
                    .then_with(|| self.basic[index].cmp(&self.basic[previous]));
                if order != Ordering::Less {
                    continue;
                }
            }
            leaving = Some(index);
        }
        leaving.ok_or_else(|| numeric("linear objective is unexpectedly unbounded"))
    }

    fn pivot(&mut self, entering: usize, leaving: usize) -> Result<(), PortfolioError> {
        let (before, remaining) = self.rows.split_at_mut(leaving);
        let (pivot_row, after) = remaining
            .split_first_mut()
            .ok_or_else(|| numeric("linear leaving row is missing"))?;
        let pivot = only_subtract(&self.zero, &pivot_row[entering])?;
        if pivot <= self.zero {
            return Err(numeric("linear pivot divisor is nonpositive"));
        }
        ensure_coefficient(&pivot, &self.minimum, &self.maximum)?;

        // 若旧字典为 D x_B = b + C x_N，令 p = -C[r,e]。新分母为 p。
        // 除换位列外，其余非枢轴行（含目标）的新分子是 (p 行 + C[i,e] 枢轴行) / D。
        for row in before.iter_mut().chain(after) {
            let entering_coefficient = row[entering].clone();
            for (column, (entry, pivot_entry)) in row.iter_mut().zip(&*pivot_row).enumerate() {
                *entry = if column == entering {
                    only_subtract(&self.zero, &entering_coefficient)?
                } else {
                    let scaled = only_add(
                        &only_multiply(&pivot, entry)?,
                        &only_multiply(&entering_coefficient, pivot_entry)?,
                    )?;
                    exact_integer_divide(&scaled, &self.denominator)?
                };
                ensure_coefficient(entry, &self.minimum, &self.maximum)?;
            }
        }
        pivot_row[entering] = only_subtract(&self.zero, &self.denominator)?;
        self.denominator = pivot;
        std::mem::swap(&mut self.nonbasic[entering], &mut self.basic[leaving]);
        if self.rows[..self.basic.len()]
            .iter()
            .any(|row| row[self.nonbasic.len()] < self.zero)
        {
            return Err(numeric("linear pivot lost primal feasibility"));
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "tests/linear.rs"]
mod tests;
