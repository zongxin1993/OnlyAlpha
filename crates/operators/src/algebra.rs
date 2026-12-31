//! Decimal common algebra for native operators. No I/O, registration,
//! identity or Python boundary. Factor kernels use precision 28 HALF_EVEN and
//! q12 outputs. The rational power certifier exposes unquantized bounds.
//! Every factor kernel zero is canonical positive zero, including
//! signed-zero input spellings and negative results rounded to zero. This API
//! does not preserve Python Decimal signed-zero representations.
//! Cross-section columns describe one already bound event-time plane in canonical
//! instrument order; the caller owns cohort membership and instrument identity.
#[path = "conditional_beta.rs"]
mod conditional_beta;
#[path = "pow.rs"]
mod power;
#[path = "regression_residual3.rs"]
mod regression_residual3;

pub use bigdecimal::BigDecimal as Decimal;
use bigdecimal::{RoundingMode, ToPrimitive, Zero};
use num_bigint::{BigInt, Sign};
pub use power::certify_positive_rational_power;
use std::num::{NonZeroU64, NonZeroUsize};

#[path = "builtin/mod.rs"]
mod builtin;
#[path = "incremental/mod.rs"]
mod incremental;
use builtin::delay::DelayHistory;
use builtin::square_root::evaluate as sqrt;
use incremental::{Incremental, Update as IncrementalUpdate};

const PRECISION: u64 = 28;
const MAX_RECURRENCE_SCALE: i64 = 96;
/// Deterministic resource admission limits, independent of numeric semantics.
pub const MAX_INPUT_DIGITS: u64 = 256;
pub const MAX_INPUT_SCALE: i64 = 1024;
// Internal edges can hold products, ratios and translated values beyond the
// external input scale. Their larger scale still has a deterministic bound.
pub const MAX_COMPOSITION_SCALE: i64 =
    4 * (MAX_INPUT_SCALE + MAX_INPUT_DIGITS as i64 + PRECISION as i64);
