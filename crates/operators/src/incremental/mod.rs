use std::collections::VecDeque;

use super::{
    Cell, Columns, Decimal, Error, Kernel, Operator, Result, bound_recurrence_state,
    validate_recurrence_encoding,
};

mod adaptive_filter;
mod contiguous_lag;
mod decimal_transcendentals;
mod exact_linear_mean;
mod exact_rolling_mean;
mod exact_rolling_std;
mod exact_rolling_sum;
mod exponential_filter;
mod extrema_window;
mod gaussian_weighted_mean;
mod hilbert_phase_delta;
mod lagged_percent_change;
mod partial_rolling_sum;
mod second_order_filter;
mod signed_accumulation;
mod wilder_filter;
mod window;

use extrema_window::{ExtremaUpdate, ExtremaWindow};
use hilbert_phase_delta::Phase;
use window::{Window, WindowUpdate};

pub(super) const PHASE_STATE_CELLS: usize = hilbert_phase_delta::STATE_CELLS;

#[derive(Clone, Debug)]
pub(super) enum Incremental {
    Window(Window),
    Extrema(ExtremaWindow),
    Seeded {
        window: Window,
        prior: Cell,
    },
    Adaptive(Cell),
    SecondOrder(Option<(Decimal, Decimal)>),
    Lagged {
        operator: Operator,
        lag: usize,
        values: VecDeque<Decimal>,
    },
    Signed {
        prior: Option<(Decimal, Decimal)>,
    },
    Phase(Box<Phase>),
}

pub(super) enum Update {
    Window(WindowUpdate),
    Extrema(ExtremaUpdate),
    Seeded(WindowUpdate, Cell),
    Geometric(Cell),
    SecondOrder(Option<(Decimal, Decimal)>),
    Lagged(Cell),
    Signed(Option<(Decimal, Decimal)>),
    Phase(Box<Phase>),
}

impl Incremental {
    pub(super) fn supports(operator: Operator) -> bool {
        use Operator::*;
        matches!(
            operator,
            ExactRollingMean
                | ExactRollingStd
                | ExactLinearMean
                | ExactRollingSum
                | PartialRollingSum
                | GaussianWeightedMean
                | ExponentialFilter
                | WilderFilter
                | AdaptiveFilter
                | SecondOrderFilter
                | ContiguousLag
                | LaggedPercentChange
                | SignedAccumulation
                | HilbertPhaseDelta
        )
    }

    pub(super) fn new(kernel: &Kernel) -> Result<Option<Self>> {
        use Operator::*;
        let operator = kernel.operator();
        let period = || kernel.parameters().period.expect("validated period").get();
        let state = match operator {
            ExactRollingMean | ExactRollingStd | ExactLinearMean | ExactRollingSum
            | PartialRollingSum | GaussianWeightedMean => Self::Window(Window::new(kernel)?),
            RollingMin | RollingMax | RollingMinAge | RollingMaxAge
                if kernel.uses_extrema_window() =>
            {
                Self::Extrema(ExtremaWindow::new(operator, kernel.history_limit()))
            }
            ExponentialFilter | WilderFilter => Self::Seeded {
                window: Window::new(kernel)?,
                prior: None,
            },
            AdaptiveFilter => Self::Adaptive(None),
            SecondOrderFilter => Self::SecondOrder(None),
            LaggedPercentChange | ContiguousLag => Self::Lagged {
                operator,
                lag: period(),
                values: VecDeque::new(),
            },
            SignedAccumulation => Self::Signed { prior: None },
            HilbertPhaseDelta => Self::Phase(Box::default()),
            _ => return Ok(None),
        };
        Ok(Some(state))
    }

