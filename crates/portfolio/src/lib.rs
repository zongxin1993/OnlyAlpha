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

mod black_litterman;
mod capped_allocation;
mod covariance;
mod cvar;
mod exact;
mod exposure_constraints;
mod exposure_weights;
mod holding_constraints;
mod hrp;
mod linear;
mod optimization_weights;
mod quadratic;
mod risk_limits;
mod risk_parity;
mod robust;
mod trade_constraints;
mod turnover;

use optimization_weights::LinearOptimization;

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
    /// 按相关性聚类、准对角排序并递归二分分配风险。
    HierarchicalRiskParity {
        instruments: &'a [OnlyInstrumentId],
        covariance: &'a [Vec<OnlyDecimal>],
    },
}

/// 对入选标的预期收益的线性观点。多个观点的误差必须相互独立。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlackLittermanView<'a> {
    /// 各标的的非零有符号系数。每个 ID 在同一观点中只能出现一次。
    pub exposures: &'a [(OnlyInstrumentId, OnlyDecimal)],
    /// 观点的目标收益，与先验预期收益采用相同口径和频率。
    pub target_return: &'a OnlyDecimal,
    /// 观点误差方差，严格为正，使用同周期的收益平方单位。
    pub error_variance: &'a OnlyDecimal,
}

/// 调用方在同一决策时点冻结的标的收益估计。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RobustReturnEstimate {
    pub instrument: OnlyInstrumentId,
    /// 与其他标的口径和周期一致的名义预期收益。
    pub nominal_return: OnlyDecimal,
    /// 同周期的最大下行偏差，必须非负。
    pub downside_deviation: OnlyDecimal,
}

/// 使用同一时点及收益周期的冻结输入，优化有固定投资额的多头权重。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OptimizationObjective<'a> {
    /// 在投资额和单标的上限内最小化组合方差。
    MinimumVariance {
        instruments: &'a [OnlyInstrumentId],
        covariance: &'a [Vec<OnlyDecimal>],
    },
    /// 最小化半方差减去按收益偏好系数加权的预期收益。
    MeanVariance {
        instruments: &'a [OnlyInstrumentId],
        covariance: &'a [Vec<OnlyDecimal>],
        expected_returns: &'a [(OnlyInstrumentId, OnlyDecimal)],
        return_preference: &'a OnlyDecimal,
    },
    /// 按同周期无风险利率计算超额收益，在可行的正超额收益组合中最大化夏普比率。
    MaximumSharpe {
        instruments: &'a [OnlyInstrumentId],
        covariance: &'a [Vec<OnlyDecimal>],
        expected_returns: &'a [(OnlyInstrumentId, OnlyDecimal)],
        risk_free_rate: &'a OnlyDecimal,
    },
    /// 最大化个体波动率的加权和与组合波动率之比。两者均由同一协方差计算。
    MaximumDiversification {
        instruments: &'a [OnlyInstrumentId],
        covariance: &'a [Vec<OnlyDecimal>],
    },
    /// 结合先验收益和误差相互独立的观点，按后验均值与预测协方差做均值—方差优化。
    BlackLitterman {
        instruments: &'a [OnlyInstrumentId],
        covariance: &'a [Vec<OnlyDecimal>],
        prior_returns: &'a [(OnlyInstrumentId, OnlyDecimal)],
        tau: &'a OnlyDecimal,
        views: &'a [BlackLittermanView<'a>],
        return_preference: &'a OnlyDecimal,
    },
    /// 最小化等概率损失场景的尾部平均损失。
    MinimumCvar {
        /// 场景损失矩阵的列轴，最多 64 个标的。
        instruments: &'a [OnlyInstrumentId],
        /// 1 到 256 个同周期场景。每行共享同一标的轴，损失为正，收益为负。
        scenario_losses: &'a [Vec<OnlyDecimal>],
        /// 显式置信度，必须在 (0.5, 1) 内。
        confidence: &'a OnlyDecimal,
    },
    /// 最大化预算化下行不确定集内的最坏预期收益。
    RobustMaximumReturn {
        /// 与入选标的按 ID 一一对应的估计，最多 64 项。
        estimates: &'a [RobustReturnEstimate],
        /// 下行偏差的总归一化额度，可含小数，取值为 [0, 入选标的数]。
        uncertainty_budget: &'a OnlyDecimal,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Constraints {
    pub invested_weight: OnlyDecimal,
    pub max_weight: OnlyDecimal,
    pub min_cash_weight: OnlyDecimal,
}

