use std::collections::VecDeque;
use std::sync::Arc;

use super::super::{Cell, Decimal, Kernel, Operator, Result};
use super::{
    append, exact_linear_mean, exact_rolling_mean, exact_rolling_std, exact_rolling_sum,
    gaussian_weighted_mean, partial_rolling_sum, restore_window,
};

#[derive(Clone, Debug)]
pub(in crate::algebra) struct Window {
    operator: Operator,
    period: usize,
    values: VecDeque<Decimal>,
    aggregates: Aggregates,
    weights: Arc<[Decimal]>,
}

#[derive(Clone, Debug, Default)]
pub(super) struct Aggregates {
    pub(super) sum: Decimal,
    pub(super) sum_squares: Decimal,
    pub(super) weighted_sum: Decimal,
}

pub(in crate::algebra) struct WindowUpdate(Option<(Decimal, Aggregates)>);

impl Window {
    pub(super) fn new(kernel: &Kernel) -> Result<Self> {
        let period = kernel.parameters().period.expect("validated window").get();
        let weights = if kernel.operator() == Operator::GaussianWeightedMean {
            gaussian_weighted_mean::weights(
                period,
                kernel
                    .parameters()
                    .factor
                    .as_ref()
                    .expect("validated sigma"),
                kernel
                    .parameters()
                    .quantile
                    .as_ref()
                    .expect("validated offset"),
            )?
            .into()
        } else {
            Arc::from([])
        };
        Ok(Self {
            operator: kernel.operator(),
            period,
            values: VecDeque::new(),
            aggregates: Aggregates::default(),
            weights,
        })
    }

    pub(super) fn prepare(&self, input: &Cell) -> Result<(Cell, WindowUpdate)> {
        let update = self.prepare_update(input);
        let Some((input, next)) = &update.0 else {
            return Ok((None, WindowUpdate(None)));
        };
        let full = self.values.len() == self.period;
        let length = (self.values.len() + 1).min(self.period);
        let output = if self.operator == Operator::PartialRollingSum {
            Some(partial_rolling_sum::output(next))
        } else if length < self.period {
            None
        } else {
            let value = match self.operator {
                Operator::ExactRollingMean => exact_rolling_mean::output(self.period, next)?,
                Operator::ExactRollingStd => exact_rolling_std::output(self.period, next)?,
                Operator::ExactLinearMean => exact_linear_mean::output(self.period, next)?,
                Operator::ExactRollingSum => exact_rolling_sum::output(next),
                Operator::GaussianWeightedMean => gaussian_weighted_mean::output(
                    &self.weights,
                    self.values
                        .iter()
                        .skip(usize::from(full))
                        .chain(std::iter::once(input)),
                ),
                _ => unreachable!("window operator"),
            };
            Some(value)
        };
        Ok((output, update))
    }

    pub(super) fn prepare_update(&self, input: &Cell) -> WindowUpdate {
        let Some(input) = input else {
            return WindowUpdate(None);
        };
        let full = self.values.len() == self.period;
        let length = (self.values.len() + 1).min(self.period);
        let leaving = self.values.front().filter(|_| full);
        let mut next = self.aggregates.clone();
        if self.operator != Operator::GaussianWeightedMean {
            next.sum += input;
            if let Some(leaving) = leaving {
                next.sum -= leaving;
            }
        }
        match self.operator {
            Operator::ExactRollingStd => {
                next.sum_squares += input * input;
                if let Some(leaving) = leaving {
                    next.sum_squares -= leaving * leaving;
                }
            }
            Operator::ExactLinearMean => {
                if full {
                    next.weighted_sum -= &self.aggregates.sum;
                }
                next.weighted_sum += Decimal::from(length as u64) * input;
            }
            _ => {}
        }
        WindowUpdate(Some((input.clone(), next)))
    }

    pub(super) fn seed(&self, update: &WindowUpdate) -> Result<Cell> {
        match &update.0 {
            Some((_, aggregates)) if self.len() + 1 >= self.period => {
                exact_rolling_mean::output(self.period, aggregates).map(Some)
            }
            _ => Ok(None),
        }
    }

    pub(super) fn is_full(&self) -> bool {
        self.len() == self.period
    }

    pub(super) fn period(&self) -> usize {
        self.period
    }

    pub(super) fn operator(&self) -> Operator {
        self.operator
    }

    pub(super) fn commit(&mut self, update: WindowUpdate) {
        if let Some((value, aggregates)) = update.0 {
            append(&mut self.values, self.period, value);
            self.aggregates = aggregates;
        } else {
            self.values.clear();
            self.aggregates = Aggregates::default();
        }
    }

    pub(super) fn len(&self) -> usize {
        self.values.len()
    }

    pub(super) fn checkpoint(&self) -> Vec<Cell> {
        self.values.iter().cloned().map(Some).collect()
    }

    pub(super) fn restore(&mut self, values: Vec<Cell>) -> Result<()> {
        let values = restore_window(values, self.period)?;
        let mut aggregates = Aggregates::default();
        if self.operator != Operator::GaussianWeightedMean {
            for (index, value) in values.iter().enumerate() {
                aggregates.sum += value;
                match self.operator {
                    Operator::ExactRollingStd => aggregates.sum_squares += value * value,
                    Operator::ExactLinearMean => {
                        aggregates.weighted_sum += Decimal::from((index + 1) as u64) * value;
                    }
                    _ => {}
                }
            }
        }
        self.values = values;
        self.aggregates = aggregates;
        Ok(())
    }
}