    pub(super) fn prepare(&self, input: &[&Cell]) -> Result<(Cell, Update)> {
        match self {
            Self::Window(window) => {
                let (value, update) = window.prepare(input[0])?;
                Ok((value, Update::Window(update)))
            }
            Self::Extrema(window) => {
                let (value, update) = window.prepare(input[0]);
                Ok((value, Update::Extrema(update)))
            }
            Self::Seeded { window, prior } => {
                let update = window.prepare_update(input[0]);
                let next = match (input[0], input[1], prior) {
                    (Some(value), Some(_), Some(previous)) => Some(match window.operator() {
                        Operator::ExponentialFilter => {
                            exponential_filter::advance(window.period(), previous, value)?
                        }
                        Operator::WilderFilter => {
                            wilder_filter::advance(window.period(), previous, value)?
                        }
                        _ => unreachable!("seeded filter"),
                    }),
                    (Some(_), Some(_), None) => window.seed(&update)?,
                    _ => None,
                };
                let output = next.clone();
                Ok((
                    output,
                    Update::Seeded(update, next.map(bound_recurrence_state)),
                ))
            }
            Self::Adaptive(prior) => adaptive_filter::prepare(prior, input[0], input[1], input[2]),
            Self::SecondOrder(prior) => {
                second_order_filter::prepare(prior.as_ref(), input[0], input[1], input[2])
            }
            Self::Lagged {
                operator,
                lag,
                values,
            } => match operator {
                Operator::LaggedPercentChange => {
                    lagged_percent_change::prepare(*lag, values, input[0], input[1])
                }
                Operator::ContiguousLag => Ok(contiguous_lag::prepare(*lag, values, input[0])),
                _ => unreachable!("lagged operator"),
            },
            Self::Signed { prior } => {
                signed_accumulation::prepare(prior.as_ref(), input[0], input[1], input[2])
            }
            Self::Phase(state) => {
                let mut next = state.clone();
                let output = next.step(input[0])?;
                Ok((output, Update::Phase(next)))
            }
        }
    }

    pub(super) fn commit(&mut self, update: Update) {
        match (self, update) {
            (Self::Window(window), Update::Window(next)) => window.commit(next),
            (Self::Extrema(window), Update::Extrema(next)) => window.commit(next),
            (Self::Seeded { window, prior }, Update::Seeded(update, next)) => {
                window.commit(update);
                *prior = next;
            }
            (Self::Lagged { lag, values, .. }, Update::Lagged(next)) => match next {
                Some(value) => append(values, *lag, value),
                None => values.clear(),
            },
            (Self::Adaptive(prior), Update::Geometric(next)) => *prior = next,
            (Self::SecondOrder(prior), Update::SecondOrder(next)) => *prior = next,
            (Self::Signed { prior }, Update::Signed(next)) => *prior = next,
            (Self::Phase(state), Update::Phase(next)) => *state = next,
            _ => unreachable!("prepared step only commits to its source stream"),
        }
    }

    pub(super) fn checkpoint(&self, arity: usize) -> Columns {
        let mut columns = vec![Vec::new(); arity];
        match self {
            Self::Window(window) => columns[0] = window.checkpoint(),
            Self::Extrema(window) => columns[0] = window.checkpoint(),
            Self::Seeded { window, prior } => {
                columns[0] = window.checkpoint();
                columns[1].extend(prior.iter().cloned().map(Some));
            }
            Self::Lagged { values, .. } => columns[0].extend(values.iter().cloned().map(Some)),
            Self::Adaptive(prior) => columns[0].extend(prior.iter().cloned().map(Some)),
            Self::SecondOrder(prior) => {
                if let Some((recent, older)) = prior {
                    columns[0].push(Some(recent.clone()));
                    columns[1].push(Some(older.clone()));
                }
            }
            Self::Signed { prior } => {
                if let Some((reference, total)) = prior {
                    columns[0].push(Some(reference.clone()));
                    columns[1].push(Some(total.clone()));
                }
            }
            Self::Phase(state) => columns[0] = state.checkpoint(),
        }
        columns
    }