/// 同一交易前权益口径下的完整当前权重及资产双边换手上限。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TurnoverConstraint<'a> {
    /// 当前正持仓，包括未入选标的，最多 256 项。空列表表示全现金。
    pub current_weights: &'a [(OnlyInstrumentId, OnlyDecimal)],
    /// 当前现金权重。必须与全部当前资产权重精确合计为 1。
    pub current_cash_weight: &'a OnlyDecimal,
    /// 买入与卖出名义金额之和相对于当前权益的上限，范围为 [0, 2]。
    pub max_gross_turnover: &'a OnlyDecimal,
}

/// 本轮调仓的非负比例费用，按交易方向分别给出。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TradeCostRate {
    /// 买入费用占买入名义金额的比例。
    pub buy_rate: OnlyDecimal,
    /// 卖出费用占卖出名义金额的比例。
    pub sell_rate: OnlyDecimal,
}

/// 同一交易前权益口径下的交易成本预算。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TransactionCostConstraint<'a> {
    /// 费用总额占交易前权益的上限。
    pub max_cost: &'a OnlyDecimal,
    /// 键必须恰好覆盖入选标的和全部当前正仓的并集。
    pub rates: &'a [(OnlyInstrumentId, TradeCostRate)],
}

/// 冻结调仓窗口内的双向名义成交额上限，各为交易前权益的比例。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TradeLiquidityLimit {
    pub buy_limit: OnlyDecimal,
    pub sell_limit: OnlyDecimal,
}

/// 同时点、同币种、同一交易前权益口径下的冻结调仓输入。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TradeConstraints<'a> {
    /// 全部当前正仓，最多 256 项，空列表表示全现金。
    pub current_weights: &'a [(OnlyInstrumentId, OnlyDecimal)],
    /// 当前现金与全部当前资产权重必须精确合计为 1。
    pub current_cash_weight: &'a OnlyDecimal,
    /// 可选的买卖名义成交额合计上限，范围为 [0, 2]。
    pub max_gross_turnover: Option<&'a OnlyDecimal>,
    /// 可选的本轮调仓预计费用上限。
    pub transaction_cost: Option<TransactionCostConstraint<'a>>,
    /// 启用时键必须恰好覆盖入选标的和全部当前正仓的并集。
    pub liquidity: Option<&'a [(OnlyInstrumentId, TradeLiquidityLimit)]>,
}

/// 行业或板块的绝对目标权重区间。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupWeightLimit {
    pub min_weight: OnlyDecimal,
    pub max_weight: OnlyDecimal,
}

/// 调用方按同一分类层冻结的互斥分组。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GroupWeightConstraint<'a> {
    /// 入选标的与其唯一组键。
    pub membership: &'a [(OnlyInstrumentId, &'a str)],
    /// 声明组与其上下限。允许声明当期没有入选标的的组。
    pub limits: &'a [(&'a str, GroupWeightLimit)],
}

/// 目标权重减去基准权重的双向允许偏离。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveWeightLimit {
    pub benchmark_weight: OnlyDecimal,
    /// 非负的允许低配量。
    pub max_underweight: OnlyDecimal,
    /// 非负的允许超配量。
    pub max_overweight: OnlyDecimal,
}

/// 完整的冻结基准权重和按标的及现金提供的偏离限额。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ActiveWeightConstraint<'a> {
    /// 键恰好覆盖入选标的和基准正权重标的的并集。
    pub assets: &'a [(OnlyInstrumentId, ActiveWeightLimit)],
    /// 现金单独核对，基准资产与基准现金权重精确合计 1。
    pub cash: &'a ActiveWeightLimit,
}

/// 支持独立启用或联立的目标暴露约束。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExposureConstraints<'a> {
    pub group_weights: Option<GroupWeightConstraint<'a>>,
    pub active_weights: Option<ActiveWeightConstraint<'a>>,
}

