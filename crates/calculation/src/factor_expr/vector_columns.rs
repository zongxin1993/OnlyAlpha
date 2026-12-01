use super::compile::{CompiledDag, Instruction};

/// Columns remain available throughout their last consuming instruction.
pub(super) struct VectorColumns {
    release_after: Option<Vec<Vec<usize>>>,
}

impl VectorColumns {
    pub(super) fn new(dag: &CompiledDag) -> Self {
        let release_after = if dag.composition_precision && !dag.has_cross_section {
            let count = dag.instructions.len();
            let mut last_use: Vec<_> = (0..count).collect();
            for (index, instruction) in dag.instructions.iter().enumerate() {
                match instruction {
                    Instruction::Compare { lhs, rhs, .. } => {
                        last_use[*lhs] = index;
                        last_use[*rhs] = index;
                    }
                    Instruction::Op { inputs, .. } => {
                        for &input in inputs {
                            last_use[input] = index;
                        }
                    }
                    Instruction::Lead { input, .. } => last_use[*input] = index,
                    Instruction::Input(_) | Instruction::Constant(_) => {}
                }
            }
            last_use[dag.output] = count;
            let mut releases = vec![Vec::new(); count];
            for (column, after) in last_use.into_iter().enumerate() {
                if after < count {
                    releases[after].push(column);
                }
            }
            Some(releases)
        } else {
            None
        };
        Self { release_after }
    }

    fn released_at(&self, index: usize) -> &[usize] {
        self.release_after
            .as_ref()
            .map_or(&[], |releases| releases[index].as_slice())
    }

    pub(super) fn release<T: Default>(&self, values: &mut [T], index: usize) {
        for &column in self.released_at(index) {
            values[column] = T::default();
        }
    }

    fn moves_argument(&self, index: usize, inputs: &[usize], position: usize) -> bool {
        let column = inputs[position];
        self.released_at(index).binary_search(&column).is_ok()
            && !inputs[position + 1..].contains(&column)
    }

    pub(super) fn argument<T: Clone + Default>(
        &self,
        index: usize,
        inputs: &[usize],
        position: usize,
        column: &mut T,
    ) -> T {
        if self.moves_argument(index, inputs, position) {
            std::mem::take(column)
        } else {
            column.clone()
        }
    }

    pub(super) fn peak_cells(&self, dag: &CompiledDag, rows: usize, instruments: usize) -> usize {
        let plane = rows.saturating_mul(instruments);
        let mut peak = plane;
        if dag.composition_precision {
            let mut live = 0usize;
            for (index, instruction) in dag.instructions.iter().enumerate() {
                live += 1;
                let resident = live.saturating_mul(plane);
                let temporary = match instruction {
                    // Time-series kernels operate on one instrument at a time.
                    Instruction::Op { kernel, inputs, .. } => {
                        let copies = (0..inputs.len())
                            .filter(|&position| !self.moves_argument(index, inputs, position))
                            .count();
                        rows.saturating_mul(copies)
                            .saturating_add(kernel.state_cells())
                    }
                    _ => 0,
                };
                peak = peak.max(resident.saturating_add(temporary));
                live -= self.released_at(index).len();
            }
        }
        peak
    }
}

#[cfg(test)]
#[path = "../tests/vector_column_budget.rs"]
mod tests;