    pub(super) fn restore(kernel: &Kernel, columns: Columns) -> Result<Self> {
        if columns.len() != kernel.operator().input_count() {
            return Err(Error::InvalidInputs);
        }
        let mut state = Self::new(kernel)?.expect("incremental operator");
        if !matches!(state, Self::Phase(_) | Self::SecondOrder(_)) {
            let max_cells = match kernel.operator() {
                Operator::RollingMinAge | Operator::RollingMaxAge => kernel.history_limit(),
                _ => super::MAX_WINDOW,
            };
            for column in &columns {
                if column.len() > max_cells {
                    return Err(Error::BudgetExceeded);
                }
                for cell in column {
                    kernel.validate_cell(cell.as_ref().ok_or(Error::InvalidInputs)?)?;
                }
            }
        }
        match &mut state {
            Self::Window(window) => {
                let [values]: [Vec<Cell>; 1] =
                    columns.try_into().map_err(|_| Error::InvalidInputs)?;
                window.restore(values)?;
            }
            Self::Extrema(window) => {
                let [values]: [Vec<Cell>; 1] =
                    columns.try_into().map_err(|_| Error::InvalidInputs)?;
                window.rebuild(values);
            }
            Self::Seeded { window, prior } => {
                let [values, recurrence]: [Vec<Cell>; 2] =
                    columns.try_into().map_err(|_| Error::InvalidInputs)?;
                window.restore(values)?;
                *prior = restore_prior(kernel, &recurrence)?;
                if prior.is_some() && !window.is_full() {
                    return Err(Error::InvalidInputs);
                }
            }
            Self::Lagged { lag, values, .. } => {
                let mut columns = columns.into_iter();
                let cells = columns.next().ok_or(Error::InvalidInputs)?;
                if columns.any(|column| !column.is_empty()) {
                    return Err(Error::InvalidInputs);
                }
                *values = restore_window(cells, *lag)?;
            }
            Self::Adaptive(prior) => {
                if columns[1..].iter().any(|column| !column.is_empty()) {
                    return Err(Error::InvalidInputs);
                }
                *prior = restore_prior(kernel, &columns[0])?;
            }
            Self::SecondOrder(prior) => {
                if !columns[2].is_empty() {
                    return Err(Error::InvalidInputs);
                }
                *prior = match (columns[0].as_slice(), columns[1].as_slice()) {
                    ([], []) => None,
                    ([Some(recent)], [Some(older)]) => {
                        for value in [recent, older] {
                            second_order_filter::validate_state(value)?;
                            kernel.format_cell(Some(value.clone()))?;
                        }
                        Some((recent.clone(), older.clone()))
                    }
                    _ => return Err(Error::InvalidInputs),
                };
            }
            Self::Signed { prior } => {
                if !columns[2].is_empty() {
                    return Err(Error::InvalidInputs);
                }
                *prior = match (columns[0].as_slice(), columns[1].as_slice()) {
                    ([], []) => None,
                    ([Some(reference)], [Some(total)]) => {
                        validate_prior(kernel, total)?;
                        Some((reference.clone(), total.clone()))
                    }
                    _ => return Err(Error::InvalidInputs),
                };
            }
            Self::Phase(phase) => phase.restore(&columns[0])?,
        }
        Ok(state)
    }

    pub(super) fn validate_step_count(&self, step_count: u64) -> Result<()> {
        let required = match self {
            Self::Window(window) => window.len(),
            Self::Extrema(window) => window.len(),
            Self::Seeded { window, .. } => window.len(),
            Self::Lagged { values, .. } => values.len(),
            Self::Adaptive(prior) => usize::from(prior.is_some()),
            Self::SecondOrder(prior) => prior
                .as_ref()
                .map_or(0, |(_, older)| 1 + usize::from(*older != 0)),
            Self::Signed { prior } => usize::from(prior.is_some()),
            Self::Phase(phase) => usize::from(!phase.is_empty()),
        };
        if required as u64 > step_count {
            return Err(Error::InvalidInputs);
        }
        Ok(())
    }
}

fn validate_prior(kernel: &Kernel, value: &Decimal) -> Result<()> {
    validate_recurrence_encoding(value)?;
    kernel.format_cell(Some(value.clone()))?;
    Ok(())
}

fn restore_prior(kernel: &Kernel, cells: &[Cell]) -> Result<Cell> {
    match cells {
        [] => Ok(None),
        [Some(value)] => {
            validate_prior(kernel, value)?;
            Ok(Some(value.clone()))
        }
        _ => Err(Error::InvalidInputs),
    }
}

fn append(values: &mut VecDeque<Decimal>, capacity: usize, value: Decimal) {
    if values.len() == capacity {
        values.pop_front();
    }
    values.push_back(value);
}

fn restore_window(values: Vec<Cell>, capacity: usize) -> Result<VecDeque<Decimal>> {
    if values.len() > capacity {
        return Err(Error::InvalidInputs);
    }
    values
        .into_iter()
        .map(|value| value.ok_or(Error::InvalidInputs))
        .collect()
}
