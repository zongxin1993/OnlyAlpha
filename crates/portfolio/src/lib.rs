//! 确定性的多头组合选取与权重分配。

use onlyalpha_domain::{
    errors::OnlyDomainError,
    identifiers::OnlyInstrumentId,
    numeric::{OnlyDecimal, only_add, only_divide, only_multiply, only_remainder, only_subtract},
};
use std::{cmp::Ordering, collections::BTreeMap, error::Error, fmt};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub instrument: OnlyInstrumentId,
    pub score: Option<OnlyDecimal>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Selection {
    All,
    TopK(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Weighting {
    Equal,
    Score,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Constraints {
    pub invested_weight: OnlyDecimal,
    pub max_weight: OnlyDecimal,
    pub min_cash_weight: OnlyDecimal,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Allocation {
    pub weights: Vec<(OnlyInstrumentId, OnlyDecimal)>,
    pub cash_weight: OnlyDecimal,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PortfolioError {
    InvalidInput(&'static str),
    InsufficientCandidates { required: usize, available: usize },
    Infeasible(&'static str),
    Numeric(OnlyDomainError),
}

impl fmt::Display for PortfolioError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(reason) => write!(f, "invalid portfolio input: {reason}"),
            Self::InsufficientCandidates {
                required,
                available,
            } => {
                write!(
                    f,
                    "portfolio requires {required} candidates, found {available}"
                )
            }
            Self::Infeasible(reason) => write!(f, "infeasible portfolio allocation: {reason}"),
            Self::Numeric(error) => write!(f, "portfolio arithmetic failed: {error}"),
        }
    }
}

impl Error for PortfolioError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Numeric(error) => Some(error),
            _ => None,
        }
    }
}

impl From<OnlyDomainError> for PortfolioError {
    fn from(error: OnlyDomainError) -> Self {
        Self::Numeric(error)
    }
}

struct Selected<'a> {
    instrument: &'a OnlyInstrumentId,
    key: String,
    basis: OnlyDecimal,
}

struct Quota<'a> {
    instrument: &'a OnlyInstrumentId,
    key: String,
    units: OnlyDecimal,
    remainder: OnlyDecimal,
}

/// 计算完整目标。缺分标的仅在全选等权时参与，零目标从结果中省略。
pub fn construct(
    candidates: &[Candidate],
    selection: Selection,
    weighting: Weighting,
    constraints: &Constraints,
) -> Result<Allocation, PortfolioError> {
    let zero: OnlyDecimal = "0".parse()?;
    let one: OnlyDecimal = "1".parse()?;
    let quantum: OnlyDecimal = "0.000000000001".parse()?;
    let invested_weight = canonical(&constraints.invested_weight, "invested_weight precision")?;
    let max_weight = canonical(&constraints.max_weight, "max_weight precision")?;
    let min_cash_weight = canonical(&constraints.min_cash_weight, "min_cash_weight precision")?;
    if invested_weight <= zero || invested_weight > one {
        return Err(PortfolioError::InvalidInput(
            "invested_weight outside (0, 1]",
        ));
    }
    if max_weight <= zero || max_weight > one {
        return Err(PortfolioError::InvalidInput("max_weight outside (0, 1]"));
    }
    if min_cash_weight < zero || min_cash_weight > one {
        return Err(PortfolioError::InvalidInput(
            "min_cash_weight outside [0, 1]",
        ));
    }
    let cash_weight = only_subtract(&one, &invested_weight)?;
    if cash_weight < min_cash_weight {
        return Err(PortfolioError::Infeasible("cash weight below minimum"));
    }

    let selected = select(candidates, selection, weighting, &one)?;
    let total_basis = selected.iter().try_fold(zero.clone(), |total, candidate| {
        only_add(&total, &candidate.basis)
    })?;
    if total_basis.is_zero() {
        return Err(PortfolioError::InvalidInput("selected scores sum to zero"));
    }
    let budget_units = only_divide(&invested_weight, &quantum)?;
    let cap_units = only_divide(&max_weight, &quantum)?;
    let cap_numerator = only_multiply(&cap_units, &total_basis)?;
    let mut quotas = Vec::with_capacity(selected.len());
    let mut remaining = budget_units.clone();
    for candidate in selected {
        let numerator = only_multiply(&budget_units, &candidate.basis)?;
        if numerator > cap_numerator {
            return Err(PortfolioError::Infeasible("ideal weight exceeds maximum"));
        }
        // 先取精确余数，减掉余数后再除，商为整数。
        let remainder = only_remainder(&numerator, &total_basis)?;
        let units = only_divide(&only_subtract(&numerator, &remainder)?, &total_basis)?;
        remaining = only_subtract(&remaining, &units)?;
        quotas.push(Quota {
            instrument: candidate.instrument,
            key: candidate.key,
            units,
            remainder,
        });
    }

    quotas.sort_unstable_by(|left, right| {
        decimal_order(&right.remainder, &left.remainder).then_with(|| left.key.cmp(&right.key))
    });
    for quota in &mut quotas {
        if remaining.is_zero() {
            break;
        }
        quota.units = only_add(&quota.units, &one)?;
        remaining = only_subtract(&remaining, &one)?;
    }

    quotas.sort_unstable_by(|left, right| left.key.cmp(&right.key));
    let mut weights = Vec::with_capacity(quotas.len());
    let mut total_weight = zero;
    for quota in quotas {
        if quota.units.is_zero() {
            continue;
        }
        let weight = only_multiply(&quota.units, &quantum)?;
        if weight > max_weight {
            return Err(PortfolioError::Infeasible(
                "quantized weight exceeds maximum",
            ));
        }
        total_weight = only_add(&total_weight, &weight)?;
        weights.push((quota.instrument.clone(), weight));
    }
    if total_weight != invested_weight || only_subtract(&one, &total_weight)? < min_cash_weight {
        return Err(PortfolioError::Numeric(OnlyDomainError::Validation(
            "quantized allocation violates investment or cash budget".into(),
        )));
    }
    Ok(Allocation {
        weights,
        cash_weight,
    })
}

