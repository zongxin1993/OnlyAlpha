//! Dual-mode (vector batch & incremental event) DAG executor for compiled declarative factor expressions.

use crate::factor_expr::compile::{CompareOp, CompiledDag, Instruction};
use crate::factor_expr::vector_columns::VectorColumns;
use crate::{
    Result,
    record::{err, object},
};
use onlyalpha_operators::algebra::{
    Columns, Decimal, Error as OpError, Kernel, MAX_CELLS, MAX_COMPOSITION_SCALE, MAX_INPUT_DIGITS,
    MAX_INPUT_SCALE, MAX_WINDOW_WORK, Operator, Parameters, Stream, quantize_output,
};
use onlyalpha_operators::execution::{CrossSectionStream, EventKernel, VectorKernel};
use onlyalpha_operators::registry::ExecutionShape;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::str::FromStr;
use std::sync::Arc;

const MAX_STATE_RECORD_BYTES: usize = 64 * 1024 * 1024;
const MAX_COMPOSITION_STATE_RECORD_BYTES: usize = MAX_CELLS * 520;

fn map_op_error(error: OpError) -> crate::CalculationError {
    match error {
        OpError::InvalidParameters => err("FACTOR_EXPR_INVALID_PARAMETER"),
        OpError::InvalidInputs => err("FACTOR_EXPR_INVALID_INPUTS"),
        OpError::BudgetExceeded => err("FACTOR_EXPR_RESOURCE_BUDGET"),
        OpError::NumericFailure => err("FACTOR_EXPR_NUMERIC_FAILURE"),
        OpError::CrossSectionRequired => err("FACTOR_EXPR_CROSS_SECTION_REQUIRED"),
        OpError::Interrupted => err("FACTOR_EXPR_INTERRUPTED"),
    }
}

fn restore_stream_at(stream: &mut Stream, columns: Columns, step_count: u64) -> Result<()> {
    if stream
        .checkpoint_step_count(&columns)
        .map_err(map_op_error)?
        .is_some_and(|recorded| recorded != step_count)
    {
        return Err(err("FACTOR_EXPR_STATE_INCONSISTENT"));
    }
    EventKernel::restore_state(stream, columns).map_err(map_op_error)?;
    stream
        .validate_step_count(step_count)
        .map_err(|_| err("FACTOR_EXPR_STATE_INCONSISTENT"))
}

fn validate_cell(value: &Option<Decimal>) -> Result<()> {
    if let Some(d) = value {
        let (_, scale) = d.as_bigint_and_exponent();
        if d.digits() > MAX_INPUT_DIGITS || scale.unsigned_abs() > MAX_INPUT_SCALE as u64 {
            return Err(err("FACTOR_EXPR_NUMERIC_BUDGET"));
        }
    }
    Ok(())
}

fn compare_cell(op: CompareOp, lhs: &Option<Decimal>, rhs: &Option<Decimal>) -> Option<Decimal> {
    let (Some(a), Some(b)) = (lhs, rhs) else {
        return None;
    };
    let passed = match op {
        CompareOp::Lt => a < b,
        CompareOp::Le => a <= b,
        CompareOp::Gt => a > b,
        CompareOp::Ge => a >= b,
        CompareOp::Eq => a == b,
        CompareOp::Ne => a != b,
    };
    Some(Decimal::from(if passed { 1 } else { 0 }))
}

fn normalize_kernel() -> Result<Kernel> {
    Kernel::new(Operator::Scale, Parameters::default()).map_err(map_op_error)
}

fn normalize_column(
    dag: &CompiledDag,
    mut column: Vec<Option<Decimal>>,
) -> Result<Vec<Option<Decimal>>> {
    if dag.composition_precision {
        for cell in &mut column {
            *cell = quantize_output(cell.take()).map_err(map_op_error)?;
        }
        return Ok(column);
    }
    if matches!(dag.instructions[dag.output], Instruction::Op { .. }) {
        return Ok(column);
    }
    let kernel = normalize_kernel()?;
    VectorKernel::evaluate(&kernel, &[column]).map_err(map_op_error)
}

fn normalize_event(
    dag: &CompiledDag,
    normalizer: &Stream,
    cell: Option<Decimal>,
) -> Result<Option<Decimal>> {
    if dag.composition_precision {
        quantize_output(cell).map_err(map_op_error)
    } else if matches!(dag.instructions[dag.output], Instruction::Op { .. }) {
        Ok(cell)
    } else {
        let mut normalizer = normalizer.clone();
        EventKernel::step(&mut normalizer, &[cell]).map_err(map_op_error)
    }
}

