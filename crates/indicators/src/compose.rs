//! Pure operator-composed indicator DAG with dual vector and event execution.
//!
//! Every indicator in this crate is assembled strictly from certified
//! [`onlyalpha_operators`] kernels and streams without private rolling state.

use std::{
    hash::{DefaultHasher, Hash, Hasher},
    sync::Arc,
};

use onlyalpha_operators::algebra::{
    Columns, Decimal, Error, Kernel, MAX_CELLS, MAX_WINDOW_WORK, Operator, Parameters, Stream,
    quantize_output, validate_input,
};
use onlyalpha_operators::execution::{EventKernel, VectorKernel};
use onlyalpha_operators::registry::{NUMERIC_POLICY, SEMANTIC_VERSION};

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndicatorState {
    definition: Arc<IndicatorDefinition>,
    step_count: u64,
    operator_states: Vec<Columns>,
    checksum: u64,
}

impl IndicatorState {
    pub fn step_count(&self) -> u64 {
        self.step_count
    }

    pub fn as_slice(&self) -> &[Columns] {
        &self.operator_states
    }

    pub fn definition(&self) -> &Arc<IndicatorDefinition> {
        &self.definition
    }

    fn checksum(step_count: u64, operator_states: &[Columns]) -> u64 {
        // This is an integrity check for an opaque in-memory snapshot.
        let mut hasher = DefaultHasher::new();
        step_count.hash(&mut hasher);
        operator_states.len().hash(&mut hasher);
        for columns in operator_states {
            columns.len().hash(&mut hasher);
            for column in columns {
                column.len().hash(&mut hasher);
                for value in column {
                    value
                        .as_ref()
                        .map(Decimal::as_bigint_and_exponent)
                        .hash(&mut hasher);
                }
            }
        }
        hasher.finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IndicatorNode {
    Input(usize),
    Constant(Decimal),
    Op { kernel: Kernel, inputs: Vec<usize> },
}

/// Immutable composition identity shared by Rust consumers and checkpoints.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndicatorDefinition {
    schema: u32,
    operator_semantic_version: &'static str,
    numeric_policy: &'static str,
    input_count: usize,
    nodes: Vec<IndicatorNode>,
    outputs: Vec<usize>,
    minimum_observations: usize,
    quantize_outputs: bool,
}

impl IndicatorDefinition {
    pub fn nodes(&self) -> &[IndicatorNode] {
        &self.nodes
    }

    pub fn outputs(&self) -> &[usize] {
        &self.outputs
    }
}

pub(crate) struct Builder {
    input_count: usize,
    nodes: Vec<IndicatorNode>,
    quantize_outputs: bool,
}

impl Builder {
    pub(crate) fn new(input_count: usize) -> Self {
        Self {
            input_count,
            nodes: Vec::new(),
            quantize_outputs: false,
        }
    }

    pub(crate) fn with_working_precision(input_count: usize) -> Self {
        Self {
            quantize_outputs: true,
            ..Self::new(input_count)
        }
    }

    pub(crate) fn input(&mut self, index: usize) -> usize {
        assert!(index < self.input_count);
        let id = self.nodes.len();
        self.nodes.push(IndicatorNode::Input(index));
        id
    }

    pub(crate) fn constant(&mut self, value: Decimal) -> usize {
        let id = self.nodes.len();
        self.nodes.push(IndicatorNode::Constant(value));
        id
    }

    pub(crate) fn op(
        &mut self,
        operator: Operator,
        parameters: Parameters,
        inputs: &[usize],
    ) -> Result<usize> {
        if inputs.len() != operator.input_count() {
            return Err(Error::InvalidInputs);
        }
        let kernel = if self.quantize_outputs {
            Kernel::for_composition(operator, parameters)?
        } else {
            Kernel::new(operator, parameters)?
        };
        let id = self.nodes.len();
        self.nodes.push(IndicatorNode::Op {
            kernel,
            inputs: inputs.to_vec(),
        });
        Ok(id)
    }