pub const MAX_WINDOW: usize = 100_000;
pub const MAX_CELLS: usize = 1_000_000;
pub const MAX_WINDOW_WORK: usize = 50_000_000;
type Cell = Option<Decimal>;
pub type Columns = Vec<Vec<Cell>>;
pub type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidParameters,
    InvalidInputs,
    BudgetExceeded,
    NumericFailure,
    CrossSectionRequired,
    Interrupted,
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for Error {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operator {
    Add,
    Subtract,
    Multiply,
    Divide,
    Abs,
    Sign,
    Log,
    Delay,
    Delta,
    RollingMean,
    RollingSum,
    RollingStd,
    RollingVar,
    RollingMin,
    RollingMax,
    RollingCovariance,
    RollingCorrelation,
    TSRank,
    Scale,
    DecayLinear,
    Where,
    RollingSlope,
    RollingRSquared,
    RollingResidual,
    RollingQuantile,
    RollingArgMax,
    RollingArgMin,
    EMA,
    RMA,
    CumSum,
    CrossSectionPercentile,
    CrossSectionRank,
    CrossSectionZScore,
    CrossSectionDemean,
    CrossSectionCorrelation,
    CrossSectionScale,
    GroupDemean,
    RollingProduct,
    SMA,
    Pow,
    RegressionResidual3,
    ConditionalBeta,
    CumProductIf,
    ExactRollingMean,
    ExponentialFilter,
    LaggedPercentChange,
    SignedAccumulation,
    RequireValid,
    Coalesce,
    QuantizeQ12,
    ExactRollingStd,
    ExactLinearMean,
    ExactRollingSum,
    PartialRollingSum,
    ContiguousLag,
    AdaptiveFilter,
    GaussianWeightedMean,
    WilderFilter,
    HilbertPhaseDelta,
    SinPi,
    SquareRoot,
    RollingMinAge,
    RollingMaxAge,
    SecondOrderFilter,
}
// Identity, arity, parameter and shape contract: see `crate::registry`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Parameters {
    pub period: Option<NonZeroUsize>,
    pub weight: Option<NonZeroUsize>,
    pub factor: Option<Decimal>,
    pub quantile: Option<Decimal>,
    pub lower_is_better: bool,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Kernel {
    operator: Operator,
    parameters: Parameters,
    intermediate: bool,
}

/// 连续向量页保存算子原始状态，页边界不会引入额外舍入或重新预热。
#[derive(Clone)]
pub struct VectorKernelPages {
    kernel: Kernel,
    state: PageState,
}

#[derive(Clone)]
enum PageState {
    Incremental(Box<Incremental>),
    Sum(RecurrenceState),
    Delay(DelayHistory),
}

impl VectorKernelPages {
    /// 使用已有可增量状态，按页校验预算并保留完整滚动窗口。
    pub fn new(kernel: Kernel) -> Result<Self> {
        let state = match kernel.operator() {
            Operator::ExactRollingMean
            | Operator::ExactRollingStd
            | Operator::ExponentialFilter
            | Operator::WilderFilter
            | Operator::SignedAccumulation => PageState::Incremental(Box::new(
                Incremental::new(&kernel)?.ok_or(Error::InvalidParameters)?,
            )),
            Operator::CumSum => {
                PageState::Sum(RecurrenceState::new(&kernel).ok_or(Error::InvalidParameters)?)
            }
            Operator::Delay => PageState::Delay(DelayHistory::new(
                kernel
                    .parameters()
                    .period
                    .ok_or(Error::InvalidParameters)?
                    .get(),
            )),
            _ => return Err(Error::InvalidParameters),
        };
        Ok(Self { kernel, state })
    }

    /// 单页按普通向量的输入、工作量及精度规则求值。失败时仍停留在上一页末尾。
    pub fn evaluate(&mut self, columns: &[Vec<Cell>]) -> Result<Vec<Cell>> {
        let n = self.kernel.validate_columns(columns)?;
        if n == 0 {
            return Ok(Vec::new());
        }
        if self.kernel.vector_work(n) > MAX_WINDOW_WORK {
            return Err(Error::BudgetExceeded);
        }
        let mut next = self.state.clone();
        let values = match &mut next {
            PageState::Incremental(state) => {
                self.kernel
                    .incremental_values(columns, n, state, || Ok(()))?
            }
            PageState::Sum(state) => columns[0]
                .iter()
                .map(|cell| state.step(&self.kernel, cell, None))
                .collect::<Result<_>>()?,
            PageState::Delay(state) => columns[0]
                .iter()
                .map(|cell| {
                    let prior = builtin::delay::evaluate(&state.value(), self.kernel.intermediate)?;
                    state.push(cell.clone());
                    Ok(prior)
                })
                .collect::<Result<_>>()?,
        };
        self.state = next;
        Ok(values)
    }
}

impl Kernel {
    pub fn new(operator: Operator, parameters: Parameters) -> Result<Self> {
        Ok(Self {
            operator,
            parameters: Self::validated_parameters(operator, parameters)?,
            intermediate: false,
        })
    }

    fn validated_parameters(operator: Operator, mut parameters: Parameters) -> Result<Parameters> {
        let gaussian = operator == Operator::GaussianWeightedMean;
        let optional_factor = operator == Operator::Scale;
        if operator.needs_period() != parameters.period.is_some()
            || (operator == Operator::SMA) != parameters.weight.is_some()
            || parameters
                .period
                .is_some_and(|p| p.get() < operator.minimum_period())
            || parameters.weight > parameters.period
            || (operator == Operator::RollingQuantile || gaussian) != parameters.quantile.is_some()
            || (!optional_factor && !gaussian && parameters.factor.is_some())
            || (gaussian
                && parameters
                    .factor
                    .as_ref()
                    .is_none_or(|sigma| *sigma <= 0 || *sigma > 100))
            || (operator != Operator::CrossSectionPercentile && parameters.lower_is_better)
        {
            return Err(Error::InvalidParameters);
        }
        if parameters.period.is_some_and(|p| p.get() > MAX_WINDOW) {
            return Err(Error::BudgetExceeded);
        }
        if optional_factor {
            parameters.factor.get_or_insert_with(|| Decimal::from(1));
        }
        if let Some(f) = &parameters.factor {
            validate_input(f)?;
        }
        if let Some(quantile) = &parameters.quantile {
            validate_input(quantile)?;
            if quantile < &Decimal::from(0) || quantile > &Decimal::from(1) {
                return Err(Error::InvalidParameters);
            }
        }
        Ok(parameters)
    }

    /// Bind an internal edge of an indicator DAG. The caller must quantize the
    /// indicator's own outputs. Standalone kernels use `new` and return q12.
    pub fn for_composition(operator: Operator, parameters: Parameters) -> Result<Self> {
        Self::check_composition_operator(operator)?;
        let mut kernel = Self::new(operator, parameters)?;
        kernel.intermediate = true;
        Ok(kernel)
    }

    /// Checks a composition call's operator and exact parameters without constructing a kernel.
    pub fn validate_composition(operator: Operator, parameters: Parameters) -> Result<()> {
        Self::check_composition_operator(operator)?;
        Self::validated_parameters(operator, parameters).map(drop)
    }

    fn check_composition_operator(operator: Operator) -> Result<()> {
        if !Incremental::supports(operator)
            && !matches!(
                operator,
                Operator::Add
                    | Operator::Subtract
                    | Operator::Multiply
                    | Operator::Divide
                    | Operator::Abs
                    | Operator::Scale
                    | Operator::Where
                    | Operator::RequireValid
                    | Operator::Coalesce
                    | Operator::QuantizeQ12
                    | Operator::Delay
                    | Operator::RollingMin
                    | Operator::RollingMax
                    | Operator::CumSum
                    | Operator::SinPi
                    | Operator::SquareRoot
                    | Operator::RollingMinAge
                    | Operator::RollingMaxAge
            )
        {
            return Err(Error::InvalidParameters);
        }
        Ok(())
    }

    fn format_cell(&self, cell: Cell) -> Result<Cell> {
        if !self.intermediate {
            return quantize_output(cell);
        }
        if self.is_composition_extremum() || self.operator == Operator::Coalesce {
            // A selection returns a validated input, preserving its encoding.
            return Ok(cell);
        }
        cell.map(|value| {
            let value = round(value).normalized();
            self.validate_cell(&value)?;
            Ok(value)
        })
        .transpose()
    }

    fn validate_cell(&self, value: &Decimal) -> Result<()> {
        let limit = if self.intermediate {
            MAX_COMPOSITION_SCALE
        } else {
            MAX_INPUT_SCALE
        };
        validate_decimal(value, limit)
    }

    pub fn operator(&self) -> Operator {
        self.operator
    }
    pub fn parameters(&self) -> &Parameters {
        &self.parameters
    }
    pub fn history_limit(&self) -> usize {
        if self.operator == Operator::PartialRollingSum {
            return self.parameters.period.expect("validated period").get();
        }
        self.operator
            .spec()
            .minimum_observations(self.parameters.period)
            .expect("validated period parameter")
    }

    pub fn state_cells(&self) -> usize {
        if self.uses_extrema_window() {
            // Original values, candidate values/slots, period, next slot and
            // checkpoint headers. Allocation capacity is not a logical slot.
            return self.history_limit().saturating_mul(3).saturating_add(4);
        }
        let cells = match self.operator {
            Operator::HilbertPhaseDelta => incremental::PHASE_STATE_CELLS,
            Operator::SecondOrderFilter => 2,
            Operator::GaussianWeightedMean => 2 * self.history_limit(),
            Operator::ExactRollingMean
            | Operator::ExactRollingStd
            | Operator::ExactLinearMean
            | Operator::ExactRollingSum
            | Operator::PartialRollingSum
            | Operator::ExponentialFilter
            | Operator::WilderFilter => self.history_limit() + 4,
            _ => self
                .history_limit()
                .saturating_mul(self.operator.input_count()),
        };
        cells + 2 * usize::from(Incremental::supports(self.operator))
    }

    pub fn setup_work(&self) -> usize {
        if self.operator == Operator::GaussianWeightedMean {
            // Per weight: at most 40 series terms, 16 reductions and 16
            // squarings, plus evaluating the exponent and normalizing the weight.
            return 80 * self.history_limit();
        }
        0
    }

    /// Upper bound for one event, including dropping a full window on a gap.
    pub fn work_per_row(&self) -> usize {
        if self.uses_extrema_window() {
            // Tail comparisons and drops, eviction or gap reset, and moving
            // the values/slots of either queue if it grows.
            return self.history_limit().saturating_mul(6).saturating_add(12);
        }
        match self.operator {
            Operator::HilbertPhaseDelta => return 384,
            Operator::SinPi => return 256,
            Operator::SquareRoot => return 32,
            Operator::SecondOrderFilter => return 7,
            _ => {}
        }
        if Incremental::supports(self.operator) {
            return self.operator.input_count() + self.window_work();
        }
        self.history_limit() * self.operator.input_count()
    }

    pub fn vector_work(&self, rows: usize) -> usize {
        if self.uses_extrema_window() {
            // Each value and candidate is inserted once and evicted once.
            // Successful tail comparisons remove a candidate. Each row can
            // add one failed comparison, and geometric growth is amortized.
            return rows.saturating_mul(16);
        }
        if self.is_composition_delay() {
            return builtin::delay::vector_work(rows);
        }
        if self.operator == Operator::GaussianWeightedMean {
            let period = self.history_limit();
            return rows
                .saturating_mul(4)
                .saturating_add(rows.saturating_sub(period - 1).saturating_mul(period))
                .saturating_add(if rows == 0 { 0 } else { self.setup_work() });
        }
        if Incremental::supports(self.operator)
            && !matches!(
                self.operator,
                Operator::HilbertPhaseDelta | Operator::SecondOrderFilter
            )
        {
            // Each input can add at most one retained value. Evictions, capacity
            // growth and gap resets are therefore linear in the total row count.
            let queue_work = if self.window_work() == 0 { 0 } else { 3 };
            return rows.saturating_mul(self.operator.input_count() + queue_work);
        }
        rows.saturating_mul(self.work_per_row())
    }

    fn is_composition_delay(&self) -> bool {
        self.intermediate && self.operator == Operator::Delay
    }

    fn is_composition_extremum(&self) -> bool {
        self.intermediate && matches!(self.operator, Operator::RollingMin | Operator::RollingMax)
    }

    fn uses_extrema_window(&self) -> bool {
        self.is_composition_extremum()
            || matches!(
                self.operator,
                Operator::RollingMinAge | Operator::RollingMaxAge
            )
    }

    fn window_work(&self) -> usize {
        match self.operator {
            Operator::ExactRollingMean
            | Operator::ExactRollingStd
            | Operator::ExactLinearMean
            | Operator::ExactRollingSum
            | Operator::PartialRollingSum
            | Operator::ContiguousLag
            | Operator::LaggedPercentChange
            | Operator::ExponentialFilter
            | Operator::WilderFilter
            | Operator::GaussianWeightedMean => self.history_limit(),
            _ => 0,
        }
    }
    pub(crate) fn validate_columns(&self, columns: &[Vec<Cell>]) -> Result<usize> {
        if columns.len() != self.operator.input_count() {
            return Err(Error::InvalidInputs);
        }
        let n = columns[0].len();
        if n.saturating_mul(columns.len()) > MAX_CELLS {
            return Err(Error::BudgetExceeded);
        }
        if columns.iter().any(|c| c.len() != n) {
            return Err(Error::InvalidInputs);
        }
        for value in columns.iter().flatten().flatten() {
            self.validate_cell(value)?;
        }
        Ok(n)
    }
    pub fn evaluate(&self, columns: &[Vec<Cell>]) -> Result<Vec<Cell>> {
        self.evaluate_controlled(columns, || Ok(()))
    }
    /// The caller supplies explicit cancellation/deadline observations. The pure
    /// kernel reads no clock or environment and commits no partial result.
    pub fn evaluate_controlled(
        &self,
        columns: &[Vec<Cell>],
        mut check: impl FnMut() -> Result<()>,
    ) -> Result<Vec<Cell>> {
        check()?;
        let n = self.validate_columns(columns)?;
        if self.operator.is_cross_section() {
            return self.cross_section(columns);
        }
        if Incremental::supports(self.operator) || self.uses_extrema_window() {
            if self.vector_work(n) > MAX_WINDOW_WORK {
                return Err(Error::BudgetExceeded);
            }
            if n == 0 {
                return Ok(Vec::new());
            }
            let mut state = Incremental::new(self)?.expect("incremental operator");
            return self.incremental_values(columns, n, &mut state, check);
        }
        if let Some(mut recurrence) = RecurrenceState::new(self) {
            let mut out = Vec::with_capacity(n);
            for (i, cell) in columns[0].iter().enumerate() {
                check()?;
                out.push(recurrence.step(self, cell, columns.get(1).map(|c| &c[i]))?);
            }
            return Ok(out);
        }
        if self.vector_work(n) > MAX_WINDOW_WORK {
            return Err(Error::BudgetExceeded);
        }
        (0..n)
            .map(|i| {
                check()?;
                self.at(columns, i)
            })
            .collect()
    }
    fn incremental_values(
        &self,
        columns: &[Vec<Cell>],
        n: usize,
        state: &mut Incremental,
        mut check: impl FnMut() -> Result<()>,
    ) -> Result<Vec<Cell>> {
        let mut output = Vec::with_capacity(n);
        let mut row = Vec::with_capacity(columns.len());
        for index in 0..n {
            check()?;
            row.extend(columns.iter().map(|column| &column[index]));
            let (value, update) = state.prepare(&row)?;
            let value = self.format_cell(value)?;
            state.commit(update);
            output.push(value);
            row.clear();
        }
        Ok(output)
    }
    fn at(&self, c: &[Vec<Cell>], i: usize) -> Result<Cell> {
        use Operator::*;
        let op = self.operator;
        let v = &c[0][i];
        match op {
            RequireValid => return self.format_cell(builtin::require_valid::evaluate(v, &c[1][i])),
            Coalesce => return self.format_cell(builtin::coalesce::evaluate(v, &c[1][i])),
            QuantizeQ12 => return builtin::quantize_q12::evaluate(v),
            Where => {
                return self.format_cell(builtin::where_value::evaluate(v, &c[1][i], &c[2][i]));
            }
            Add | Subtract | Multiply | Divide | Pow => {
                let (Some(a), Some(b)) = (v.as_ref(), c[1][i].as_ref()) else {
                    return Ok(None);
                };
                let value = match op {
                    Add => Some(builtin::add::evaluate(a, b)),
                    Subtract => Some(builtin::subtract::evaluate(a, b)),
                    Multiply => Some(builtin::multiply::evaluate(a, b)),
                    Divide => builtin::divide::evaluate(a, b)?,
                    Pow => return power::power(a, b),
                    _ => unreachable!(),
                };
                return self.format_cell(value);
            }
            Abs | Sign | Log | Scale | SinPi | SquareRoot => {
                let Some(value) = v else {
                    return Ok(None);
                };
                let result = match op {
                    Abs => builtin::abs::evaluate(value),
                    Sign => return builtin::sign::evaluate(value),
                    Log => return builtin::log::evaluate(value),
                    SinPi => builtin::sin_pi::evaluate(value)?,
                    SquareRoot => sqrt(value)?,
                    Scale => builtin::scale::evaluate(
                        value,
                        self.parameters
                            .factor
                            .as_ref()
                            .expect("validated scale factor"),
                    ),
                    _ => unreachable!(),
                };
                return self.format_cell(Some(result));
            }
            _ => {}
        }
        let p = self.parameters.period.expect("validated period").get();
        if matches!(op, Delay | Delta) {
            let Some(index) = i.checked_sub(p) else {
                return Ok(None);
            };
            return match op {
                Delay => builtin::delay::evaluate(&c[0][index], self.intermediate),
                Delta => builtin::delta::evaluate(v, &c[0][index]),
                _ => unreachable!(),
            };
        }
        if i + 1 < p {
            return Ok(None);
        }
        let start = i + 1 - p;
        match op {
            RegressionResidual3 => return regression_residual3::regression_residual3(c, start..=i),
            ConditionalBeta => return conditional_beta::conditional_beta(c, start..=i),
            _ => {}
        }
        if c.iter()
            .any(|col| col[start..=i].iter().any(Option::is_none))
        {
            return Ok(None);
        }
        if op == RollingCorrelation {
            return builtin::rolling_correlation::evaluate(&c[0][start..=i], &c[1][start..=i]);
        }
        let x: Vec<_> = c[0][start..=i]
            .iter()
            .map(|v| v.as_ref().expect("complete window"))
            .collect();
        let result = match op {
            RollingSum => builtin::rolling_sum::evaluate(&x),
            RollingProduct => builtin::rolling_product::evaluate(&x)?,
            RollingMean => builtin::rolling_mean::evaluate(&x)?,
            RollingMin => builtin::rolling_min::evaluate(&x),
            RollingMax => builtin::rolling_max::evaluate(&x),
            RollingArgMax => builtin::rolling_arg_max::evaluate(&x),
            RollingArgMin => builtin::rolling_arg_min::evaluate(&x),
            RollingQuantile => builtin::rolling_quantile::evaluate(
                x,
                self.parameters
                    .quantile
                    .as_ref()
                    .expect("validated quantile"),
            )?,
            RollingRSquared => return builtin::rolling_r_squared::evaluate(&x),
            RollingResidual => return builtin::rolling_residual::evaluate(&x),
            RollingVar => builtin::rolling_var::evaluate(&x)?,
            RollingStd => builtin::rolling_std::evaluate(&x)?,
            TSRank => builtin::ts_rank::evaluate(&x)?,
            DecayLinear => builtin::decay_linear::evaluate(&x)?,
            RollingSlope => return builtin::rolling_slope::evaluate(&x),
            RollingCovariance => {
                let y: Vec<_> = c[1][start..=i]
                    .iter()
                    .map(|v| v.as_ref().expect("complete window"))
                    .collect();
                builtin::rolling_covariance::evaluate(&x, &y)?
            }
            _ => return Err(Error::InvalidInputs),
        };
        q(result).map(Some)
    }
    pub(crate) fn cross_section(&self, columns: &[Vec<Cell>]) -> Result<Vec<Cell>> {
        use Operator::*;
        let values = &columns[0];
        match self.operator {
            CrossSectionCorrelation => {
                builtin::cross_section_correlation::evaluate(values, &columns[1])
            }
            GroupDemean => builtin::group_demean::evaluate(values, &columns[1]),
            CrossSectionScale => builtin::cross_section_scale::evaluate(values),
            CrossSectionRank => builtin::cross_section_rank::evaluate(values),
            CrossSectionPercentile => {
                builtin::cross_section_percentile::evaluate(values, self.parameters.lower_is_better)
            }
            CrossSectionDemean => builtin::cross_section_demean::evaluate(values),
            CrossSectionZScore => builtin::cross_section_z_score::evaluate(values),
            _ => Err(Error::InvalidInputs),
        }
    }
}

/// One cohort-wide Pearson correlation, broadcast to every instrument that
/// contributes a complete pair. Instruments missing either side stay missing,
/// matching the null propagation of every other cross-section kernel. Fewer
/// than two complete pairs, or a zero-variance side, yields no output at all
/// rather than a misleading `0`.
fn pearson(xs: &[Cell], ys: &[Cell]) -> Result<Cell> {
    let pairs = xs
        .iter()
        .zip(ys)
        .filter_map(|(x, y)| x.as_ref().zip(y.as_ref()));
    let Some((origin_x, origin_y)) = pairs.clone().next() else {
        return Ok(None);
    };
    // Translation preserves Pearson correlation and keeps small spreads visible at precision 28.
    let offsets = pairs.map(|(x, y)| (sub(x, origin_x), sub(y, origin_y)));
    let (mut sum_x, mut sum_y) = (Decimal::zero(), Decimal::zero());
    let mut count = 0u64;
    for (x, y) in offsets.clone() {
        sum_x = add(&sum_x, &x);
        sum_y = add(&sum_y, &y);
        count += 1;
    }
    if count < 2 {
        return Ok(None);
    }
    let count = Decimal::from(count);
    let mean_x = div(&sum_x, &count)?;
    let mean_y = div(&sum_y, &count)?;
    let (mut xx, mut yy, mut xy) = (Decimal::zero(), Decimal::zero(), Decimal::zero());
    for (x, y) in offsets {
        let dx = sub(&x, &mean_x);
        let dy = sub(&y, &mean_y);
        xx = add(&xx, &mul(&dx, &dx));
        yy = add(&yy, &mul(&dy, &dy));
        xy = add(&xy, &mul(&dx, &dy));
    }
    if xx.is_zero() || yy.is_zero() {
        return Ok(None);
    }
    q(div(&xy, &sqrt(&mul(&xx, &yy))?)?).map(Some)
}

#[derive(Clone, Debug)]
enum RecurrenceState {
    WeightedMean {
        denominator: usize,
        weight: usize,
        prior: Option<Decimal>,
    },
    CumProductIf {
        prior: Option<Decimal>,
    },
    Rma {
        period: usize,
        seed: Vec<Decimal>,
        prior: Option<Decimal>,
    },
    CumSum {
        total: Option<Decimal>,
    },
}

impl RecurrenceState {
    fn new(kernel: &Kernel) -> Option<Self> {
        match kernel.operator {
            Operator::EMA | Operator::SMA => {
                let period = kernel.parameters.period.expect("validated period").get();
                let (denominator, weight) = match kernel.parameters.weight {
                    Some(weight) => builtin::sma::weights(period, weight.get()),
                    None => builtin::ema::weights(period),
                };
                Some(Self::WeightedMean {
                    denominator,
                    weight,
                    prior: None,
                })
            }
            Operator::CumProductIf => Some(Self::CumProductIf { prior: None }),
            Operator::RMA => Some(Self::Rma {
                period: kernel.parameters.period.expect("validated period").get(),
                seed: Vec::new(),
                prior: None,
            }),
            Operator::CumSum => Some(Self::CumSum { total: None }),
            _ => None,
        }
    }

    fn step(&mut self, kernel: &Kernel, value: &Cell, condition: Option<&Cell>) -> Result<Cell> {
        let Some(x) = value.as_ref() else {
            return Ok(None);
        };
        match self {
            Self::CumProductIf { prior } => builtin::cum_product_if::step(prior, x, condition),
            Self::WeightedMean {
                denominator,
                weight,
                prior,
            } => builtin::weighted_recursive_mean(denominator, weight, prior, x),
            Self::Rma {
                period,
                seed,
                prior,
            } => builtin::rma::step(period, seed, prior, x),
            Self::CumSum { total } => builtin::cum_sum::step(kernel, total, x),
        }
    }

    fn to_columns(&self) -> Columns {
        match self {
            Self::CumProductIf { prior } => vec![prior.iter().cloned().map(Some).collect(), vec![]],
            Self::WeightedMean { prior, .. } | Self::CumSum { total: prior } => match prior {
                None => vec![Vec::new()],
                Some(v) => vec![vec![Some(v.clone())]],
            },
            Self::Rma { seed, prior, .. } => {
                if let Some(v) = prior {
                    vec![vec![Some(Decimal::from(1)), Some(v.clone())]]
                } else if seed.is_empty() {
                    vec![Vec::new()]
                } else {
                    let mut col = Vec::with_capacity(seed.len() + 1);
                    col.push(Some(Decimal::from(0)));
                    col.extend(seed.iter().cloned().map(Some));
                    vec![col]
                }
            }
        }
    }

    fn from_columns(kernel: &Kernel, candidate: &Columns) -> Result<Self> {
        if candidate.len() != kernel.operator.input_count()
            || candidate
                .get(1)
                .is_some_and(|conditions| !conditions.is_empty())
        {
            return Err(Error::InvalidInputs);
        }
        let col = &candidate[0];
        if col.len() > MAX_CELLS {
            return Err(Error::BudgetExceeded);
        }
        for cell in col.iter().flatten() {
            kernel.validate_cell(cell)?;
        }
        match kernel.operator {
            Operator::EMA | Operator::SMA | Operator::CumProductIf | Operator::CumSum => {
                let restored = match col.as_slice() {
                    [] => None,
                    [Some(v)] => {
                        if kernel.operator == Operator::CumProductIf {
                            product_output(v)?;
                        } else if kernel.intermediate {
                            if v.digits() > PRECISION {
                                return Err(Error::InvalidInputs);
                            }
                        } else {
                            validate_recurrence_prior(v)?;
                        }
                        Some(v.clone())
                    }
                    _ => return Err(Error::InvalidInputs),
                };
                let mut state = Self::new(kernel).expect("recursive operator");
                match &mut state {
                    Self::WeightedMean { prior, .. } | Self::CumProductIf { prior } => {
                        *prior = restored
                    }
                    Self::CumSum { total } => *total = restored,
                    Self::Rma { .. } => unreachable!(),
                }
                Ok(state)
            }
            Operator::RMA => {
                let period = kernel.parameters.period.expect("validated period").get();
                match col.as_slice() {
                    [] => Ok(Self::Rma {
                        period,
                        seed: Vec::new(),
                        prior: None,
                    }),
                    [Some(tag), rest @ ..]
                        if tag == &Decimal::from(0) && !rest.is_empty() && rest.len() < period =>
                    {
                        let mut seed = Vec::with_capacity(rest.len());
                        for cell in rest {
                            let Some(v) = cell else {
                                return Err(Error::InvalidInputs);
                            };
                            if v.digits() > PRECISION {
                                return Err(Error::InvalidInputs);
                            }
                            seed.push(v.clone());
                        }
                        Ok(Self::Rma {
                            period,
                            seed,
                            prior: None,
                        })
                    }
                    [Some(tag), Some(v)] if tag == &Decimal::from(1) => {
                        validate_recurrence_prior(v)?;
                        Ok(Self::Rma {
                            period,
                            seed: Vec::new(),
                            prior: Some(v.clone()),
                        })
                    }
                    _ => Err(Error::InvalidInputs),
                }
            }
            _ => Err(Error::InvalidInputs),
        }
    }

    fn validate_step_count(&self, step_count: u64) -> Result<()> {
        match self {
            Self::WeightedMean { prior, .. }
            | Self::CumProductIf { prior }
            | Self::CumSum { total: prior } => {
                if prior.is_some() && step_count == 0 {
                    Err(Error::InvalidInputs)
                } else {
                    Ok(())
                }
            }
            Self::Rma {
                period,
                seed,
                prior,
            } => {
                if prior.is_some() {
                    if step_count < *period as u64 {
                        return Err(Error::InvalidInputs);
                    }
                } else if seed.len() as u64 > step_count {
                    return Err(Error::InvalidInputs);
                }
                Ok(())
            }
        }
    }
}

/// Candidate updates and restores are committed only after complete validation
/// and numerical evaluation. Checkpoint transport/schema/identity is caller-owned.
#[derive(Clone, Debug)]
pub struct Stream {
    kernel: Kernel,
    columns: Columns,
    delay: Option<DelayHistory>,
    recurrence: Option<RecurrenceState>,
    incremental: Option<Incremental>,
    incremental_steps: u64,
}

enum StreamUpdate {
    Legacy(Box<Stream>),
    Delay(Cell),
    Incremental(IncrementalUpdate, u64),
}

/// A proposed step holds an exclusive borrow until the caller commits or drops it.
#[must_use]
pub struct PreparedStep<'a> {
    stream: &'a mut Stream,
    output: Cell,
    update: StreamUpdate,
}

