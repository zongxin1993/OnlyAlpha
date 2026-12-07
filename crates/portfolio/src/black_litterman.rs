use super::covariance::{dot, matrix_product};
use super::{
    BlackLittermanView, PortfolioError, Selected, canonical_risk, decimal_order,
    quadratic::solve_spd_system,
};
use onlyalpha_domain::numeric::{OnlyDecimal, only_add, only_multiply, only_subtract};
use std::cmp::Ordering;

const MAX_VIEWS: usize = 32;

struct View {
    exposures: Vec<OnlyDecimal>,
    target_return: OnlyDecimal,
    error_variance: OnlyDecimal,
}

struct ViewSystem {
    innovation: Vec<Vec<OnlyDecimal>>,
    rhs: Vec<Vec<OnlyDecimal>>,
}

pub(super) fn posterior_objective(
    selected: &[Selected<'_>],
    covariance: &[Vec<OnlyDecimal>],
    prior_returns: &[OnlyDecimal],
    tau: &OnlyDecimal,
    views: &[BlackLittermanView<'_>],
    return_preference: &OnlyDecimal,
) -> Result<(Vec<Vec<OnlyDecimal>>, Vec<OnlyDecimal>), PortfolioError> {
    let zero: OnlyDecimal = "0".parse()?;
    let tau = canonical_risk(tau, "Black-Litterman tau precision")?;
    if tau <= zero {
        return Err(PortfolioError::InvalidInput(
            "Black-Litterman tau must be positive",
        ));
    }
    let preference = canonical_risk(return_preference, "return preference precision")?;
    if preference.is_negative() {
        return Err(PortfolioError::InvalidInput(
            "return preference must be nonnegative",
        ));
    }
    let views = canonical_views(selected, views, &zero)?;

    let covariance_scale = only_add(&"1".parse()?, &tau)?;
    let mut predictive_covariance = covariance
        .iter()
        .map(|row| {
            row.iter()
                .map(|value| only_multiply(value, &covariance_scale))
                .collect::<Result<Vec<_>, _>>()
        })
        .collect::<Result<Vec<_>, _>>()?;
    if views.is_empty() {
        let linear = prior_returns
            .iter()
            .map(|value| only_multiply(value, &preference))
            .collect::<Result<Vec<_>, _>>()?;
        return Ok((predictive_covariance, linear));
    }

    let ViewSystem { innovation, rhs } =
        view_system(covariance, prior_returns, &tau, &views, &zero)?;
    let (numerators, denominator) = solve_spd_system(&innovation, &rhs)?;

    let residual_numerators: Vec<_> = numerators.iter().map(|row| row[0].clone()).collect();
    let covariance_numerators: Vec<Vec<_>> = (1..=selected.len())
        .map(|column| numerators.iter().map(|row| row[column].clone()).collect())
        .collect();
    let mut linear = Vec::with_capacity(prior_returns.len());
    // 均值和预测协方差共用正分母。二次目标整体乘该分母后仍有相同最优解。
    for (i, prior_return) in prior_returns.iter().enumerate() {
        let projected: Vec<_> = rhs.iter().map(|row| row[i + 1].clone()).collect();
        let scaled_return = only_add(
            &only_multiply(prior_return, &denominator)?,
            &dot(&projected, &residual_numerators)?,
        )?;
        linear.push(only_multiply(&scaled_return, &preference)?);
        for (j, column) in covariance_numerators.iter().enumerate().skip(i) {
            let entry = only_subtract(
                &only_multiply(&predictive_covariance[i][j], &denominator)?,
                &dot(&projected, column)?,
            )?;
            predictive_covariance[i][j] = entry.clone();
            predictive_covariance[j][i] = entry;
        }
    }
    Ok((predictive_covariance, linear))
}

fn view_system(
    covariance: &[Vec<OnlyDecimal>],
    prior_returns: &[OnlyDecimal],
    tau: &OnlyDecimal,
    views: &[View],
    zero: &OnlyDecimal,
) -> Result<ViewSystem, PortfolioError> {
    // 每行右端依次为观点与先验之差、该观点与各标的的先验误差协方差。
    // 联合求解 S X = [r, Uᵀ]，其中 S = P U + Ω、U = τΣPᵀ。
    let mut rhs = Vec::with_capacity(views.len());
    for view in views {
        let residual = only_subtract(&view.target_return, &dot(&view.exposures, prior_returns)?)?;
        let mut row = Vec::with_capacity(prior_returns.len() + 1);
        row.push(residual);
        for projected in matrix_product(covariance, &view.exposures)? {
            row.push(only_multiply(&projected, tau)?);
        }
        rhs.push(row);
    }
    let mut innovation = vec![vec![zero.clone(); views.len()]; views.len()];
    for (i, view) in views.iter().enumerate() {
        for (j, right) in rhs.iter().enumerate().skip(i) {
            let mut entry = dot(&view.exposures, &right[1..])?;
            if i == j {
                entry = only_add(&entry, &view.error_variance)?;
            }
            innovation[i][j] = entry.clone();
            innovation[j][i] = entry;
        }
    }
    Ok(ViewSystem { innovation, rhs })
}

fn canonical_views(
    selected: &[Selected<'_>],
    inputs: &[BlackLittermanView<'_>],
    zero: &OnlyDecimal,
) -> Result<Vec<View>, PortfolioError> {
    if inputs.len() > MAX_VIEWS {
        return Err(PortfolioError::InvalidInput(
            "Black-Litterman accepts at most 32 views",
        ));
    }
    let mut views = Vec::with_capacity(inputs.len());
    for input in inputs {
        if input.exposures.is_empty() {
            return Err(PortfolioError::InvalidInput(
                "Black-Litterman view has no exposures",
            ));
        }
        let mut exposures = vec![zero.clone(); selected.len()];
        for (instrument, exposure) in input.exposures {
            let key = instrument.to_string();
            let index = selected
                .binary_search_by(|candidate| candidate.key.cmp(&key))
                .map_err(|_| {
                    PortfolioError::InvalidInput("Black-Litterman view instrument is not selected")
                })?;
            if !exposures[index].is_zero() {
                return Err(PortfolioError::InvalidInput(
                    "duplicate Black-Litterman view instrument",
                ));
            }
            let exposure = canonical_risk(exposure, "Black-Litterman exposure precision")?;
            if exposure.is_zero() {
                return Err(PortfolioError::InvalidInput(
                    "Black-Litterman view exposure must be nonzero",
                ));
            }
            exposures[index] = exposure;
        }
        let target_return = canonical_risk(
            input.target_return,
            "Black-Litterman target return precision",
        )?;
        let error_variance = canonical_risk(
            input.error_variance,
            "Black-Litterman view error variance precision",
        )?;
        if &error_variance <= zero {
            return Err(PortfolioError::InvalidInput(
                "Black-Litterman view error variance must be positive",
            ));
        }
        views.push(View {
            exposures,
            target_return,
            error_variance,
        });
    }
    views.sort_unstable_by(view_order);
    if views
        .windows(2)
        .any(|pair| view_order(&pair[0], &pair[1]).is_eq())
    {
        return Err(PortfolioError::InvalidInput(
            "duplicate Black-Litterman view",
        ));
    }
    Ok(views)
}

fn view_order(left: &View, right: &View) -> Ordering {
    left.exposures
        .iter()
        .zip(&right.exposures)
        .map(|(a, b)| decimal_order(a, b))
        .find(|order| !order.is_eq())
        .unwrap_or(Ordering::Equal)
        .then_with(|| decimal_order(&left.target_return, &right.target_return))
        .then_with(|| decimal_order(&left.error_variance, &right.error_variance))
}

#[cfg(test)]
#[path = "tests/black_litterman_model.rs"]
mod tests;