/// 决定入选资产是固定持仓名单还是可优化的候选池。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HoldingMode {
    /// 全部入选标的都必须有正目标权重。
    Fixed,
    /// 由优化目标从入选池确定最终正仓。
    Optimize,
}

/// 按发布的正目标权重计量的持仓约束，现金不计入持仓数。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HoldingConstraints {
    pub mode: HoldingMode,
    /// 正仓的统一下限。省略时使用最小发布单位。
    pub min_position_weight: Option<OnlyDecimal>,
    pub min_holdings: Option<usize>,
    pub max_holdings: Option<usize>,
}

/// 按标的轴冻结的同一收益周期协方差。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RiskCovariance<'a> {
    pub instruments: &'a [OnlyInstrumentId],
    pub covariance: &'a [Vec<OnlyDecimal>],
    pub period: &'a str,
}

/// 指定收益周期内的非负标准差上限。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RiskCap<'a> {
    pub limit: &'a OnlyDecimal,
    pub period: &'a str,
}

/// 事前跟踪误差上限与完整基准。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TrackingErrorLimit<'a> {
    pub cap: RiskCap<'a>,
    /// 基准全部正权重成分，包括未入选的标的。
    pub benchmark_weights: &'a [(OnlyInstrumentId, OnlyDecimal)],
    /// 与基准正权重合计为 1。现金按确定性收益处理。
    pub benchmark_cash_weight: &'a OnlyDecimal,
}

/// 最小方差求解可独立启用或联立的两项风险上限。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RiskLimits<'a> {
    pub max_volatility: Option<RiskCap<'a>>,
    pub tracking_error: Option<TrackingErrorLimit<'a>>,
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
    HierarchicalRiskParity,
}

impl Budget {
    fn new(constraints: &Constraints) -> Result<Self, PortfolioError> {
        let (budget, minimum) = Self::parse(constraints)?;
        budget.require_minimum_cash(&minimum)?;
        Ok(budget)
    }

    fn parse(constraints: &Constraints) -> Result<(Self, OnlyDecimal), PortfolioError> {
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
        Ok((
            Self {
                invested_weight,
                max_weight,
                cash_weight,
                quantum: "0.000000000001".parse()?,
            },
            min_cash_weight,
        ))
    }

    fn require_minimum_cash(&self, minimum: &OnlyDecimal) -> Result<(), PortfolioError> {
        if &self.cash_weight < minimum {
            return Err(PortfolioError::Infeasible("cash weight below minimum"));
        }
        Ok(())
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
    if matches!(method, RiskWeighting::HierarchicalRiskParity { .. })
        && selection.holdings().is_some()
    {
        return Err(PortfolioError::InvalidInput(
            "hierarchical risk parity requires All or Top-K selection",
        ));
    }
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
        RiskWeighting::HierarchicalRiskParity {
            instruments,
            covariance,
        } => hrp::construct(selected, budget, instruments, covariance),
    }
}

/// 对 All 或 Top-K 选取的候选求解约束下的目标，并省略零权重。
/// 只有通过可行性和目标误差复核的权重才会发布。
pub fn optimize(
    candidates: &[Candidate],
    selection: Selection<'_>,
    objective: OptimizationObjective<'_>,
    constraints: &Constraints,
) -> Result<Allocation, PortfolioError> {
    optimize_targets(candidates, selection, objective, constraints, None)
}

/// 在当前估值权重的双边换手上限内求解最小 CVaR 或稳健最大收益。
/// 清仓权重计入换手。发布前按实际量化结果重新核对换手和目标值。
pub fn optimize_with_turnover(
    candidates: &[Candidate],
    selection: Selection<'_>,
    objective: OptimizationObjective<'_>,
    constraints: &Constraints,
    turnover: &TurnoverConstraint<'_>,
) -> Result<Allocation, PortfolioError> {
    if !matches!(
        objective,
        OptimizationObjective::MinimumCvar { .. }
            | OptimizationObjective::RobustMaximumReturn { .. }
    ) {
        return Err(PortfolioError::InvalidInput(
            "turnover optimization requires MinimumCvar or RobustMaximumReturn",
        ));
    }
    optimize_targets(
        candidates,
        selection,
        objective,
        constraints,
        Some(OptimizationInput::Turnover(turnover)),
    )
}

