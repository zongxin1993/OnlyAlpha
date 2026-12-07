use super::{
    Allocation, AllocationRule, Budget, PortfolioError, Selected, allocate, canonical_risk,
};
use onlyalpha_domain::{
    errors::OnlyDomainError,
    identifiers::OnlyInstrumentId,
    numeric::{
        OnlyDecimal, only_add, only_divide, only_divide_rounded, only_multiply, only_sqrt,
        only_subtract,
    },
};
use std::collections::BTreeMap;

const MAX_INSTRUMENTS: usize = 128;
const MAX_SWEEPS: usize = 1_000;

struct ContributionTargets {
    // 自定义预算的分母为 1，等预算以 1/n 原样保留。
    numerators: Vec<OnlyDecimal>,
    denominator: OnlyDecimal,
}

impl ContributionTargets {
    fn equal(size: usize) -> Result<Self, PortfolioError> {
        Ok(Self {
            numerators: vec!["1".parse()?; size],
            denominator: size.to_string().parse()?,
        })
    }

    fn custom(
        selected: &[Selected<'_>],
        budgets: &[(OnlyInstrumentId, OnlyDecimal)],
    ) -> Result<Self, PortfolioError> {
        let one = "1".parse()?;
        let mut by_instrument = BTreeMap::new();
        for (instrument, budget) in budgets {
            let budget = canonical_risk(budget, "risk budget precision")?;
            if budget.is_zero() || budget.is_negative() {
                return Err(PortfolioError::InvalidInput(
                    "risk budgets must be positive",
                ));
            }
            if by_instrument
                .insert(instrument.to_string(), budget)
                .is_some()
            {
                return Err(PortfolioError::InvalidInput(
                    "duplicate risk budget instrument",
                ));
            }
        }
        let wrong_axis =
            PortfolioError::InvalidInput("risk budget instruments must match selected instruments");
        if by_instrument.len() != selected.len() {
            return Err(wrong_axis);
        }
        let numerators = selected
            .iter()
            .map(|candidate| {
                by_instrument
                    .remove(&candidate.key)
                    .ok_or_else(|| wrong_axis.clone())
            })
            .collect::<Result<Vec<_>, _>>()?;
        let total = numerators
            .iter()
            .try_fold("0".parse()?, |total, budget| only_add(&total, budget))?;
        if total != one {
            return Err(PortfolioError::InvalidInput("risk budgets must sum to one"));
        }
        Ok(Self {
            numerators,
            denominator: one,
        })
    }
}

pub(super) fn construct(
    mut selected: Vec<Selected<'_>>,
    budget: Budget,
    instruments: &[OnlyInstrumentId],
    covariance: &[Vec<OnlyDecimal>],
    budgets: Option<&[(OnlyInstrumentId, OnlyDecimal)]>,
) -> Result<Allocation, PortfolioError> {
    selected.sort_unstable_by(|left, right| left.key.cmp(&right.key));
    let covariance = selected_covariance(&selected, instruments, covariance)?;
    let targets = match budgets {
        Some(budgets) => ContributionTargets::custom(&selected, budgets)?,
        None => ContributionTargets::equal(selected.len())?,
    };
    let bases = solve(&covariance, &targets, MAX_SWEEPS)?;
    for (candidate, basis) in selected.iter_mut().zip(bases) {
        candidate.basis = basis;
    }
    let allocation = allocate(selected, budget, AllocationRule::RiskParity)?;
    let weights: Vec<_> = allocation
        .weights
        .iter()
        .map(|(_, weight)| weight.clone())
        .collect();
    if !meets_risk_budget(&covariance, &weights, &targets, &"1e-8".parse()?)? {
        return Err(numeric(if budgets.is_some() {
            "quantized weights do not meet the custom risk budget"
        } else {
            "quantized weights do not meet the equal risk budget"
        }));
    }
    Ok(allocation)
}

fn selected_covariance(
    selected: &[Selected<'_>],
    instruments: &[OnlyInstrumentId],
    covariance: &[Vec<OnlyDecimal>],
) -> Result<Vec<Vec<OnlyDecimal>>, PortfolioError> {
    let size = instruments.len();
    if size > MAX_INSTRUMENTS {
        return Err(PortfolioError::InvalidInput(
            "covariance axis exceeds 128 instruments",
        ));
    }
    if covariance.len() != size || covariance.iter().any(|row| row.len() != size) {
        return Err(PortfolioError::InvalidInput(
            "covariance dimensions do not match the instrument axis",
        ));
    }
    let mut positions = BTreeMap::new();
    for (position, instrument) in instruments.iter().enumerate() {
        if positions.insert(instrument.to_string(), position).is_some() {
            return Err(PortfolioError::InvalidInput(
                "duplicate covariance instrument",
            ));
        }
    }
    let covariance: Vec<Vec<_>> = covariance
        .iter()
        .map(|row| {
            row.iter()
                .map(|value| canonical_risk(value, "covariance precision"))
                .collect()
        })
        .collect::<Result<_, _>>()?;
    for (i, row) in covariance.iter().enumerate() {
        if row
            .iter()
            .zip(&covariance)
            .skip(i + 1)
            .any(|(value, other)| value != &other[i])
        {
            return Err(PortfolioError::InvalidInput("covariance is not symmetric"));
        }
    }
    let indexes: Vec<_> = selected
        .iter()
        .map(|candidate| {
            positions
                .get(&candidate.key)
                .copied()
                .ok_or(PortfolioError::InvalidInput(
                    "missing covariance for selected instrument",
                ))
        })
        .collect::<Result<_, _>>()?;
    Ok(indexes
        .iter()
        .map(|&row| {
            indexes
                .iter()
                .map(|&column| covariance[row][column].clone())
                .collect()
        })
        .collect())
}

fn check_positive_definite(covariance: &[Vec<OnlyDecimal>]) -> Result<(), PortfolioError> {
    let zero: OnlyDecimal = "0".parse()?;
    let minimum_pivot: OnlyDecimal = "1e-12".parse()?;
    let mut previous_minor = "1".parse()?;
    let mut minors = covariance.to_vec();
    let mut weak_pivot = false;

    // 无开方的 Cholesky 检查。用 Bareiss 消元保留精确主子式和归一化枢轴。
    for (k, original_row) in covariance.iter().enumerate() {
        let (prefix, trailing) = minors.split_at_mut(k + 1);
        let pivot_row = &prefix[k];
        let minor = &pivot_row[k];
        let variance = &original_row[k];
        if minor <= &zero || variance <= &zero {
            return Err(PortfolioError::InvalidInput(
                "selected covariance is not positive definite",
            ));
        }
        // 相关矩阵的剩余对角枢轴为 Δ_k / (Δ_(k−1) × Σ_kk)。
        let scaled_previous = only_multiply(&previous_minor, variance)?;
        weak_pivot |= minor <= &only_multiply(&scaled_previous, &minimum_pivot)?;
        for (offset, row) in trailing.iter_mut().enumerate() {
            let i = k + 1 + offset;
            for (j, entry) in row.iter_mut().enumerate().skip(i) {
                let diagonal_product = only_multiply(minor, entry)?;
                let off_diagonal_product = only_multiply(&pivot_row[i], &pivot_row[j])?;
                // 分式的值是原矩阵的子式，有限十进制输入保证商能精确表示。
                *entry = only_divide(
                    &only_subtract(&diagonal_product, &off_diagonal_product)?,
                    &previous_minor,
                )?;
            }
        }
        previous_minor = minor.clone();
    }
    if weak_pivot {
        return Err(numeric(
            "selected covariance has a normalized pivot at or below 1e-12",
        ));
    }
    Ok(())
}

fn solve(
    covariance: &[Vec<OnlyDecimal>],
    targets: &ContributionTargets,
    max_sweeps: usize,
) -> Result<Vec<OnlyDecimal>, PortfolioError> {
    check_positive_definite(covariance)?;
    let one: OnlyDecimal = "1".parse()?;
    let two: OnlyDecimal = "2".parse()?;
    let size = covariance.len();
    let mut budget_factors = Vec::with_capacity(size);
    let mut y = Vec::with_capacity(size);
    for numerator in &targets.numerators {
        let budget = only_divide_rounded(numerator, &targets.denominator)?;
        let twice = only_multiply(&two, &budget)?;
        let four_times = only_multiply(&two, &twice)?;
        budget_factors.push((twice, four_times));
        y.push(only_sqrt(&budget)?);
    }
    let tolerance = "1e-12".parse()?;
    let volatility: Vec<_> = covariance
        .iter()
        .enumerate()
        .map(|(i, row)| only_sqrt(&row[i]))
        .collect::<Result<_, _>>()?;
    let mut correlation = vec![vec![one; size]; size];
    for (i, row) in covariance.iter().enumerate() {
        for (j, cell) in row.iter().enumerate().skip(i + 1) {
            let scale = only_multiply(&volatility[i], &volatility[j])?;
            let value = only_divide_rounded(cell, &scale)?;
            correlation[i][j] = value.clone();
            correlation[j][i] = value;
        }
    }
    let mut cy = matrix_product(&correlation, &y)?;
    for _ in 0..max_sweeps {
        for (i, (row, (twice_budget, four_times_budget))) in
            correlation.iter().zip(&budget_factors).enumerate()
        {
            let off_diagonal = only_subtract(&cy[i], &y[i])?;
            let square = only_multiply(&off_diagonal, &off_diagonal)?;
            let root = only_sqrt(&only_add(&square, four_times_budget)?)?;
            // 两式均为 y_i² + off_diagonal × y_i − b_i = 0 的正根。
            let next = if off_diagonal.is_negative() {
                only_divide_rounded(&only_subtract(&root, &off_diagonal)?, &two)?
            } else {
                only_divide_rounded(twice_budget, &only_add(&root, &off_diagonal)?)?
            };
            let change = only_subtract(&next, &y[i])?;
            y[i] = next;
            for (total, coefficient) in cy.iter_mut().zip(row) {
                *total = only_add(total, &only_multiply(coefficient, &change)?)?;
            }
        }
        let variance = dot(&y, &cy)?;
        if variance.is_zero() || variance.is_negative() {
            return Err(numeric("risk parity iteration has nonpositive variance"));
        }
        let scale = only_sqrt(&variance)?;
        for coordinate in &mut y {
            *coordinate = only_divide_rounded(coordinate, &scale)?;
        }
        let weights: Vec<_> = y
            .iter()
            .zip(&volatility)
            .map(|(coordinate, volatility)| only_divide_rounded(coordinate, volatility))
            .collect::<Result<_, _>>()?;
        if meets_risk_budget(covariance, &weights, targets, &tolerance)? {
            return Ok(weights);
        }
        cy = matrix_product(&correlation, &y)?;
    }
    Err(numeric(
        "risk parity did not converge within the iteration budget",
    ))
}

fn matrix_product(
    matrix: &[Vec<OnlyDecimal>],
    values: &[OnlyDecimal],
) -> Result<Vec<OnlyDecimal>, OnlyDomainError> {
    matrix.iter().map(|row| dot(row, values)).collect()
}

fn dot(left: &[OnlyDecimal], right: &[OnlyDecimal]) -> Result<OnlyDecimal, OnlyDomainError> {
    left.iter()
        .zip(right)
        .try_fold("0".parse()?, |sum, (a, b)| {
            only_add(&sum, &only_multiply(a, b)?)
        })
}

fn meets_risk_budget(
    covariance: &[Vec<OnlyDecimal>],
    weights: &[OnlyDecimal],
    targets: &ContributionTargets,
    tolerance: &OnlyDecimal,
) -> Result<bool, PortfolioError> {
    let exposures = matrix_product(covariance, weights)?;
    let variance = dot(weights, &exposures)?;
    if variance.is_zero() || variance.is_negative() {
        return Err(numeric("risk parity weights have nonpositive variance"));
    }
    // 交叉相乘按精确预算比较，避免等预算 1/n 或贡献份额先舍入。
    let allowed = only_multiply(&only_multiply(&targets.denominator, tolerance)?, &variance)?;
    for ((weight, exposure), numerator) in weights.iter().zip(exposures).zip(&targets.numerators) {
        let actual = only_multiply(&only_multiply(weight, &exposure)?, &targets.denominator)?;
        let expected = only_multiply(numerator, &variance)?;
        if actual < only_subtract(&expected, &allowed)? || actual > only_add(&expected, &allowed)? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn numeric(message: &str) -> PortfolioError {
    PortfolioError::Numeric(OnlyDomainError::Validation(message.into()))
}

#[cfg(test)]
#[path = "tests/risk_parity.rs"]
mod tests;
