//! 确定性的多头组合选取与权重分配。

use onlyalpha_domain::{
    errors::OnlyDomainError,
    identifiers::OnlyInstrumentId,
    numeric::{OnlyDecimal, only_add, only_divide, only_multiply, only_remainder, only_subtract},
};
use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fmt,
};

mod risk_parity;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub instrument: OnlyInstrumentId,
    pub score: Option<OnlyDecimal>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Selection<'a> {
    All,
    TopK(usize),
    /// 先保留有有效评分的全部持仓，再补空位并限制主动换出数量。
    TopKDropout {
        k: usize,
        max_replacements: usize,
        holdings: &'a [OnlyInstrumentId],
    },
    /// 优先保留排名在退出线以内的持仓，再按排名补足。
    RankBuffer {
        k: usize,
        exit_rank: usize,
        holdings: &'a [OnlyInstrumentId],
    },
}

impl<'a> Selection<'a> {
    fn holdings(self) -> Option<&'a [OnlyInstrumentId]> {
        match self {
            Self::All | Self::TopK(_) => None,
            Self::TopKDropout { holdings, .. } | Self::RankBuffer { holdings, .. } => {
                Some(holdings)
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Weighting {
    Equal,
    Score,
    /// 在入选集合内按分数及规范 ID 排名，依次分配 n 到 1 的线性基数。
    Rank,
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
    /// 入选标的的正风险预算之和必须精确等于 1。
    CustomRiskBudget {
        instruments: &'a [OnlyInstrumentId],
        covariance: &'a [Vec<OnlyDecimal>],
        budgets: &'a [(OnlyInstrumentId, OnlyDecimal)],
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
    MissingHoldingCoverage(OnlyInstrumentId),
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
            Self::MissingHoldingCoverage(instrument) => {
                write!(
                    f,
                    "portfolio candidate or score missing for holding {instrument}"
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
    Capped,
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

/// 计算完整目标。缺分标的仅在全选等权时参与。
/// 持仓感知选取要求全部入选标的获得正权重，其余选取省略零目标。
pub fn construct(
    candidates: &[Candidate],
    selection: Selection<'_>,
    weighting: Weighting,
    constraints: &Constraints,
) -> Result<Allocation, PortfolioError> {
    construct_weighted(
        candidates,
        selection,
        weighting,
        constraints,
        AllocationRule::Legacy,
    )
}

/// 用同一选取和配权规则计算目标，并按剩余基数比例重分超过单标的上限的份额。
pub fn construct_capped(
    candidates: &[Candidate],
    selection: Selection<'_>,
    weighting: Weighting,
    constraints: &Constraints,
) -> Result<Allocation, PortfolioError> {
    construct_weighted(
        candidates,
        selection,
        weighting,
        constraints,
        AllocationRule::Capped,
    )
}

fn construct_weighted(
    candidates: &[Candidate],
    selection: Selection<'_>,
    weighting: Weighting,
    constraints: &Constraints,
    rule: AllocationRule,
) -> Result<Allocation, PortfolioError> {
    let budget = Budget::new(constraints)?;
    let one = "1".parse()?;
    let mut selected = select(candidates, selection, weighting != Weighting::Equal, &one)?;
    if weighting == Weighting::Rank {
        selected.sort_unstable_by(rank_order);
    }
    let required = selected.len();
    for (index, candidate) in selected.iter_mut().enumerate() {
        match weighting {
            Weighting::Equal => candidate.basis = one.clone(),
            Weighting::Rank => candidate.basis = (required - index).to_string().parse()?,
            Weighting::Score if candidate.basis.is_negative() => {
                return Err(PortfolioError::InvalidInput("negative selected score"));
            }
            Weighting::Score => {}
        }
    }
    let allocation = allocate(selected, budget, rule)?;
    if selection.holdings().is_some() && allocation.weights.len() != required {
        return Err(PortfolioError::Infeasible("selected weight is zero"));
    }
    Ok(allocation)
}

/// 使用已冻结的风险输入构建完整目标。排名仍使用候选分数。
/// 任一入选标的缺少风险数据或目标量化为零时拒绝整次分配。
pub fn construct_risk_weighted(
    candidates: &[Candidate],
    selection: Selection<'_>,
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
        } => risk_parity::construct(selected, budget, instruments, covariance, None),
        RiskWeighting::CustomRiskBudget {
            instruments,
            covariance,
            budgets,
        } => risk_parity::construct(selected, budget, instruments, covariance, Some(budgets)),
    }
}

fn allocate(
    mut selected: Vec<Selected<'_>>,
    budget: Budget,
    rule: AllocationRule,
) -> Result<Allocation, PortfolioError> {
    let zero: OnlyDecimal = "0".parse()?;
    let one: OnlyDecimal = "1".parse()?;
    let mut total_basis = selected.iter().try_fold(zero.clone(), |total, candidate| {
        only_add(&total, &candidate.basis)
    })?;
    if total_basis.is_zero() {
        return Err(PortfolioError::InvalidInput("selected scores sum to zero"));
    }
    let budget_units = only_divide(&budget.invested_weight, &budget.quantum)?;
    let cap_units = only_divide(&budget.max_weight, &budget.quantum)?;
    if rule == AllocationRule::Capped {
        let positive_count: OnlyDecimal = selected
            .iter()
            .filter(|candidate| !candidate.basis.is_zero())
            .count()
            .to_string()
            .parse()?;
        if only_multiply(&cap_units, &positive_count)? < budget_units {
            return Err(PortfolioError::Infeasible(
                "maximum weights cannot fill investment budget",
            ));
        }
        selected.sort_unstable_by(rank_order);
    }
    let mut quotas = Vec::with_capacity(selected.len());
    let mut distributable = budget_units;
    let mut selected = selected.into_iter().peekable();
    if rule == AllocationRule::Capped {
        // 最高基数达到上限时先锁定其份额，其余继续按比例分配。
        while let Some(candidate) = selected.peek() {
            let numerator = only_multiply(&distributable, &candidate.basis)?;
            if numerator <= only_multiply(&cap_units, &total_basis)? {
                break;
            }
            total_basis = only_subtract(&total_basis, &candidate.basis)?;
            distributable = only_subtract(&distributable, &cap_units)?;
            let candidate = selected.next().expect("candidate was peeked");
            quotas.push(Quota {
                instrument: candidate.instrument,
                key: candidate.key,
                units: cap_units.clone(),
                remainder: zero.clone(),
            });
        }
    }
    let cap_numerator = if rule == AllocationRule::RiskParity {
        None
    } else {
        Some(only_multiply(&cap_units, &total_basis)?)
    };
    let mut remaining = distributable.clone();
    for candidate in selected {
        let numerator = only_multiply(&distributable, &candidate.basis)?;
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
        if rule == AllocationRule::Capped && quota.units == cap_units {
            continue;
        }
        quota.units = only_add(&quota.units, &one)?;
        remaining = only_subtract(&remaining, &one)?;
    }

    quotas.sort_unstable_by(|left, right| left.key.cmp(&right.key));
    let mut weights = Vec::with_capacity(quotas.len());
    let mut total_weight = zero;
    for quota in quotas {
        if quota.units.is_zero() {
            if matches!(
                rule,
                AllocationRule::InverseVolatility | AllocationRule::RiskParity
            ) {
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
    selection: Selection<'_>,
    requires_score: bool,
    one: &OnlyDecimal,
) -> Result<Vec<Selected<'a>>, PortfolioError> {
    let required = match selection {
        Selection::All => 1,
        Selection::TopK(0) => return Err(PortfolioError::InvalidInput("TopK requires k > 0")),
        Selection::TopK(k) | Selection::TopKDropout { k, .. } | Selection::RankBuffer { k, .. } => {
            k
        }
    };
    if let Selection::TopKDropout {
        max_replacements, ..
    } = selection
        && (required == 0 || max_replacements > required)
    {
        return Err(PortfolioError::InvalidInput("invalid Top-K Dropout limits"));
    }
    if let Selection::RankBuffer { exit_rank, .. } = selection
        && (required == 0 || exit_rank < required)
    {
        return Err(PortfolioError::InvalidInput("invalid Rank Buffer ranks"));
    }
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

    let needs_score = !matches!(selection, Selection::All) || requires_score;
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
    let held = selection
        .holdings()
        .map(|holdings| holding_keys(&selected, holdings, required))
        .transpose()?
        .unwrap_or_default();
    if selected.len() < required {
        return Err(PortfolioError::InsufficientCandidates {
            required,
            available: selected.len(),
        });
    }
    if !matches!(selection, Selection::All) {
        selected.sort_unstable_by(rank_order);
    }
    match selection {
        Selection::All => Ok(selected),
        Selection::TopK(k) => {
            selected.truncate(k);
            Ok(selected)
        }
        Selection::TopKDropout {
            k,
            max_replacements,
            ..
        } => Ok(dropout(selected, &held, k, max_replacements)),
        Selection::RankBuffer { k, exit_rank, .. } => {
            Ok(rank_buffer(selected, &held, k, exit_rank))
        }
    }
}

fn rank_order(left: &Selected<'_>, right: &Selected<'_>) -> Ordering {
    decimal_order(&right.basis, &left.basis).then_with(|| left.key.cmp(&right.key))
}

fn holding_keys(
    selected: &[Selected<'_>],
    holdings: &[OnlyInstrumentId],
    k: usize,
) -> Result<BTreeSet<String>, PortfolioError> {
    if holdings.len() > k {
        return Err(PortfolioError::InvalidInput(
            "more holdings than target positions",
        ));
    }
    let held: BTreeMap<_, _> = holdings.iter().map(|id| (id.to_string(), id)).collect();
    if held.len() != holdings.len() {
        return Err(PortfolioError::InvalidInput("duplicate holding instrument"));
    }
    // 进入排名的标的才同时具备候选资格和有效评分。
    let scored: BTreeSet<_> = selected
        .iter()
        .map(|candidate| candidate.key.as_str())
        .collect();
    for (key, id) in &held {
        if !scored.contains(key.as_str()) {
            return Err(PortfolioError::MissingHoldingCoverage((*id).clone()));
        }
    }
    Ok(held.into_keys().collect())
}

fn dropout<'a>(
    ranked: Vec<Selected<'a>>,
    held: &BTreeSet<String>,
    k: usize,
    max_replacements: usize,
) -> Vec<Selected<'a>> {
    let (mut selected, challengers): (Vec<_>, Vec<_>) = ranked
        .into_iter()
        .partition(|candidate| held.contains(&candidate.key));
    let original = selected.len();
    let mut challengers = challengers.into_iter();
    selected.extend(challengers.by_ref().take(k - original));

    // 仅将表现更好的候补换入，同分保留原持仓。
    for (incumbent, challenger) in selected[..original]
        .iter_mut()
        .rev()
        .zip(challengers)
        .take(max_replacements)
    {
        if challenger.basis <= incumbent.basis {
            break;
        }
        *incumbent = challenger;
    }
    selected
}

fn rank_buffer<'a>(
    ranked: Vec<Selected<'a>>,
    held: &BTreeSet<String>,
    k: usize,
    exit_rank: usize,
) -> Vec<Selected<'a>> {
    let mut selected = Vec::with_capacity(k);
    let mut candidates = Vec::new();
    for (index, candidate) in ranked.into_iter().enumerate() {
        if index < exit_rank && held.contains(&candidate.key) {
            selected.push(candidate);
        } else {
            candidates.push(candidate);
        }
    }
    selected.extend(candidates.into_iter().take(k - selected.len()));
    selected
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
#[path = "tests/holding_selection.rs"]
mod holding_selection_tests;

#[cfg(test)]
#[path = "tests/inverse_volatility.rs"]
mod inverse_volatility_tests;