/// 在交易成本预算或双向流动性上限内求解最小 CVaR 或稳健最大收益。
/// 费用与流动性至少启用一项，可同时约束双边换手。费用以交易前权益计量。
pub fn optimize_with_trade_constraints(
    candidates: &[Candidate],
    selection: Selection<'_>,
    objective: OptimizationObjective<'_>,
    constraints: &Constraints,
    trade: &TradeConstraints<'_>,
) -> Result<Allocation, PortfolioError> {
    if !matches!(
        objective,
        OptimizationObjective::MinimumCvar { .. }
            | OptimizationObjective::RobustMaximumReturn { .. }
    ) {
        return Err(PortfolioError::InvalidInput(
            "trade optimization requires MinimumCvar or RobustMaximumReturn",
        ));
    }
    optimize_targets(
        candidates,
        selection,
        objective,
        constraints,
        Some(OptimizationInput::Trade(trade)),
    )
}

/// 在分组权重和相对基准偏离约束下求解最小 CVaR 或稳健最大收益。
/// 支持 All 和 TopK。至少启用一类暴露约束。
pub fn optimize_with_exposure_constraints(
    candidates: &[Candidate],
    selection: Selection<'_>,
    objective: OptimizationObjective<'_>,
    constraints: &Constraints,
    exposure: &ExposureConstraints<'_>,
) -> Result<Allocation, PortfolioError> {
    if exposure.group_weights.is_none() && exposure.active_weights.is_none() {
        return Err(PortfolioError::InvalidInput(
            "exposure optimization requires group or active weight constraints",
        ));
    }
    if !matches!(
        objective,
        OptimizationObjective::MinimumCvar { .. }
            | OptimizationObjective::RobustMaximumReturn { .. }
    ) {
        return Err(PortfolioError::InvalidInput(
            "exposure optimization requires MinimumCvar or RobustMaximumReturn",
        ));
    }
    optimize_targets(
        candidates,
        selection,
        objective,
        constraints,
        Some(OptimizationInput::Exposure(exposure)),
    )
}

/// 在固定名单或候选池中求解持仓权重与数量受限的目标。
/// 支持 All、TopK、最小 CVaR 和稳健最大收益。
pub fn optimize_with_holding_constraints(
    candidates: &[Candidate],
    selection: Selection<'_>,
    objective: OptimizationObjective<'_>,
    constraints: &Constraints,
    holding: &HoldingConstraints,
) -> Result<Allocation, PortfolioError> {
    if holding.min_position_weight.is_none()
        && holding.min_holdings.is_none()
        && holding.max_holdings.is_none()
    {
        return Err(PortfolioError::InvalidInput(
            "holding optimization requires a minimum weight or holding count limit",
        ));
    }
    if !matches!(
        objective,
        OptimizationObjective::MinimumCvar { .. }
            | OptimizationObjective::RobustMaximumReturn { .. }
    ) {
        return Err(PortfolioError::InvalidInput(
            "holding optimization requires MinimumCvar or RobustMaximumReturn",
        ));
    }
    if selection.holdings().is_some() {
        return Err(PortfolioError::InvalidInput(
            "optimization requires All or Top-K selection",
        ));
    }
    let (budget, min_cash_weight) = Budget::parse(constraints)?;
    let limits = holding_constraints::HoldingLimits::new(holding, min_cash_weight)?;
    let selected = select_for_optimization(candidates, selection)?;
    match objective {
        OptimizationObjective::MinimumCvar {
            instruments,
            scenario_losses,
            confidence,
        } => cvar::construct_with_holdings(
            selected,
            budget,
            instruments,
            scenario_losses,
            confidence,
            &limits,
        ),
        OptimizationObjective::RobustMaximumReturn {
            estimates,
            uncertainty_budget,
        } => robust::construct_with_holdings(
            selected,
            budget,
            estimates,
            uncertainty_budget,
            &limits,
        ),
        _ => unreachable!("holding objective checked at entry"),
    }
}