pub(super) fn vector_work(dag: &CompiledDag, rows: usize, instruments: usize) -> usize {
    if dag.composition_precision {
        let work = dag.instructions.iter().fold(rows, |work, instruction| {
            let additional = match instruction {
                Instruction::Op { kernel, .. } => {
                    let copies = rows.saturating_mul(kernel.operator().input_count());
                    kernel.vector_work(rows).saturating_add(copies)
                }
                _ => rows,
            };
            work.saturating_add(additional)
        });
        work.saturating_mul(instruments)
    } else {
        rows.saturating_mul(instruments)
            .saturating_mul(dag.budget.work_per_row)
    }
}

fn plan_vector_columns(
    dag: &CompiledDag,
    rows: usize,
    instruments: usize,
) -> Result<VectorColumns> {
    let columns = VectorColumns::new(dag);
    let peak = columns.peak_cells(dag, rows, instruments);
    let work = vector_work(dag, rows, instruments);
    if peak > MAX_CELLS || work > MAX_WINDOW_WORK {
        return Err(err("FACTOR_EXPR_RESOURCE_BUDGET"));
    }
    Ok(columns)
}

/// 单标的因子的连续向量计算。节点失败时，整页状态一起丢弃。
#[derive(Clone)]
pub struct VectorPages {
    dag: Arc<CompiledDag>,
    nodes: BTreeMap<usize, onlyalpha_operators::algebra::VectorKernelPages>,
}

impl VectorPages {
    pub(super) fn new(dag: Arc<CompiledDag>) -> Result<Self> {
        use onlyalpha_operators::{algebra::VectorKernelPages, registry::StateCapability};
        if dag.has_cross_section {
            return Err(err("FACTOR_EXPR_CROSS_SECTION_REQUIRED"));
        }
        let mut nodes = BTreeMap::new();
        for (index, instruction) in dag.instructions.iter().enumerate() {
            if let Instruction::Op { kernel, .. } = instruction
                && kernel.operator().spec().state() == StateCapability::Checkpointable
            {
                nodes.insert(
                    index,
                    VectorKernelPages::new(kernel.clone()).map_err(map_op_error)?,
                );
            }
        }
        Ok(Self { dag, nodes })
    }

    pub fn evaluate(
        &mut self,
        inputs: &BTreeMap<String, Vec<Option<Decimal>>>,
    ) -> Result<Vec<Option<Decimal>>> {
        let mut nodes = self.nodes.clone();
        let result = vector_columns(&self.dag, inputs, &mut nodes)?;
        self.nodes = nodes;
        Ok(result)
    }
}

pub(crate) fn evaluate_vector(
    dag: &CompiledDag,
    inputs: &BTreeMap<String, Vec<Option<Decimal>>>,
) -> Result<Vec<Option<Decimal>>> {
    vector_columns(dag, inputs, &mut BTreeMap::new())
}

fn vector_columns(
    dag: &CompiledDag,
    inputs: &BTreeMap<String, Vec<Option<Decimal>>>,
    pages: &mut BTreeMap<usize, onlyalpha_operators::algebra::VectorKernelPages>,
) -> Result<Vec<Option<Decimal>>> {
    if dag.has_cross_section {
        return Err(err("FACTOR_EXPR_CROSS_SECTION_REQUIRED"));
    }
    let len = validate_series_inputs(dag, inputs)?;
    let columns = plan_vector_columns(dag, len, 1)?;
    let mut values: Vec<Vec<Option<Decimal>>> = Vec::with_capacity(dag.instructions.len());
    for (index, inst) in dag.instructions.iter().enumerate() {
        let col = match inst {
            Instruction::Input(name) => {
                let col = &inputs[name];
                for cell in col {
                    validate_cell(cell)?;
                }
                col.clone()
            }
            Instruction::Constant(val) => vec![Some(val.clone()); len],
            Instruction::Compare { op, lhs, rhs } => values[*lhs]
                .iter()
                .zip(&values[*rhs])
                .map(|(a, b)| compare_cell(*op, a, b))
                .collect(),
            Instruction::Op { kernel, inputs, .. } => {
                let args: Vec<Vec<Option<Decimal>>> = inputs
                    .iter()
                    .enumerate()
                    .map(|(position, &id)| {
                        columns.argument(index, inputs, position, &mut values[id])
                    })
                    .collect();
                match pages.get_mut(&index) {
                    Some(page) => page.evaluate(&args),
                    None => VectorKernel::evaluate(kernel, &args),
                }
                .map_err(map_op_error)?
            }
            Instruction::Lead { input, offset } => {
                let src = &values[*input];
                let shift = offset.get();
                (0..len)
                    .map(|i| src.get(i.saturating_add(shift)).cloned().flatten())
                    .collect()
            }
        };
        values.push(col);
        columns.release(&mut values, index);
    }
    normalize_column(dag, values.swap_remove(dag.output))
}