    pub(crate) fn finish(
        self,
        outputs: Vec<usize>,
        minimum_observations: usize,
    ) -> ComposedIndicator {
        ComposedIndicator {
            definition: Arc::new(IndicatorDefinition {
                schema: 1,
                operator_semantic_version: SEMANTIC_VERSION,
                numeric_policy: NUMERIC_POLICY,
                input_count: self.input_count,
                nodes: self.nodes,
                outputs,
                minimum_observations,
                quantize_outputs: self.quantize_outputs,
            }),
        }
    }
}

#[derive(Clone, Debug)]
pub struct ComposedIndicator {
    definition: Arc<IndicatorDefinition>,
}

impl ComposedIndicator {
    pub fn definition(&self) -> &IndicatorDefinition {
        &self.definition
    }

    pub fn input_count(&self) -> usize {
        self.definition.input_count
    }

    pub fn output_count(&self) -> usize {
        self.definition.outputs.len()
    }

    pub fn minimum_observations(&self) -> usize {
        self.definition.minimum_observations
    }

    pub fn evaluate_vector(
        &self,
        inputs: &[Vec<Option<Decimal>>],
    ) -> Result<Vec<Vec<Option<Decimal>>>> {
        if inputs.len() != self.input_count() {
            return Err(Error::InvalidInputs);
        }
        let len = inputs.first().map_or(0, Vec::len);
        if inputs.iter().any(|column| column.len() != len) {
            return Err(Error::InvalidInputs);
        }
        self.check_vector_budget(len)?;
        if self.definition.quantize_outputs {
            for value in inputs.iter().flatten().flatten() {
                validate_input(value)?;
            }
        }
        let mut values: Columns = Vec::with_capacity(self.definition.nodes.len());
        for node in &self.definition.nodes {
            let column = match node {
                IndicatorNode::Input(index) => inputs[*index].clone(),
                IndicatorNode::Constant(value) => vec![Some(value.clone()); len],
                IndicatorNode::Op { kernel, inputs } => {
                    let args: Vec<Vec<Option<Decimal>>> =
                        inputs.iter().map(|&id| values[id].clone()).collect();
                    VectorKernel::evaluate(kernel, &args)?
                }
            };
            values.push(column);
        }
        self.definition
            .outputs
            .iter()
            .map(|&id| {
                values[id]
                    .iter()
                    .cloned()
                    .map(|value| self.format_output(value))
                    .collect()
            })
            .collect()
    }

    fn format_output(&self, value: Option<Decimal>) -> Result<Option<Decimal>> {
        if self.definition.quantize_outputs {
            quantize_output(value)
        } else {
            Ok(value)
        }
    }

    fn check_vector_budget(&self, rows: usize) -> Result<()> {
        let nodes = &self.definition.nodes;
        let mut peak = rows.saturating_mul(nodes.len() + self.output_count());
        let mut work = rows.saturating_mul(self.output_count());
        for (index, node) in nodes.iter().enumerate() {
            if let IndicatorNode::Op { kernel, inputs } = node {
                // The completed nodes, argument copies, and newly produced
                // column coexist during evaluation of this node.
                if rows != 0 {
                    let live_columns = index + inputs.len() + 1;
                    let cells = rows
                        .saturating_mul(live_columns)
                        .saturating_add(kernel.state_cells());
                    peak = peak.max(cells);
                }
                work = work.saturating_add(kernel.vector_work(rows));
            } else {
                work = work.saturating_add(rows);
            }
        }
        if peak > MAX_CELLS || work > MAX_WINDOW_WORK {
            return Err(Error::BudgetExceeded);
        }
        Ok(())
    }