fn select<'a>(
    candidates: &'a [Candidate],
    selection: Selection,
    weighting: Weighting,
    one: &OnlyDecimal,
) -> Result<Vec<Selected<'a>>, PortfolioError> {
    let required = match selection {
        Selection::All => 1,
        Selection::TopK(0) => return Err(PortfolioError::InvalidInput("TopK requires k > 0")),
        Selection::TopK(k) => k,
    };
    let mut by_id = BTreeMap::new();
    for candidate in candidates {
        if by_id
            .insert(candidate.instrument.to_string(), candidate)
            .is_some()
        {
            return Err(PortfolioError::InvalidInput(
                "duplicate candidate instrument",
            ));
        }
    }

    let needs_score = selection != Selection::All || weighting == Weighting::Score;
    let mut selected = Vec::with_capacity(by_id.len());
    for (key, candidate) in by_id {
        let basis = if needs_score {
            let Some(score) = &candidate.score else {
                continue;
            };
            canonical(score, "candidate score precision")?
        } else {
            one.clone()
        };
        selected.push(Selected {
            instrument: &candidate.instrument,
            key,
            basis,
        });
    }
    if selected.len() < required {
        return Err(PortfolioError::InsufficientCandidates {
            required,
            available: selected.len(),
        });
    }
    if let Selection::TopK(k) = selection {
        selected.sort_unstable_by(|left, right| {
            decimal_order(&right.basis, &left.basis).then_with(|| left.key.cmp(&right.key))
        });
        selected.truncate(k);
    }
    for candidate in &mut selected {
        match weighting {
            Weighting::Equal => candidate.basis = one.clone(),
            Weighting::Score if candidate.basis.is_negative() => {
                return Err(PortfolioError::InvalidInput("negative selected score"));
            }
            Weighting::Score => {}
        }
    }
    Ok(selected)
}

fn canonical(value: &OnlyDecimal, reason: &'static str) -> Result<OnlyDecimal, PortfolioError> {
    Ok(value
        .to_bounded_plain_string(28, 12)
        .ok_or(PortfolioError::InvalidInput(reason))?
        .parse()?)
}

fn decimal_order(left: &OnlyDecimal, right: &OnlyDecimal) -> Ordering {
    left.partial_cmp(right)
        .expect("OnlyDecimal values are finite")
}

#[cfg(test)]
#[path = "tests/construction.rs"]
mod construction_tests;