impl PreparedStep<'_> {
    pub fn output(&self) -> &Cell {
        &self.output
    }

    pub fn commit(self) -> Cell {
        match self.update {
            StreamUpdate::Legacy(candidate) => *self.stream = *candidate,
            StreamUpdate::Delay(cell) => self
                .stream
                .delay
                .as_mut()
                .expect("prepared delay step")
                .push(cell),
            StreamUpdate::Incremental(update, steps) => {
                self.stream
                    .incremental
                    .as_mut()
                    .expect("prepared incremental step")
                    .commit(update);
                self.stream.incremental_steps = steps;
            }
        }
        self.output
    }
}

impl Stream {
    pub fn new(kernel: Kernel) -> Result<Self> {
        if kernel.operator.is_cross_section() {
            return Err(Error::CrossSectionRequired);
        }
        let recurrence = RecurrenceState::new(&kernel);
        let incremental = Incremental::new(&kernel)?;
        let delay = kernel
            .is_composition_delay()
            .then(|| DelayHistory::new(kernel.parameters.period.expect("validated lag").get()));
        let columns = vec![Vec::new(); kernel.operator.input_count()];
        Ok(Self {
            kernel,
            columns,
            delay,
            recurrence,
            incremental,
            incremental_steps: 0,
        })
    }
    pub fn checkpoint(&self) -> Columns {
        if let Some(state) = &self.incremental {
            let mut columns = state.checkpoint(self.kernel.operator.input_count());
            let count = Decimal::from(columns[0].len() as u64);
            columns[0].splice(
                0..0,
                [Some(Decimal::from(self.incremental_steps)), Some(count)],
            );
            columns
        } else if let Some(recurrence) = &self.recurrence {
            recurrence.to_columns()
        } else if let Some(delay) = &self.delay {
            vec![delay.checkpoint()]
        } else {
            self.columns.clone()
        }
    }
    /// Reads a checkpoint's embedded position without loading its retained
    /// values. Some state formats do not carry a step count.
    pub fn checkpoint_step_count(&self, columns: &[Vec<Cell>]) -> Result<Option<u64>> {
        if self.incremental.is_none() {
            return Ok(None);
        }
        let header = columns.first().ok_or(Error::InvalidInputs)?;
        let [Some(steps), Some(count), values @ ..] = header.as_slice() else {
            return Err(Error::InvalidInputs);
        };
        validate_input(steps)?;
        validate_input(count)?;
        let step_count = steps.to_u64().ok_or(Error::InvalidInputs)?;
        let window_len = values.len() as u64;
        if *steps != step_count || *count != window_len {
            return Err(Error::InvalidInputs);
        }
        if self.kernel.uses_extrema_window()
            && (values.len() > self.kernel.history_limit() || window_len > step_count)
        {
            return Err(Error::InvalidInputs);
        }
        Ok(Some(step_count))
    }

