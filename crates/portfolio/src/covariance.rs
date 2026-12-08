use super::{PortfolioError, Selected, canonical_risk, numeric};
use onlyalpha_domain::{
    errors::OnlyDomainError,
    identifiers::OnlyInstrumentId,
    numeric::{OnlyDecimal, only_add, only_divide, only_multiply, only_subtract},
};
use std::collections::BTreeMap;

pub(super) const MAX_INSTRUMENTS: usize = 128;

pub(super) fn selected_covariance(
    selected: &[Selected<'_>],
    instruments: &[OnlyInstrumentId],
    covariance: &[Vec<OnlyDecimal>],
) -> Result<Vec<Vec<OnlyDecimal>>, PortfolioError> {
    let keys: Vec<_> = selected.iter().map(|asset| asset.key.as_str()).collect();
    align_covariance(&keys, instruments, covariance)
}

pub(super) fn align_covariance(
    keys: &[&str],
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
    let indexes: Vec<_> = keys
        .iter()
        .map(|key| {
            positions
                .get(*key)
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

pub(super) fn check_positive_definite(
    covariance: &[Vec<OnlyDecimal>],
) -> Result<(), PortfolioError> {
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

pub(super) fn matrix_product(
    matrix: &[Vec<OnlyDecimal>],
    values: &[OnlyDecimal],
) -> Result<Vec<OnlyDecimal>, OnlyDomainError> {
    matrix.iter().map(|row| dot(row, values)).collect()
}

pub(super) fn dot(
    left: &[OnlyDecimal],
    right: &[OnlyDecimal],
) -> Result<OnlyDecimal, OnlyDomainError> {
    left.iter()
        .zip(right)
        .try_fold("0".parse()?, |sum, (a, b)| {
            only_add(&sum, &only_multiply(a, b)?)
        })
}
