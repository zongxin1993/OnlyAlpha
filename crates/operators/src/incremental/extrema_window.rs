use std::collections::VecDeque;

use super::super::{Cell, Decimal, Operator, builtin};

#[derive(Clone, Debug)]
pub(in crate::algebra) struct ExtremaWindow {
    operator: Operator,
    period: usize,
    next_slot: usize,
    values: VecDeque<Decimal>,
    candidates: VecDeque<(usize, Decimal)>,
}

pub(in crate::algebra) enum ExtremaUpdate {
    Clear,
    Append {
        value: Decimal,
        expire_front: bool,
        remove_tail: usize,
    },
}

impl ExtremaWindow {
    pub(super) fn new(operator: Operator, period: usize) -> Self {
        Self {
            operator,
            period,
            next_slot: 0,
            values: VecDeque::new(),
            candidates: VecDeque::new(),
        }
    }

    pub(super) fn len(&self) -> usize {
        self.values.len()
    }

    pub(super) fn prepare(&self, input: &Cell) -> (Cell, ExtremaUpdate) {
        let Some(value) = input else {
            return (None, ExtremaUpdate::Clear);
        };
        let expire_front = self.values.len() == self.period
            && self
                .candidates
                .front()
                .is_some_and(|(slot, _)| *slot == self.next_slot);
        let first = usize::from(expire_front);
        let supersedes = match self.operator {
            Operator::RollingMin => builtin::rolling_min::supersedes,
            Operator::RollingMax => builtin::rolling_max::supersedes,
            Operator::RollingMinAge => builtin::rolling_min_age::supersedes,
            Operator::RollingMaxAge => builtin::rolling_max_age::supersedes,
            _ => unreachable!("rolling extrema"),
        };
        let remove_tail = self
            .candidates
            .range(first..)
            .rev()
            .take_while(|(_, previous)| supersedes(value, previous))
            .count();
        let output = if self.values.len() + 1 < self.period {
            None
        } else {
            let (slot, selected) = if first + remove_tail == self.candidates.len() {
                (self.next_slot, value)
            } else {
                let (slot, selected) = &self.candidates[first];
                (*slot, selected)
            };
            let result = match self.operator {
                Operator::RollingMinAge | Operator::RollingMaxAge => {
                    let age = (self.next_slot + self.period - slot) % self.period;
                    Decimal::from(age as u64)
                }
                _ => selected.clone(),
            };
            Some(result)
        };
        (
            output,
            ExtremaUpdate::Append {
                value: value.clone(),
                expire_front,
                remove_tail,
            },
        )
    }

    pub(super) fn commit(&mut self, update: ExtremaUpdate) {
        match update {
            ExtremaUpdate::Clear => {
                self.values.clear();
                self.candidates.clear();
                self.next_slot = 0;
            }
            ExtremaUpdate::Append {
                value,
                expire_front,
                remove_tail,
            } => {
                if self.values.len() == self.period {
                    self.values.pop_front();
                }
                if expire_front {
                    self.candidates.pop_front();
                }
                self.candidates
                    .truncate(self.candidates.len() - remove_tail);
                self.candidates.push_back((self.next_slot, value.clone()));
                self.values.push_back(value);
                self.next_slot = (self.next_slot + 1) % self.period;
            }
        }
    }

    pub(super) fn checkpoint(&self) -> Vec<Cell> {
        self.values.iter().cloned().map(Some).collect()
    }

    pub(super) fn rebuild(&mut self, values: Vec<Cell>) {
        // The caller validated the checkpoint before creating this window.
        // Replay reconstructs the same candidates with window-relative slots.
        for cell in values {
            let (_, update) = self.prepare(&cell);
            self.commit(update);
        }
    }
}