    pub fn restore(&mut self, mut candidate: Columns) -> Result<()> {
        if let Some(step_count) = self.checkpoint_step_count(&candidate)? {
            candidate[0].drain(..2);
            let restored = Incremental::restore(&self.kernel, candidate)?;
            restored.validate_step_count(step_count)?;
            self.incremental = Some(restored);
            self.incremental_steps = step_count;
            return Ok(());
        }
        if self.recurrence.is_some() {
            let restored = RecurrenceState::from_columns(&self.kernel, &candidate)?;
            self.recurrence = Some(restored);
            return Ok(());
        }
        let n = self.kernel.validate_columns(&candidate)?;
        if n > self.kernel.history_limit() {
            return Err(Error::InvalidInputs);
        }
        if n > 0 {
            self.kernel.at(&candidate, n - 1)?;
        }
        if let Some(delay) = &mut self.delay {
            delay.restore(candidate.pop().expect("validated delay column"));
        } else {
            self.columns = candidate;
        }
        Ok(())
    }
    pub fn validate_step_count(&self, step_count: u64) -> Result<()> {
        if self.incremental.is_some() {
            return if self.incremental_steps == step_count {
                Ok(())
            } else {
                Err(Error::InvalidInputs)
            };
        }
        if let Some(recurrence) = &self.recurrence {
            return recurrence.validate_step_count(step_count);
        }
        let expected = step_count.min(self.kernel.history_limit() as u64);
        let len = self
            .delay
            .as_ref()
            .map_or(self.columns[0].len(), DelayHistory::len);
        if len as u64 != expected {
            return Err(Error::InvalidInputs);
        }
        Ok(())
    }
    pub fn push(&mut self, values: &[Cell]) -> Result<Cell> {
        Ok(self.prepare_step(values)?.commit())
    }

