use std::collections::VecDeque;

use super::super::{Cell, Result, q};

pub(in crate::algebra) fn vector_work(rows: usize) -> usize {
    // One validation pass and one indexed evaluation pass.
    rows.saturating_mul(2)
}

pub(in crate::algebra) fn evaluate(value: &Cell, intermediate: bool) -> Result<Cell> {
    if intermediate {
        Ok(value.clone())
    } else {
        value.as_ref().map(|value| q(value.clone())).transpose()
    }
}

/// The retained window includes the current observation in checkpoint order.
#[derive(Clone, Debug)]
pub(in crate::algebra) struct DelayHistory {
    period: usize,
    cells: VecDeque<Cell>,
}

impl DelayHistory {
    pub(in crate::algebra) fn new(period: usize) -> Self {
        Self {
            period,
            cells: VecDeque::new(),
        }
    }

    pub(in crate::algebra) fn len(&self) -> usize {
        self.cells.len()
    }

    pub(in crate::algebra) fn value(&self) -> Cell {
        let index = self.cells.len().checked_sub(self.period)?;
        self.cells[index].clone()
    }

    pub(in crate::algebra) fn push(&mut self, cell: Cell) {
        if self.cells.len() > self.period {
            self.cells.pop_front();
        }
        self.cells.push_back(cell);
    }

    pub(in crate::algebra) fn checkpoint(&self) -> Vec<Cell> {
        self.cells.iter().cloned().collect()
    }

    pub(in crate::algebra) fn restore(&mut self, cells: Vec<Cell>) {
        self.cells = cells.into();
    }
}