/// 在同周期的波动率或跟踪误差上限下求解最小方差组合。
pub fn optimize_minimum_variance_with_risk_limits(
    candidates: &[Candidate],
    selection: Selection<'_>,
    constraints: &Constraints,
    covariance: &RiskCovariance<'_>,
    limits: &RiskLimits<'_>,
) -> Result<Allocation, PortfolioError> {
    if limits.max_volatility.is_none() && limits.tracking_error.is_none() {
        return Err(PortfolioError::InvalidInput(
            "risk optimization requires a volatility or tracking error limit",
        ));
    }
    if selection.holdings().is_some() {
        return Err(PortfolioError::InvalidInput(
            "optimization requires All or Top-K selection",
        ));
    }
    let (budget, min_cash_weight) = Budget::parse(constraints)?;
    let selected = select_for_optimization(candidates, selection)?;
    risk_limits::construct(&selected, &budget, &min_cash_weight, covariance, limits)
}

fn select_for_optimization<'a>(
    candidates: &'a [Candidate],
    selection: Selection<'_>,
) -> Result<Vec<Selected<'a>>, PortfolioError> {
    let one = "1".parse()?;
    let mut selected = select(candidates, selection, false, &one)?;
    selected.sort_unstable_by(|left, right| left.key.cmp(&right.key));
    Ok(selected)
}

enum OptimizationInput<'a> {
    Turnover(&'a TurnoverConstraint<'a>),
    Trade(&'a TradeConstraints<'a>),
    Exposure(&'a ExposureConstraints<'a>),
}

fn optimize_targets(
    candidates: &[Candidate],
    selection: Selection<'_>,
    objective: OptimizationObjective<'_>,
    constraints: &Constraints,
    input: Option<OptimizationInput<'_>>,
) -> Result<Allocation, PortfolioError> {
    if selection.holdings().is_some() {
        return Err(PortfolioError::InvalidInput(
            "optimization requires All or Top-K selection",
        ));
    }
    let (budget, min_cash_weight) = Budget::parse(constraints)?;
    if !matches!(input, Some(OptimizationInput::Exposure(_))) {
        budget.require_minimum_cash(&min_cash_weight)?;
    }
    let selected = select_for_optimization(candidates, selection)?;
    let turnover;
    let limits;
    let exposure;
    let linear_limits = match input {
        Some(OptimizationInput::Turnover(input)) => {
            turnover = turnover::Turnover::new(&selected, input)?;
            Some(LinearOptimization::Turnover(&turnover))
        }
        Some(OptimizationInput::Trade(input)) => {
            limits = trade_constraints::TradeLimits::new(&selected, input)?;
            Some(LinearOptimization::Limits(&limits))
        }
        Some(OptimizationInput::Exposure(input)) => {
            exposure =
                exposure_constraints::ExposureLimits::new(&selected, input, min_cash_weight)?;
            Some(LinearOptimization::Exposure(&exposure))
        }
        None => None,
    };
    let (instruments, covariance) = match objective {
        OptimizationObjective::MinimumCvar {
            instruments,
            scenario_losses,
            confidence,
        } => {
            return cvar::construct(
                selected,
                budget,
                instruments,
                scenario_losses,
                confidence,
                linear_limits,
            );
        }
        OptimizationObjective::RobustMaximumReturn {
            estimates,
            uncertainty_budget,
        } => {
            return robust::construct(
                selected,
                budget,
                estimates,
                uncertainty_budget,
                linear_limits,
            );
        }
        OptimizationObjective::MinimumVariance {
            instruments,
            covariance,
        }
        | OptimizationObjective::MeanVariance {
            instruments,
            covariance,
            ..
        }
        | OptimizationObjective::MaximumSharpe {
            instruments,
            covariance,
            ..
        }
        | OptimizationObjective::MaximumDiversification {
            instruments,
            covariance,
        }
        | OptimizationObjective::BlackLitterman {
            instruments,
            covariance,
            ..
        } => (instruments, covariance),
    };
    let covariance = covariance::selected_covariance(&selected, instruments, covariance)?;
    covariance::check_positive_definite(&covariance)?;
    let linear = match objective {
        OptimizationObjective::MinimumVariance { .. } => vec!["0".parse()?; selected.len()],
        OptimizationObjective::MeanVariance {
            expected_returns,
            return_preference,
            ..
        } => {
            let preference = canonical_risk(return_preference, "return preference precision")?;
            if preference.is_negative() {
                return Err(PortfolioError::InvalidInput(
                    "return preference must be nonnegative",
                ));
            }
            selected_returns(&selected, expected_returns)?
                .iter()
                .map(|expected| only_multiply(expected, &preference))
                .collect::<Result<Vec<_>, _>>()?
        }
        OptimizationObjective::MaximumSharpe {
            expected_returns,
            risk_free_rate,
            ..
        } => {
            let risk_free_rate = canonical_risk(risk_free_rate, "risk free rate precision")?;
            let excess = selected_returns(&selected, expected_returns)?
                .iter()
                .map(|expected| only_subtract(expected, &risk_free_rate))
                .collect::<Result<Vec<_>, _>>()?;
            return quadratic::maximum_sharpe(selected, budget, &covariance, &excess);
        }
        OptimizationObjective::MaximumDiversification { .. } => {
            return quadratic::maximum_diversification(selected, budget, &covariance);
        }
        OptimizationObjective::BlackLitterman {
            prior_returns,
            tau,
            views,
            return_preference,
            ..
        } => {
            let prior_returns = selected_returns(&selected, prior_returns)?;
            let (predictive_covariance, posterior_linear) = black_litterman::posterior_objective(
                &selected,
                &covariance,
                &prior_returns,
                tau,
                views,
                return_preference,
            )?;
            return quadratic::construct(
                selected,
                budget,
                &predictive_covariance,
                &posterior_linear,
            );
        }
        OptimizationObjective::MinimumCvar { .. }
        | OptimizationObjective::RobustMaximumReturn { .. } => {
            unreachable!("handled before covariance")
        }
    };
    quadratic::construct(selected, budget, &covariance, &linear)
}