    pub fn prepare_step(&mut self, values: &[Cell]) -> Result<PreparedStep<'_>> {
        if values.len() != self.columns.len() {
            return Err(Error::InvalidInputs);
        }
        for v in values.iter().flatten() {
            self.kernel.validate_cell(v)?;
        }
        let (output, update) = if let Some(delay) = &self.delay {
            (delay.value(), StreamUpdate::Delay(values[0].clone()))
        } else if let Some(state) = &self.incremental {
            let next = self
                .incremental_steps
                .checked_add(1)
                .ok_or(Error::BudgetExceeded)?;
            let values = values.iter().collect::<Vec<_>>();
            let (output, update) = state.prepare(&values)?;
            let output = self.kernel.format_cell(output)?;
            (output, StreamUpdate::Incremental(update, next))
        } else {
            let mut candidate = Box::new(self.clone());
            let output = if let Some(recurrence) = &mut candidate.recurrence {
                recurrence.step(&candidate.kernel, &values[0], values.get(1))?
            } else {
                for (col, value) in candidate.columns.iter_mut().zip(values) {
                    col.push(value.clone());
                    if col.len() > self.kernel.history_limit() {
                        col.remove(0);
                    }
                }
                self.kernel
                    .at(&candidate.columns, candidate.columns[0].len() - 1)?
            };
            (output, StreamUpdate::Legacy(candidate))
        };
        Ok(PreparedStep {
            stream: self,
            output,
            update,
        })
    }
}

