//! Whole-fill BACKTEST only. The historical maps remain complete. The live
//! commitments are the disjoint future order and not-yet-mature instruction sets.
use crate::model::*;
use onlyalpha_domain::{
    base::OnlyDomainModel, execution::OnlyOrderSnapshot, execution_history::ExecutionHistory,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

// 版本 1 的现金输入至少含 955 字节的必需键、引号和冒号（含一个交易时段）
// 以及两个 64 位指纹。容器括号、字符串或布尔值各至少占两字节。单个数字
// 可与同一对象内的逗号配对，每个必需对象都至少有一个非数字值。唯一的数字
// 数组 weekend_days 为首元素多留一字节。按规范化后的输入再检查实际大小。
const INPUT_NODES: usize = (CASH_INPUT_BYTES - 955 - 128).div_ceil(2);
// 初始状态含输入以外的 24 个节点。一次成熟记录包括外层对象、请求的 5 个
// 节点和结果的 36 个节点，另加每条转换 3 个节点。每个轴只转换一次。
const SLOT_NODES: usize = INPUT_NODES + 24 + AXES.len() * (1 + 5 + 36 + 3);
// SINS-, 64 digits, two quotes, a colon and an optional comma.
const SLOT_BYTES: usize = STATE_BYTES + 73;

#[derive(Clone, Copy)]
struct CheckpointCost {
    bytes: usize,
    nodes: usize,
}

impl CheckpointCost {
    fn member(self, id: &str, value: &Value, comma: bool, limit: usize) -> Result<Self, Error> {
        let (bytes, nodes) = measure(value, limit, 2)?;
        let overhead = onlyalpha_json::compact_len(&json!(id)) + 1 + usize::from(comma);
        Ok(Self {
            bytes: self
                .bytes
                .checked_add(bytes + overhead)
                .ok_or_else(overflow)?,
            nodes: self.nodes.checked_add(nodes).ok_or_else(overflow)?,
        })
    }

    fn reserve(self, slots: usize, capacity: usize) -> Result<(), Error> {
        limit("SLOTS", capacity, slots)?;
        let bytes = slots.checked_mul(SLOT_BYTES).ok_or_else(overflow)?;
        let nodes = slots.checked_mul(SLOT_NODES).ok_or_else(overflow)?;
        self.bytes.checked_add(bytes).ok_or_else(overflow)?;
        self.nodes.checked_add(nodes).ok_or_else(overflow)?;
        Ok(())
    }
}

fn overflow() -> Error {
    err("SETTLEMENT_SEQUENCE_EXHAUSTED")
}

fn limit(resource: &str, available: usize, required: usize) -> Result<(), Error> {
    if required > available {
        return Err(Error(format!(
            "SETTLEMENT_TECHNICAL_{resource} {available} {required}"
        )));
    }
    Ok(())
}

#[derive(Clone)]
pub(super) struct Finite {
    history: ExecutionHistory,
    // The fixed portion contains the envelope, every order and completed states.
    // Future and pending states each reserve one worst-case slot until finality.
    fixed: CheckpointCost,
    pub(super) future: BTreeSet<String>,
    pub(super) pending: BTreeSet<String>,
    pub(super) released: BTreeMap<String, String>,
    pub(super) trades: BTreeMap<String, String>,
    references: BTreeSet<String>,
    sources: BTreeSet<String>,
    policies: BTreeMap<Vec<u8>, String>,
    calendars: BTreeMap<Vec<u8>, String>,
}

impl Finite {
    // 只有两个索引随历史增长。固定字段与本实例匹配后，再按实际深度计量各条原件。
    pub(super) fn check_checkpoint(v: &Value) -> Result<(), Error> {
        let orders = v["orders"]
            .as_object()
            .ok_or_else(|| err("SETTLEMENT_CHECKPOINT_ORDERS"))?;
        let rows = v["instructions"]
            .as_object()
            .filter(|rows| rows.len() <= orders.len())
            .ok_or_else(|| err("SETTLEMENT_CHECKPOINT_INSTRUCTIONS"))?;
        let envelope = json!({"schema_version":v["schema_version"],"config":v["config"],"capacity":v["capacity"],"orders":{},"instructions":{}});
        let (bytes, nodes) = measure(&envelope, CHECKPOINT_BYTES, 0)?;
        let mut cost = CheckpointCost { bytes, nodes };
        for (entries, limit) in [(orders, 2048), (rows, STATE_BYTES)] {
            for (index, (id, record)) in entries.iter().enumerate() {
                if id.len() > 256 {
                    return Err(err("SETTLEMENT_TEXT"));
                }
                cost = cost.member(id, record, index != 0, limit)?;
            }
        }
        Ok(())
    }

    pub(super) fn new(config: &Value, empty: &Value) -> Result<Self, Error> {
        let (bytes, nodes) = measure(empty, CHECKPOINT_BYTES, 0)?;
        Ok(Self {
            history: ExecutionHistory::new("SETTLEMENT", config),
            fixed: CheckpointCost { bytes, nodes },
            future: BTreeSet::new(),
            pending: BTreeSet::new(),
            released: BTreeMap::new(),
            trades: BTreeMap::new(),
            references: BTreeSet::new(),
            sources: BTreeSet::new(),
            policies: BTreeMap::new(),
            calendars: BTreeMap::new(),
        })
    }

    fn append(&mut self, record: Arc<Value>) -> Result<(), Error> {
        // The original Settlement format has no Runtime sequence. Execution
        // authenticates this causal link; never substitute local admission IDs.
        let next = self.history.len().checked_add(1).ok_or_else(overflow)?;
        let version = u64::try_from(next).map_err(|_| overflow())?;
        self.history
            .try_push(record, None, version)
            .map_err(|e| Error(format!("SETTLEMENT_HISTORY_{e:?}")))
    }

    pub(super) fn admit(
        &mut self,
        id: &str,
        order: Arc<Value>,
        capacity: usize,
        has_orders: bool,
    ) -> Result<(), Error> {
        if let Some(first) = self.history.get(0)
            && ["cluster", "revision", "instrument"]
                .into_iter()
                .any(|k| first["scope"][k] != order["scope"][k])
        {
            return Err(err("SETTLEMENT_FINITE_CASH_SCOPE"));
        }
        let slots = self
            .future
            .len()
            .checked_add(self.pending.len())
            .and_then(|n| n.checked_add(1))
            .ok_or_else(overflow)?;
        let fixed = self.fixed.member(id, &order, has_orders, 2048)?;
        fixed.reserve(slots, capacity)?;
        self.append(order)?;
        self.fixed = fixed;
        self.future.insert(id.into());
        Ok(())
    }

    pub(super) fn register(
        &mut self,
        id: &str,
        state: Arc<Value>,
        rows: &BTreeMap<String, Arc<Value>>,
    ) -> Result<(), Error> {
        let input = &state["instruction"]["input"];
        if input["schema_version"] != 1 {
            return Err(err("SETTLEMENT_FINITE_CASH_INSTRUCTION"));
        }
        // Cold replay recompiles the normalized input under the original bound.
        bounded(input, CASH_INPUT_BYTES)?;
        let order = text(&input["order"])?;
        if !self.future.contains(order) {
            return Err(err("SETTLEMENT_WHOLE_FILL_QUANTITY_OR_COUNT"));
        }
        let trade = text(&input["trade"])?;
        let reference = text(&input["provenance"]["reference"])?;
        let source = text(&input["provenance"]["instruction"])?;
        if self.trades.contains_key(trade)
            || self.references.contains(reference)
            || self.sources.contains(source)
        {
            return Err(err("SETTLEMENT_TRADE_OR_SOURCE_CONFLICT"));
        }
        let policy = version_key(&input["policy"], "id", "version");
        let calendar = version_key(&input["calendar"], "calendar_id", "calendar_version");
        if self
            .policies
            .get(&policy)
            .is_some_and(|key| rows[key]["instruction"]["input"]["policy"] != input["policy"])
        {
            return Err(err("SETTLEMENT_POLICY_VERSION_CONFLICT"));
        }
        if self
            .calendars
            .get(&calendar)
            .is_some_and(|key| rows[key]["instruction"]["input"]["calendar"] != input["calendar"])
        {
            return Err(err("SETTLEMENT_CALENDAR_VERSION_CONFLICT"));
        }
        let complete = state["status"] == "COMPLETED";
        let fixed = self.with_state(id, &state, rows.len())?;
        self.append(state.clone())?;
        self.fixed = fixed;
        self.future.remove(order);
        if !complete {
            self.pending.insert(id.into());
        }
        self.trades.insert(trade.into(), id.into());
        self.references.insert(reference.into());
        self.sources.insert(source.into());
        self.policies.entry(policy).or_insert_with(|| id.into());
        self.calendars.entry(calendar).or_insert_with(|| id.into());
        Ok(())
    }

    fn with_state(
        &self,
        id: &str,
        state: &Value,
        registered: usize,
    ) -> Result<CheckpointCost, Error> {
        let completed = registered
            .checked_sub(self.pending.len())
            .ok_or_else(overflow)?;
        let next = self.fixed.member(id, state, completed != 0, STATE_BYTES)?;
        limit("STATE_NODES", SLOT_NODES, next.nodes - self.fixed.nodes)?;
        limit("STATE_BYTES", SLOT_BYTES, next.bytes - self.fixed.bytes)?;
        Ok(if state["status"] == "COMPLETED" {
            next
        } else {
            self.fixed
        })
    }

    pub(super) fn mature(
        &mut self,
        id: &str,
        state: &Value,
        registered: usize,
    ) -> Result<(), Error> {
        if !self.pending.contains(id) {
            return Err(err("SETTLEMENT_MATURITY_PRECONDITION"));
        }
        let fixed = self.with_state(id, state, registered)?;
        let entry = state["maturities"]
            .as_array()
            .and_then(|items| items.last())
            .ok_or_else(|| err("SETTLEMENT_MATURITY_PRECONDITION"))?;
        self.append(Arc::new(entry.clone()))?;
        self.fixed = fixed;
        if state["status"] == "COMPLETED" {
            self.pending.remove(id);
        }
        Ok(())
    }

    pub(super) fn release(
        &mut self,
        snapshot: &OnlyOrderSnapshot,
        order: &Value,
    ) -> Result<(), Error> {
        let id = snapshot.order_id().value();
        check_order(snapshot, order)?;
        if !unfilled_terminal(snapshot) {
            return Err(err("SETTLEMENT_UNPROVEN_TERMINAL"));
        }
        let binding = digest(&snapshot.to_record());
        if let Some(old) = self.released.get(id) {
            return if old == &binding {
                Ok(())
            } else {
                Err(err("SETTLEMENT_TERMINAL_CONFLICT"))
            };
        }
        if !self.future.contains(id) {
            return Err(err("SETTLEMENT_TERMINAL_CONFLICT"));
        }
        // The original snapshot is owned by Order. It is required again on
        // restore, never inferred from a missing trade in this component.
        self.append(Arc::new(
            json!({"unfilled_order":id,"snapshot_digest":binding}),
        ))?;
        self.future.remove(id);
        self.released.insert(id.into(), binding);
        Ok(())
    }
}

pub(super) fn check_order(snapshot: &OnlyOrderSnapshot, order: &Value) -> Result<(), Error> {
    let scope = &order["scope"];
    let quantity = snapshot
        .quantity()
        .as_ref()
        .ok_or_else(|| err("SETTLEMENT_ORDER_BINDING_CONFLICT"))?;
    if order["order"] != snapshot.order_id().value()
        || scope["runtime"] != snapshot.runtime_id().value()
        || scope["account"] != snapshot.account_id().value()
        || scope["cluster"] != snapshot.cluster_id().value()
        || scope["instrument"] != snapshot.instrument_id().to_string()
        || scope["request"] != snapshot.request_id().value()
        || order["side"] != snapshot.side().as_str()
        || order["precision"] != quantity.precision()
        || number(&order["quantity"])? != number(&json!(quantity.value().to_string()))?
    {
        return Err(err("SETTLEMENT_ORDER_BINDING_CONFLICT"));
    }
    Ok(())
}

fn version_key(record: &Value, id: &str, version: &str) -> Vec<u8> {
    onlyalpha_json::compact_bytes(&json!([record[id], record[version]]))
}

pub(super) fn unfilled_terminal(snapshot: &OnlyOrderSnapshot) -> bool {
    snapshot.filled_quantity().value().is_zero()
        && match snapshot.status().as_str() {
            "CANCELLED" => snapshot.cancelled_at().is_some(),
            "REJECTED" => snapshot.rejected_at().is_some(),
            "EXPIRED" => snapshot.expired_at().is_some(),
            "FAILED" => snapshot.failed_at().is_some(),
            _ => false,
        }
}

#[cfg(test)]
#[path = "tests/finite_budget.rs"]
mod budget_tests;