fn cross_section_operand<'a>(
    values: impl Iterator<Item = &'a Option<Decimal>>,
    membership: Option<&[bool]>,
) -> Vec<Option<Decimal>> {
    match membership {
        Some(members) => values
            .zip(members)
            .map(|(value, &is_member)| if is_member { value.clone() } else { None })
            .collect(),
        None => values.cloned().collect(),
    }
}

pub(crate) fn evaluate_panel(
    dag: &CompiledDag,
    instruments: &[BTreeMap<String, Vec<Option<Decimal>>>],
    membership: Option<&[Vec<bool>]>,
) -> Result<Vec<Vec<Option<Decimal>>>> {
    let n = instruments.len();
    if n == 0 {
        if membership.is_some_and(|rows| !rows.is_empty()) {
            return Err(err("FACTOR_EXPR_INPUT_LENGTH_MISMATCH"));
        }
        return Ok(Vec::new());
    }
    let mut expected_len: Option<usize> = None;
    for series in instruments {
        let len = validate_series_inputs(dag, series)?;
        match expected_len {
            None => expected_len = Some(len),
            Some(existing) if existing != len => {
                return Err(err("FACTOR_EXPR_INPUT_LENGTH_MISMATCH"));
            }
            Some(_) => {}
        }
    }
    let len = expected_len.unwrap_or(0);
    if membership.is_some_and(|rows| rows.len() != len || rows.iter().any(|row| row.len() != n)) {
        return Err(err("FACTOR_EXPR_INPUT_LENGTH_MISMATCH"));
    }
    let columns = plan_vector_columns(dag, len, n)?;

    let mut values: Vec<Vec<Vec<Option<Decimal>>>> = Vec::with_capacity(dag.instructions.len());
    for (index, inst) in dag.instructions.iter().enumerate() {
        let panel = match inst {
            Instruction::Input(name) => {
                let mut out = Vec::with_capacity(n);
                for series in instruments {
                    let col = &series[name];
                    for cell in col {
                        validate_cell(cell)?;
                    }
                    out.push(col.clone());
                }
                out
            }
            Instruction::Constant(val) => vec![vec![Some(val.clone()); len]; n],
            Instruction::Compare { op, lhs, rhs } => (0..n)
                .map(|inst_idx| {
                    values[*lhs][inst_idx]
                        .iter()
                        .zip(&values[*rhs][inst_idx])
                        .map(|(a, b)| compare_cell(*op, a, b))
                        .collect()
                })
                .collect(),
            Instruction::Lead { input, offset } => {
                let shift = offset.get();
                (0..n)
                    .map(|inst_idx| {
                        let src = &values[*input][inst_idx];
                        (0..len)
                            .map(|t| src.get(t.saturating_add(shift)).cloned().flatten())
                            .collect()
                    })
                    .collect()
            }
            Instruction::Op { kernel, inputs, .. } => {
                if kernel.operator().spec().shape == ExecutionShape::CrossSection {
                    let mut out = vec![vec![None; len]; n];
                    for t in 0..len {
                        let members = membership.map(|rows| rows[t].as_slice());
                        let plane_args: Vec<Vec<Option<Decimal>>> = inputs
                            .iter()
                            .map(|&id| {
                                cross_section_operand(
                                    values[id].iter().map(|column| &column[t]),
                                    members,
                                )
                            })
                            .collect();
                        let plane_out =
                            VectorKernel::evaluate(kernel, &plane_args).map_err(map_op_error)?;
                        for (inst_idx, cell) in plane_out.into_iter().enumerate() {
                            out[inst_idx][t] = cell;
                        }
                    }
                    out
                } else {
                    (0..n)
                        .map(|inst_idx| {
                            let args: Vec<Vec<Option<Decimal>>> = inputs
                                .iter()
                                .enumerate()
                                .map(|(position, &id)| {
                                    columns.argument(
                                        index,
                                        inputs,
                                        position,
                                        &mut values[id][inst_idx],
                                    )
                                })
                                .collect();
                            VectorKernel::evaluate(kernel, &args).map_err(map_op_error)
                        })
                        .collect::<Result<Vec<_>>>()?
                }
            }
        };
        values.push(panel);
        columns.release(&mut values, index);
    }

    let raw = values.swap_remove(dag.output);
    let mut normalized = Vec::with_capacity(n);
    for col in raw {
        normalized.push(normalize_column(dag, col)?);
    }
    Ok(normalized)
}