fn bound_recurrence_state(value: Decimal) -> Decimal {
    let rounded = round(value);
    let (_, scale) = rounded.as_bigint_and_exponent();
    let clamped = if scale > MAX_RECURRENCE_SCALE {
        rounded.with_scale_round(MAX_RECURRENCE_SCALE, RoundingMode::HalfEven)
    } else {
        rounded
    };
    if clamped.is_zero() {
        Decimal::from(0)
    } else {
        clamped.normalized()
    }
}
fn product_output(value: &Decimal) -> Result<Decimal> {
    validate_input(value)?;
    if value.digits() > PRECISION {
        return Err(Error::InvalidInputs);
    }
    q(value.clone())
}

fn validate_recurrence_prior(value: &Decimal) -> Result<()> {
    validate_recurrence_encoding(value)?;
    q(value.clone())?;
    Ok(())
}
fn validate_recurrence_encoding(value: &Decimal) -> Result<()> {
    let (_, scale) = value.as_bigint_and_exponent();
    if value.digits() > PRECISION || scale > MAX_RECURRENCE_SCALE {
        return Err(Error::InvalidInputs);
    }
    Ok(())
}
/// Validate a decimal supplied by the caller, before building working values.
pub fn validate_input(value: &Decimal) -> Result<()> {
    validate_decimal(value, MAX_INPUT_SCALE)
}