fn selected_returns(
    selected: &[Selected<'_>],
    expected_returns: &[(OnlyInstrumentId, OnlyDecimal)],
) -> Result<Vec<OnlyDecimal>, PortfolioError> {
    let wrong_axis =
        PortfolioError::InvalidInput("expected return instruments must match selected instruments");
    if expected_returns.len() != selected.len() {
        return Err(wrong_axis);
    }
    let mut by_id = BTreeMap::new();
    for (instrument, expected) in expected_returns {
        let expected = canonical_risk(expected, "expected return precision")?;
        if by_id.insert(instrument.to_string(), expected).is_some() {
            return Err(PortfolioError::InvalidInput(
                "duplicate expected return instrument",
            ));
        }
    }
    selected
        .iter()
        .map(|candidate| {
            by_id
                .remove(&candidate.key)
                .ok_or_else(|| wrong_axis.clone())
        })
        .collect()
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
                AllocationRule::InverseVolatility
                    | AllocationRule::RiskParity
                    | AllocationRule::HierarchicalRiskParity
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

fn numeric(message: &str) -> PortfolioError {
    PortfolioError::Numeric(OnlyDomainError::Validation(message.into()))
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

#[cfg(test)]
#[path = "tests/minimum_variance.rs"]
mod minimum_variance_tests;

#[cfg(test)]
#[path = "tests/mean_variance.rs"]
mod mean_variance_tests;

#[cfg(test)]
#[path = "tests/maximum_sharpe.rs"]
mod maximum_sharpe_tests;

#[cfg(test)]
#[path = "tests/maximum_diversification.rs"]
mod maximum_diversification_tests;

#[cfg(test)]
#[path = "tests/black_litterman.rs"]
mod black_litterman_tests;

#[cfg(test)]
#[path = "tests/cvar_optimization.rs"]
mod cvar_optimization_tests;

#[cfg(test)]
#[path = "tests/robust_optimization.rs"]
mod robust_optimization_tests;

#[cfg(test)]
#[path = "tests/turnover_optimization.rs"]
mod turnover_optimization_tests;

#[cfg(test)]
#[path = "tests/trade_optimization.rs"]
mod trade_optimization_tests;

#[cfg(test)]
#[path = "tests/exposure_optimization.rs"]
mod exposure_optimization_tests;

#[cfg(test)]
#[path = "tests/holding_optimization.rs"]
mod holding_optimization_tests;

#[cfg(test)]
#[path = "tests/risk_optimization.rs"]
mod risk_optimization_tests;