fn validate_series_inputs(
    dag: &CompiledDag,
    inputs: &BTreeMap<String, Vec<Option<Decimal>>>,
) -> Result<usize> {
    if dag.inputs.is_empty() {
        let mut len: Option<usize> = None;
        for col in inputs.values() {
            match len {
                None => len = Some(col.len()),
                Some(existing) if existing != col.len() => {
                    return Err(err("FACTOR_EXPR_INPUT_LENGTH_MISMATCH"));
                }
                Some(_) => {}
            }
        }
        return Ok(len.unwrap_or(0));
    }
    let mut len: Option<usize> = None;
    for field in &dag.inputs {
        let col = inputs
            .get(field)
            .ok_or_else(|| err("FACTOR_EXPR_MISSING_INPUT"))?;
        match len {
            None => len = Some(col.len()),
            Some(existing) if existing != col.len() => {
                return Err(err("FACTOR_EXPR_INPUT_LENGTH_MISMATCH"));
            }
            Some(_) => {}
        }
    }
    Ok(len.unwrap_or(0))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DagState {
    pub fingerprint: String,
    pub step_count: u64,
    pub operator_states: Vec<Columns>,
    composition_precision: bool,
}

impl DagState {
    pub fn to_record(&self) -> Value {
        json!({
            "schema_version": if self.composition_precision { 2 } else { 1 },
            "fingerprint": self.fingerprint,
            "step_count": self.step_count,
            "operator_states": columns_list_to_json(&self.operator_states, self.composition_precision),
        })
    }

    pub fn from_record(value: &Value) -> Result<Self> {
        let composition_precision = state_precision(value)?;
        object(
            value,
            &[
                "schema_version",
                "fingerprint",
                "step_count",
                "operator_states",
            ],
        )?;
        let fingerprint = value["fingerprint"]
            .as_str()
            .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or_else(|| err("FACTOR_EXPR_STATE_BINDING"))?
            .to_owned();
        let step_count = value["step_count"]
            .as_u64()
            .ok_or_else(|| err("FACTOR_EXPR_STATE_POSITION"))?;
        let mut remaining = MAX_CELLS;
        let operator_states = columns_list_from_json(
            &value["operator_states"],
            composition_precision,
            &mut remaining,
        )?;
        Ok(Self {
            fingerprint,
            step_count,
            operator_states,
            composition_precision,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PanelDagState {
    pub fingerprint: String,
    pub instrument_count: usize,
    pub step_count: u64,
    pub instrument_states: Vec<Vec<Columns>>,
    composition_precision: bool,
}

impl PanelDagState {
    pub fn to_record(&self) -> Value {
        json!({
            "schema_version": if self.composition_precision { 2 } else { 1 },
            "fingerprint": self.fingerprint,
            "instrument_count": self.instrument_count,
            "step_count": self.step_count,
            "instrument_states": self.instrument_states.iter().map(|s| columns_list_to_json(s, self.composition_precision)).collect::<Vec<_>>(),
        })
    }

    pub fn from_record(value: &Value) -> Result<Self> {
        let composition_precision = state_precision(value)?;
        object(
            value,
            &[
                "schema_version",
                "fingerprint",
                "instrument_count",
                "step_count",
                "instrument_states",
            ],
        )?;
        let fingerprint = value["fingerprint"]
            .as_str()
            .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or_else(|| err("FACTOR_EXPR_STATE_BINDING"))?
            .to_owned();
        let instrument_count = value["instrument_count"]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .ok_or_else(|| err("FACTOR_EXPR_STATE_LAYOUT"))?;
        let step_count = value["step_count"]
            .as_u64()
            .ok_or_else(|| err("FACTOR_EXPR_STATE_POSITION"))?;
        let raw_list = value["instrument_states"]
            .as_array()
            .filter(|a| a.len() == instrument_count)
            .ok_or_else(|| err("FACTOR_EXPR_STATE_LAYOUT"))?;
        let mut instrument_states = Vec::with_capacity(instrument_count);
        let mut remaining = MAX_CELLS;
        for item in raw_list {
            instrument_states.push(columns_list_from_json(
                item,
                composition_precision,
                &mut remaining,
            )?);
        }
        Ok(Self {
            fingerprint,
            instrument_count,
            step_count,
            instrument_states,
            composition_precision,
        })
    }
}

fn state_precision(value: &Value) -> Result<bool> {
    let (is_composition, limit) = match value["schema_version"].as_u64() {
        Some(1) => (false, MAX_STATE_RECORD_BYTES),
        Some(2) => (true, MAX_COMPOSITION_STATE_RECORD_BYTES),
        _ => return Err(err("FACTOR_EXPR_STATE_VERSION")),
    };
    onlyalpha_json::measure(value, limit).map_err(|_| err("FACTOR_EXPR_STATE_BUDGET"))?;
    Ok(is_composition)
}

fn encode_state_decimal(d: &Decimal, composition: bool) -> String {
    let (coefficient, scale) = d.as_bigint_and_exponent();
    if composition && scale != 0 {
        return format!("{coefficient}e{}", -i128::from(scale));
    }
    if scale.unsigned_abs() <= 64 {
        d.to_plain_string()
    } else {
        d.to_scientific_notation()
    }
}

fn columns_list_to_json(states: &[Columns], composition: bool) -> Value {
    Value::Array(
        states
            .iter()
            .map(|cols| {
                Value::Array(
                    cols.iter()
                        .map(|col| {
                            Value::Array(
                                col.iter()
                                    .map(|cell| match cell {
                                        None => Value::Null,
                                        Some(d) => {
                                            Value::String(encode_state_decimal(d, composition))
                                        }
                                    })
                                    .collect(),
                            )
                        })
                        .collect(),
                )
            })
            .collect(),
    )
}

fn columns_list_from_json(
    value: &Value,
    composition: bool,
    remaining: &mut usize,
) -> Result<Vec<Columns>> {
    let list = value
        .as_array()
        .ok_or_else(|| err("FACTOR_EXPR_STATE_LAYOUT"))?;
    let mut states = Vec::with_capacity(list.len());
    for op_state in list {
        let cols_raw = op_state
            .as_array()
            .ok_or_else(|| err("FACTOR_EXPR_STATE_LAYOUT"))?;
        let mut cols = Vec::with_capacity(cols_raw.len());
        for col_raw in cols_raw {
            let cells_raw = col_raw
                .as_array()
                .ok_or_else(|| err("FACTOR_EXPR_STATE_LAYOUT"))?;
            if composition {
                *remaining = remaining
                    .checked_sub(cells_raw.len())
                    .ok_or_else(|| err("FACTOR_EXPR_STATE_BUDGET"))?;
            }
            let mut col = Vec::with_capacity(cells_raw.len());
            for cell_raw in cells_raw {
                if cell_raw.is_null() {
                    col.push(None);
                } else {
                    let s = cell_raw
                        .as_str()
                        .ok_or_else(|| err("FACTOR_EXPR_STATE_DECIMAL"))?;
                    if s.len() > 512 {
                        return Err(err("FACTOR_EXPR_NUMERIC_BUDGET"));
                    }
                    let d = Decimal::from_str(s).map_err(|_| err("FACTOR_EXPR_STATE_DECIMAL"))?;
                    let scale_limit = if composition {
                        MAX_COMPOSITION_SCALE
                    } else {
                        MAX_INPUT_SCALE
                    };
                    if d.as_bigint_and_exponent().1.unsigned_abs() > scale_limit as u64
                        || d.digits() > MAX_INPUT_DIGITS
                    {
                        return Err(err("FACTOR_EXPR_NUMERIC_BUDGET"));
                    }
                    col.push(Some(d));
                }
            }
            cols.push(col);
        }
        states.push(cols);
    }
    Ok(states)
}

#[derive(Clone, Debug)]
pub struct EventExecutor {
    dag: Arc<CompiledDag>,
    streams: Vec<Option<Stream>>,
    normalizer: Stream,
    step_count: u64,
}

impl EventExecutor {
    pub(crate) fn new(dag: Arc<CompiledDag>) -> Result<Self> {
        if dag.has_cross_section {
            return Err(err("FACTOR_EXPR_CROSS_SECTION_REQUIRED"));
        }
        let mut streams = Vec::with_capacity(dag.instructions.len());
        for inst in &dag.instructions {
            match inst {
                Instruction::Op { kernel, .. } => {
                    streams.push(Some(Stream::new(kernel.clone()).map_err(map_op_error)?));
                }
                Instruction::Lead { .. } => return Err(err("FACTOR_EXPR_LOOKAHEAD_FORBIDDEN")),
                Instruction::Input(_) | Instruction::Constant(_) | Instruction::Compare { .. } => {
                    streams.push(None);
                }
            }
        }
        let normalizer = Stream::new(normalize_kernel()?).map_err(map_op_error)?;
        Ok(Self {
            dag,
            streams,
            normalizer,
            step_count: 0,
        })
    }

    pub fn fingerprint(&self) -> &str {
        &self.dag.fingerprint
    }

    pub fn step_count(&self) -> u64 {
        self.step_count
    }

    pub fn step(&mut self, inputs: &BTreeMap<String, Option<Decimal>>) -> Result<Option<Decimal>> {
        let next = self
            .step_count
            .checked_add(1)
            .ok_or_else(|| err("FACTOR_EXPR_POSITION_OVERFLOW"))?;
        for field in &self.dag.inputs {
            let cell = inputs
                .get(field)
                .ok_or_else(|| err("FACTOR_EXPR_MISSING_INPUT"))?;
            validate_cell(cell)?;
        }
        let mut pending = Vec::with_capacity(self.streams.len());
        let mut cells: Vec<Option<Decimal>> = Vec::with_capacity(self.dag.instructions.len());
        for (inst, stream) in self.dag.instructions.iter().zip(&mut self.streams) {
            let cell = match inst {
                Instruction::Input(name) => inputs[name].clone(),
                Instruction::Constant(val) => Some(val.clone()),
                Instruction::Compare { op, lhs, rhs } => {
                    compare_cell(*op, &cells[*lhs], &cells[*rhs])
                }
                Instruction::Op { inputs, .. } => {
                    let args: Vec<Option<Decimal>> =
                        inputs.iter().map(|&id| cells[id].clone()).collect();
                    let step = stream
                        .as_mut()
                        .expect("op node has stream")
                        .prepare_step(&args)
                        .map_err(map_op_error)?;
                    let out = step.output().clone();
                    pending.push(step);
                    out
                }
                Instruction::Lead { .. } => return Err(err("FACTOR_EXPR_LOOKAHEAD_FORBIDDEN")),
            };
            cells.push(cell);
        }
        let out = normalize_event(
            &self.dag,
            &self.normalizer,
            cells.swap_remove(self.dag.output),
        )?;
        for step in pending {
            step.commit();
        }
        self.step_count = next;
        Ok(out)
    }

    pub fn capture_state(&self) -> DagState {
        let operator_states = self
            .streams
            .iter()
            .filter_map(|s| s.as_ref().map(EventKernel::capture_state))
            .collect();
        DagState {
            fingerprint: self.dag.fingerprint.clone(),
            step_count: self.step_count,
            operator_states,
            composition_precision: self.dag.composition_precision,
        }
    }

    pub fn restore_state(&mut self, state: DagState) -> Result<()> {
        if state.fingerprint != self.dag.fingerprint
            || state.composition_precision != self.dag.composition_precision
        {
            return Err(err("FACTOR_EXPR_STATE_BINDING"));
        }
        let expected = self.streams.iter().filter(|s| s.is_some()).count();
        if state.operator_states.len() != expected {
            return Err(err("FACTOR_EXPR_STATE_LAYOUT"));
        }
        let fresh = Self::new(self.dag.clone())?;
        let mut candidate = fresh.streams;
        let mut iter = state.operator_states.into_iter();
        for stream in candidate.iter_mut().flatten() {
            let cols = iter.next().expect("checked length");
            restore_stream_at(stream, cols, state.step_count)?;
        }
        self.streams = candidate;
        self.step_count = state.step_count;
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct PanelEventExecutor {
    dag: Arc<CompiledDag>,
    instrument_count: usize,
    /// Per instrument, one `Option<Stream>` per instruction (only populated for `TimeSeries` ops).
    streams: Vec<Vec<Option<Stream>>>,
    cross_section_streams: Vec<Option<CrossSectionStream>>,
    normalizer: Stream,
    step_count: u64,
}

impl PanelEventExecutor {
    pub(crate) fn new(dag: Arc<CompiledDag>, instrument_count: usize) -> Result<Self> {
        if instrument_count == 0 {
            return Err(err("FACTOR_EXPR_INVALID_INPUTS"));
        }
        let total_nodes = instrument_count
            .checked_mul(dag.instructions.len().max(1))
            .ok_or_else(|| err("FACTOR_EXPR_RESOURCE_BUDGET"))?;
        let total_state_cells = instrument_count
            .checked_mul(dag.budget.max_state_cells.max(1))
            .ok_or_else(|| err("FACTOR_EXPR_RESOURCE_BUDGET"))?;
        let total_work = instrument_count
            .checked_mul(dag.budget.work_per_row.max(1))
            .ok_or_else(|| err("FACTOR_EXPR_RESOURCE_BUDGET"))?;
        if instrument_count > MAX_CELLS
            || total_nodes > MAX_CELLS
            || total_state_cells > MAX_CELLS
            || total_work > MAX_WINDOW_WORK
        {
            return Err(err("FACTOR_EXPR_RESOURCE_BUDGET"));
        }
        let mut template = Vec::with_capacity(dag.instructions.len());
        let mut cross_section_streams = Vec::with_capacity(dag.instructions.len());
        for inst in &dag.instructions {
            let (series, plane) = match inst {
                Instruction::Op { kernel, .. } if kernel.operator().is_cross_section() => (
                    None,
                    Some(
                        CrossSectionStream::new(kernel.clone(), instrument_count)
                            .map_err(map_op_error)?,
                    ),
                ),
                Instruction::Op { kernel, .. } => (
                    Some(Stream::new(kernel.clone()).map_err(map_op_error)?),
                    None,
                ),
                Instruction::Lead { .. } => return Err(err("FACTOR_EXPR_LOOKAHEAD_FORBIDDEN")),
                _ => (None, None),
            };
            template.push(series);
            cross_section_streams.push(plane);
        }
        let streams = vec![template; instrument_count];
        let normalizer = Stream::new(normalize_kernel()?).map_err(map_op_error)?;
        Ok(Self {
            dag,
            instrument_count,
            streams,
            cross_section_streams,
            normalizer,
            step_count: 0,
        })
    }

    pub fn fingerprint(&self) -> &str {
        &self.dag.fingerprint
    }

    pub fn instrument_count(&self) -> usize {
        self.instrument_count
    }

    pub fn step_count(&self) -> u64 {
        self.step_count
    }

    pub fn step(
        &mut self,
        cohort: &[BTreeMap<String, Option<Decimal>>],
    ) -> Result<Vec<Option<Decimal>>> {
        self.step_inner(cohort, None, true)
    }

    /// 按当期成员进行截面取样；行宽不符时保持状态和步数。
    pub fn step_with_membership(
        &mut self,
        cohort: &[BTreeMap<String, Option<Decimal>>],
        membership: &[bool],
    ) -> Result<Vec<Option<Decimal>>> {
        self.step_inner(cohort, Some(membership), true)
    }

    /// Advance the market timeline when membership is unproven. Cross-section instructions
    /// emit unavailable values, and downstream rolling operations see a missing observation.
    pub fn step_without_cross_section(
        &mut self,
        cohort: &[BTreeMap<String, Option<Decimal>>],
    ) -> Result<Vec<Option<Decimal>>> {
        self.step_inner(cohort, None, false)
    }

    fn step_inner(
        &mut self,
        cohort: &[BTreeMap<String, Option<Decimal>>],
        membership: Option<&[bool]>,
        cross_section_available: bool,
    ) -> Result<Vec<Option<Decimal>>> {
        if cohort.len() != self.instrument_count
            || membership.is_some_and(|members| members.len() != self.instrument_count)
        {
            return Err(err("FACTOR_EXPR_INPUT_LENGTH_MISMATCH"));
        }
        let next = self
            .step_count
            .checked_add(1)
            .ok_or_else(|| err("FACTOR_EXPR_POSITION_OVERFLOW"))?;
        for inputs in cohort {
            for field in &self.dag.inputs {
                let cell = inputs
                    .get(field)
                    .ok_or_else(|| err("FACTOR_EXPR_MISSING_INPUT"))?;
                validate_cell(cell)?;
            }
        }
        let n = self.instrument_count;
        let mut per_instrument: Vec<_> = self
            .streams
            .iter_mut()
            .map(|streams| streams.iter_mut())
            .collect();
        let mut pending = Vec::new();
        // `cells[node_idx][inst_idx]`
        let mut cells: Vec<Vec<Option<Decimal>>> = Vec::with_capacity(self.dag.instructions.len());
        let mut unavailable: Vec<bool> = Vec::with_capacity(self.dag.instructions.len());
        for (idx, inst) in self.dag.instructions.iter().enumerate() {
            let op_streams: Vec<_> = per_instrument
                .iter_mut()
                .map(|stream| stream.next().expect("DAG streams are aligned"))
                .collect();
            let unavailable_here = !cross_section_available
                && match inst {
                    Instruction::Op { inputs, .. } => {
                        self.cross_section_streams[idx].is_some()
                            || inputs.iter().any(|&input| unavailable[input])
                    }
                    Instruction::Compare { lhs, rhs, .. } => unavailable[*lhs] || unavailable[*rhs],
                    _ => false,
                };
            let plane = match inst {
                Instruction::Input(name) => cohort.iter().map(|m| m[name].clone()).collect(),
                Instruction::Constant(val) => vec![Some(val.clone()); n],
                Instruction::Compare { op, lhs, rhs } => (0..n)
                    .map(|i| compare_cell(*op, &cells[*lhs][i], &cells[*rhs][i]))
                    .collect(),
                Instruction::Lead { .. } => return Err(err("FACTOR_EXPR_LOOKAHEAD_FORBIDDEN")),
                Instruction::Op { inputs, .. } => {
                    if let Some(stream) = &mut self.cross_section_streams[idx] {
                        if unavailable_here {
                            vec![None; n]
                        } else {
                            let plane_args: Vec<Vec<Option<Decimal>>> = inputs
                                .iter()
                                .map(|&id| cross_section_operand(cells[id].iter(), membership))
                                .collect();
                            EventKernel::step(stream, &plane_args).map_err(map_op_error)?
                        }
                    } else {
                        let mut out = Vec::with_capacity(n);
                        for (inst_idx, stream) in op_streams.into_iter().enumerate() {
                            let args: Vec<Option<Decimal>> = inputs
                                .iter()
                                .map(|&id| {
                                    if unavailable_here {
                                        None
                                    } else {
                                        cells[id][inst_idx].clone()
                                    }
                                })
                                .collect();
                            let step = stream
                                .as_mut()
                                .expect("time-series op has stream")
                                .prepare_step(&args)
                                .map_err(map_op_error)?;
                            out.push(step.output().clone());
                            pending.push(step);
                        }
                        out
                    }
                }
            };
            cells.push(if unavailable_here {
                vec![None; n]
            } else {
                plane
            });
            unavailable.push(unavailable_here);
        }
        let out = cells
            .swap_remove(self.dag.output)
            .into_iter()
            .map(|cell| normalize_event(&self.dag, &self.normalizer, cell))
            .collect::<Result<Vec<_>>>()?;
        for step in pending {
            step.commit();
        }
        self.step_count = next;
        Ok(out)
    }

    pub fn capture_state(&self) -> PanelDagState {
        let instrument_states = self
            .streams
            .iter()
            .map(|inst_streams| {
                inst_streams
                    .iter()
                    .filter_map(|s| s.as_ref().map(EventKernel::capture_state))
                    .collect()
            })
            .collect();
        PanelDagState {
            fingerprint: self.dag.fingerprint.clone(),
            instrument_count: self.instrument_count,
            step_count: self.step_count,
            instrument_states,
            composition_precision: self.dag.composition_precision,
        }
    }

    pub fn restore_state(&mut self, state: PanelDagState) -> Result<()> {
        if state.fingerprint != self.dag.fingerprint
            || state.composition_precision != self.dag.composition_precision
        {
            return Err(err("FACTOR_EXPR_STATE_BINDING"));
        }
        if state.instrument_count != self.instrument_count
            || state.instrument_states.len() != self.instrument_count
        {
            return Err(err("FACTOR_EXPR_STATE_LAYOUT"));
        }
        let expected_ops = self.streams[0].iter().filter(|s| s.is_some()).count();
        let fresh = Self::new(self.dag.clone(), self.instrument_count)?;
        let mut candidate = fresh.streams;
        for (inst_streams, raw_ops) in candidate.iter_mut().zip(state.instrument_states) {
            if raw_ops.len() != expected_ops {
                return Err(err("FACTOR_EXPR_STATE_LAYOUT"));
            }
            let mut iter = raw_ops.into_iter();
            for stream in inst_streams.iter_mut().flatten() {
                let cols = iter.next().expect("checked length");
                restore_stream_at(stream, cols, state.step_count)?;
            }
        }
        self.streams = candidate;
        self.step_count = state.step_count;
        Ok(())
    }
}