fn validate_decimal(v: &Decimal, scale_limit: i64) -> Result<()> {
    let (_, scale) = v.as_bigint_and_exponent();
    if v.digits() > MAX_INPUT_DIGITS || scale.unsigned_abs() > scale_limit as u64 {
        Err(Error::BudgetExceeded)
    } else {
        Ok(())
    }
}
fn round(v: Decimal) -> Decimal {
    v.with_precision_round(
        NonZeroU64::new(PRECISION).expect("positive precision"),
        RoundingMode::HalfEven,
    )
}
/// Apply the canonical decimal output quantum at a public indicator boundary.
pub fn quantize_output(value: Option<Decimal>) -> Result<Option<Decimal>> {
    value.map(q).transpose()
}
fn q(v: Decimal) -> Result<Decimal> {
    let v = v.with_scale_round(12, RoundingMode::HalfEven);
    if v.digits() > PRECISION {
        Err(Error::NumericFailure)
    } else if v.is_zero() {
        Ok(Decimal::new(BigInt::ZERO, 12))
    } else {
        Ok(v)
    }
}
fn add(a: &Decimal, b: &Decimal) -> Decimal {
    round(a + b)
}
fn sub(a: &Decimal, b: &Decimal) -> Decimal {
    round(a - b)
}
fn mul(a: &Decimal, b: &Decimal) -> Decimal {
    round(a * b)
}
fn pow10(n: usize) -> BigInt {
    BigInt::from(10u8).pow(n as u32)
}
fn div(a: &Decimal, b: &Decimal) -> Result<Decimal> {
    if b.is_zero() {
        return Err(Error::NumericFailure);
    }
    let (mut n, sa) = a.as_bigint_and_exponent();
    let (mut d, sb) = b.as_bigint_and_exponent();
    let shift = sb - sa;
    if shift >= 0 {
        n *= pow10(shift as usize)
    } else {
        d *= pow10((-shift) as usize)
    }
    ratio(n, d)
}
/// One exact rational division followed by a single precision-28 rounding.
fn ratio(mut n: BigInt, mut d: BigInt) -> Result<Decimal> {
    if d == BigInt::ZERO {
        return Err(Error::NumericFailure);
    }
    if n == BigInt::ZERO {
        return Ok(Decimal::from(0));
    }
    let negative = n.sign() != d.sign();
    n = if n.sign() == Sign::Minus { -n } else { n };
    d = if d.sign() == Sign::Minus { -d } else { d };
    let estimate = n.to_str_radix(10).len() as i64 - d.to_str_radix(10).len() as i64;
    let ge = if estimate >= 0 {
        n >= &d * pow10(estimate as usize)
    } else {
        &n * pow10((-estimate) as usize) >= d
    };
    let magnitude = estimate - i64::from(!ge);
    let scale = 27 - magnitude;
    if scale >= 0 {
        n *= pow10(scale as usize)
    } else {
        d *= pow10((-scale) as usize)
    }
    let coeff = crate::round_ratio(&n, &d);
    Ok(Decimal::new(if negative { -coeff } else { coeff }, scale))
}
fn sum(values: &[&Decimal]) -> Decimal {
    values.iter().fold(Decimal::from(0), |s, v| add(&s, v))
}
fn mean(values: &[&Decimal]) -> Result<Decimal> {
    div(&sum(values), &Decimal::from(values.len() as u64))
}
struct CenteredMean {
    origin: Decimal,
    offset: Decimal,
}