    pub fn event_stream(&self) -> Result<ComposedStream> {
        let (state_cells, step_work, setup_work) = self.definition.nodes.iter().fold(
            (0usize, self.output_count(), 0usize),
            |(cells, work, setup), node| match node {
                IndicatorNode::Op { kernel, .. } => (
                    cells.saturating_add(kernel.state_cells()),
                    work.saturating_add(kernel.work_per_row()),
                    setup.saturating_add(kernel.setup_work()),
                ),
                _ => (cells, work.saturating_add(1), setup),
            },
        );
        if state_cells > MAX_CELLS || step_work > MAX_WINDOW_WORK || setup_work > MAX_WINDOW_WORK {
            return Err(Error::BudgetExceeded);
        }
        let mut streams = Vec::with_capacity(self.definition.nodes.len());
        for node in &self.definition.nodes {
            match node {
                IndicatorNode::Op { kernel, .. } => {
                    streams.push(Some(Stream::new(kernel.clone())?))
                }
                IndicatorNode::Input(_) | IndicatorNode::Constant(_) => streams.push(None),
            }
        }
        Ok(ComposedStream {
            indicator: self.clone(),
            streams,
            step_count: 0,
        })
    }
}

#[derive(Clone, Debug)]
pub struct ComposedStream {
    indicator: ComposedIndicator,
    streams: Vec<Option<Stream>>,
    step_count: u64,
}

impl ComposedStream {
    pub fn step_count(&self) -> u64 {
        self.step_count
    }

    pub fn step(&mut self, values: &[Option<Decimal>]) -> Result<Vec<Option<Decimal>>> {
        if values.len() != self.indicator.input_count() {
            return Err(Error::InvalidInputs);
        }
        if self.indicator.definition.quantize_outputs {
            for value in values.iter().flatten() {
                validate_input(value)?;
            }
        }
        let next_step = self
            .step_count
            .checked_add(1)
            .ok_or(Error::BudgetExceeded)?;
        let mut pending = Vec::with_capacity(self.streams.len());
        let mut cells: Vec<Option<Decimal>> =
            Vec::with_capacity(self.indicator.definition.nodes.len());
        for (node, stream) in self
            .indicator
            .definition
            .nodes
            .iter()
            .zip(&mut self.streams)
        {
            let cell = match node {
                IndicatorNode::Input(input_index) => values[*input_index].clone(),
                IndicatorNode::Constant(value) => Some(value.clone()),
                IndicatorNode::Op { inputs, .. } => {
                    let args: Vec<Option<Decimal>> =
                        inputs.iter().map(|&id| cells[id].clone()).collect();
                    let step = stream
                        .as_mut()
                        .expect("op node has stream")
                        .prepare_step(&args)?;
                    let value = step.output().clone();
                    pending.push(step);
                    value
                }
            };
            cells.push(cell);
        }
        let output = self
            .indicator
            .definition
            .outputs
            .iter()
            .map(|&id| self.indicator.format_output(cells[id].clone()))
            .collect::<Result<Vec<_>>>()?;
        for step in pending {
            step.commit();
        }
        self.step_count = next_step;
        Ok(output)
    }

    pub fn capture_state(&self) -> IndicatorState {
        let operator_states: Vec<_> = self
            .streams
            .iter()
            .filter_map(|stream| stream.as_ref().map(EventKernel::capture_state))
            .collect();
        IndicatorState {
            definition: Arc::clone(&self.indicator.definition),
            step_count: self.step_count,
            checksum: IndicatorState::checksum(self.step_count, &operator_states),
            operator_states,
        }
    }

    pub fn restore_state(&mut self, state: IndicatorState) -> Result<()> {
        if state.definition != self.indicator.definition
            || state.checksum != IndicatorState::checksum(state.step_count, &state.operator_states)
        {
            return Err(Error::InvalidInputs);
        }
        let expected = self.streams.iter().filter(|s| s.is_some()).count();
        if state.operator_states.len() != expected {
            return Err(Error::InvalidInputs);
        }
        let mut candidate = self.indicator.event_stream()?.streams;
        let mut iter = state.operator_states.into_iter();
        for stream in candidate.iter_mut().flatten() {
            let columns = iter.next().expect("checked length");
            EventKernel::restore_state(stream, columns)?;
            stream.validate_step_count(state.step_count)?;
        }
        self.streams = candidate;
        self.step_count = state.step_count;
        Ok(())
    }
}

#[cfg(test)]
#[path = "tests/indicator_checkpoint.rs"]
mod tests;
