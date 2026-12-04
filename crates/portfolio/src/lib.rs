//! 确定性的多头组合选取与权重分配。

use onlyalpha_domain::{
    errors::OnlyDomainError,
    identifiers::OnlyInstrumentId,
    numeric::{OnlyDecimal, only_add, only_divide, only_multiply, only_remainder, only_subtract},
};
use std::{cmp::Ordering, collections::BTreeMap, error::Error, fmt};

mod risk_parity;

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

/// 由调用方冻结并按标的标识提供的风险输入。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RiskWeighting<'a> {
    /// 各标的同一收益口径、频率和窗口下的波动率。
    InverseVolatility(&'a [(OnlyInstrumentId, OnlyDecimal)]),
    /// 全部行列共用一个标的轴的协方差，按相同风险预算分配。
    RiskParity {
        instruments: &'a [OnlyInstrumentId],
        covariance: &'a [Vec<OnlyDecimal>],
    },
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

struct Budget {
    invested_weight: OnlyDecimal,
    max_weight: OnlyDecimal,
    cash_weight: OnlyDecimal,
    quantum: OnlyDecimal,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AllocationRule {
    Legacy,
    InverseVolatility,
    RiskParity,
}

impl Budget {
    fn new(constraints: &Constraints) -> Result<Self, PortfolioError> {
        let zero: OnlyDecimal = "0".parse()?;
        let one: OnlyDecimal = "1".parse()?;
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
        Ok(Self {
            invested_weight,
            max_weight,
            cash_weight,
            quantum: "0.000000000001".parse()?,
        })
    }
}

/// 计算完整目标。缺分标的仅在全选等权时参与，零目标从结果中省略。
pub fn construct(
    candidates: &[Candidate],
    selection: Selection,
    weighting: Weighting,
    constraints: &Constraints,
) -> Result<Allocation, PortfolioError> {
    let budget = Budget::new(constraints)?;
    let one = "1".parse()?;
    let mut selected = select(candidates, selection, weighting == Weighting::Score, &one)?;
    for candidate in &mut selected {
        match weighting {
            Weighting::Equal => candidate.basis = one.clone(),
            Weighting::Score if candidate.basis.is_negative() => {
                return Err(PortfolioError::InvalidInput("negative selected score"));
            }
            Weighting::Score => {}
        }
    }
    allocate(selected, budget, AllocationRule::Legacy)
}

/// 使用已冻结的风险输入构建完整目标。Top-K 仍按候选分数选取。
/// 任一入选标的缺少风险数据或目标量化为零时拒绝整次分配。
pub fn construct_risk_weighted(
    candidates: &[Candidate],
    selection: Selection,
    method: RiskWeighting<'_>,
    constraints: &Constraints,
) -> Result<Allocation, PortfolioError> {
    let budget = Budget::new(constraints)?;
    let one = "1".parse()?;
    let mut selected = select(candidates, selection, false, &one)?;
    match method {
        RiskWeighting::InverseVolatility(volatilities) => {
            inverse_volatility(&mut selected, volatilities, &one)?;
            allocate(selected, budget, AllocationRule::InverseVolatility)
        }
        RiskWeighting::RiskParity {
            instruments,
            covariance,
        } => risk_parity::construct(selected, budget, instruments, covariance),
    }
}

fn allocate(
    selected: Vec<Selected<'_>>,
    budget: Budget,
    rule: AllocationRule,
) -> Result<Allocation, PortfolioError> {
    let zero: OnlyDecimal = "0".parse()?;
    let one: OnlyDecimal = "1".parse()?;
    let total_basis = selected.iter().try_fold(zero.clone(), |total, candidate| {
        only_add(&total, &candidate.basis)
    })?;
    if total_basis.is_zero() {
        return Err(PortfolioError::InvalidInput("selected scores sum to zero"));
    }
    let budget_units = only_divide(&budget.invested_weight, &budget.quantum)?;
    let cap_numerator = if rule == AllocationRule::RiskParity {
        None
    } else {
        let cap_units = only_divide(&budget.max_weight, &budget.quantum)?;
        Some(only_multiply(&cap_units, &total_basis)?)
    };
    let mut quotas = Vec::with_capacity(selected.len());
    let mut remaining = budget_units.clone();
    for candidate in selected {
        let numerator = only_multiply(&budget_units, &candidate.basis)?;
        if cap_numerator.as_ref().is_some_and(|cap| &numerator > cap) {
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
            if rule != AllocationRule::Legacy {
                return Err(PortfolioError::Infeasible("selected weight rounds to zero"));
            }
            continue;
        }
        let weight = only_multiply(&quota.units, &budget.quantum)?;
        if weight > budget.max_weight {
            return Err(PortfolioError::Infeasible(
                "quantized weight exceeds maximum",
            ));
        }
        total_weight = only_add(&total_weight, &weight)?;
        weights.push((quota.instrument.clone(), weight));
    }
    if total_weight != budget.invested_weight {
        return Err(PortfolioError::Numeric(OnlyDomainError::Validation(
            "quantized allocation violates investment or cash budget".into(),
        )));
    }
    Ok(Allocation {
        weights,
        cash_weight: budget.cash_weight,
    })
}

fn select<'a>(
    candidates: &'a [Candidate],
    selection: Selection,
    requires_score: bool,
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

    let needs_score = selection != Selection::All || requires_score;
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
    Ok(selected)
}

fn inverse_volatility(
    selected: &mut [Selected<'_>],
    volatilities: &[(OnlyInstrumentId, OnlyDecimal)],
    one: &OnlyDecimal,
) -> Result<(), PortfolioError> {
    let mut by_instrument = BTreeMap::new();
    for (instrument, volatility) in volatilities {
        let volatility = canonical_risk(volatility, "volatility precision")?;
        if by_instrument
            .insert(instrument.to_string(), volatility)
            .is_some()
        {
            return Err(PortfolioError::InvalidInput(
                "duplicate volatility instrument",
            ));
        }
    }
    let mut by_volatility = BTreeMap::new();
    for candidate in selected {
        let volatility = by_instrument
            .get(&candidate.key)
            .ok_or(PortfolioError::InvalidInput(
                "missing volatility for selected instrument",
            ))?;
        if volatility.is_zero() || volatility.is_negative() {
            return Err(PortfolioError::InvalidInput(
                "selected volatility must be positive",
            ));
        }
        by_volatility
            .entry(volatility.to_string())
            .or_insert_with(|| (volatility, Vec::new()))
            .1
            .push(candidate);
    }
    // 每个不同波动率只乘一次，公共乘积除以各波动率始终是精确十进制。
    let product = by_volatility
        .values()
        .try_fold(one.clone(), |product, (volatility, _)| {
            only_multiply(&product, volatility)
        })?;
    for (volatility, candidates) in by_volatility.into_values() {
        let basis = only_divide(&product, volatility)?;
        for candidate in candidates {
            candidate.basis = basis.clone();
        }
    }
    Ok(())
}

fn canonical(value: &OnlyDecimal, reason: &'static str) -> Result<OnlyDecimal, PortfolioError> {
    Ok(value
        .to_bounded_plain_string(28, 12)
        .ok_or(PortfolioError::InvalidInput(reason))?
        .parse()?)
}

fn canonical_risk(
    value: &OnlyDecimal,
    reason: &'static str,
) -> Result<OnlyDecimal, PortfolioError> {
    Ok(value
        .to_bounded_plain_string(28, 24)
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

#[cfg(test)]
#[path = "tests/inverse_volatility.rs"]
mod inverse_volatility_tests;