impl CenteredMean {
    fn new(values: &[&Decimal]) -> Result<Self> {
        // The point nearest zero in the sample range removes a shared offset without introducing one.
        let (mut low, mut high) = (values[0], values[0]);
        for &v in &values[1..] {
            low = low.min(v);
            high = high.max(v);
        }
        let origin = Decimal::zero().clamp(low.clone(), high.clone());
        let total = values
            .iter()
            .fold(Decimal::zero(), |total, v| add(&total, &sub(v, &origin)));
        let offset = div(&total, &Decimal::from(values.len() as u64))?;
        Ok(Self { origin, offset })
    }

    fn value(&self) -> Decimal {
        add(&self.origin, &self.offset)
    }

    fn deviation(&self, value: &Decimal) -> Decimal {
        sub(&sub(value, &self.origin), &self.offset)
    }

    fn variance(&self, values: &[&Decimal]) -> Result<Decimal> {
        let mut total = Decimal::zero();
        for v in values {
            let delta = self.deviation(v);
            total = add(&total, &mul(&delta, &delta));
        }
        div(&total, &Decimal::from(values.len() as u64))
    }
}
fn rank(values: &[&Decimal], target: &Decimal) -> Result<Decimal> {
    let low = values.iter().filter(|v| ***v < *target).count();
    let equal = values.iter().filter(|v| ***v == *target).count();
    rank_counts(values.len(), low, equal)
}
fn rank_counts(size: usize, low: usize, equal: usize) -> Result<Decimal> {
    if size == 1 {
        return Ok(Decimal::new(BigInt::from(5), 1));
    }
    let half = div(&Decimal::from((equal - 1) as u64), &Decimal::from(2))?;
    div(
        &add(&Decimal::from(low as u64), &half),
        &Decimal::from((size - 1) as u64),
    )
}

#[cfg(test)]
use builtin::log::ln;

#[cfg(test)]
#[path = "tests/algebra_tests.rs"]
mod tests;
