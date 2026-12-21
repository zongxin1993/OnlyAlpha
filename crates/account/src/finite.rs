//! checkpoint6 只保留一份 Position 配置及其连续原件。每次估值只推进到当时的版本。
use crate::{Manager, model::*};
use onlyalpha_domain::execution_history::CommandJournal;
use onlyalpha_json::{JsonLimits, compact_len};
use serde_json::{Value, json};
use std::borrow::Cow;

use onlyalpha_domain::execution_history::checkpoint_limits;
pub(crate) const MAX_COMMAND: usize = 16 << 10;
pub(crate) const ITEM_LIMITS: JsonLimits = checkpoint_limits(MAX_COMMAND);

pub(crate) fn check_item(value: &Value) -> Result<(), Error> {
    onlyalpha_json::check_encoding_limits(value, &ITEM_LIMITS)
        .and_then(|()| onlyalpha_json::validate_record(value))
        .map_err(|_| err("ACCOUNT_TECHNICAL_COMMAND_LIMIT"))
}

pub(crate) fn encode_item(value: &Value) -> Result<Vec<u8>, Error> {
    onlyalpha_json::encode(value, &ITEM_LIMITS)
        .and_then(|bytes| onlyalpha_json::validate_record(value).map(|()| bytes))
        .map_err(|_| err("ACCOUNT_TECHNICAL_COMMAND_LIMIT"))
}

// 活动与终态明细在检查点中仍是同一个对象，每笔预留只绑定一个订单。
pub(crate) fn check_reservation_index(
    active: usize,
    terminal: usize,
    orders: usize,
) -> Result<(), Error> {
    let total = active
        .checked_add(terminal)
        .ok_or_else(|| err("ACCOUNT_TECHNICAL_OVERFLOW"))?;
    if orders != total {
        return Err(err("ACCOUNT_RESERVATION_ORDER_CONFLICT"));
    }
    Ok(())
}

fn add_bytes(total: usize, amount: usize) -> Result<usize, Error> {
    total
        .checked_add(amount)
        .ok_or_else(|| err("ACCOUNT_TECHNICAL_OVERFLOW"))
}

/// 每个原件只在一个段中，单次顺序消费。按每个命令的完整长度为引用和增量预留
/// 一遍原文工作量；其余 63 遍留给嵌套 JSON 解析，所有段共用同一计数。
struct Originals<'a> {
    account: Vec<&'a Value>,
    position: PositionReplay<'a>,
}

fn commands<'a>(
    segments: &'a Value,
    component: &str,
    configuration: &str,
    work: &mut usize,
) -> Result<Vec<&'a Value>, Error> {
    let blocks = segments
        .as_array()
        .ok_or_else(|| err("ACCOUNT_HISTORY_SEGMENTS"))?;
    let mut items = Vec::new();
    let mut previous = &Value::Null;
    for (index, block) in blocks.iter().enumerate() {
        row(
            block,
            &[
                "component",
                "configuration",
                "segment",
                "first",
                "last",
                "previous",
                "record_bytes",
                "records",
                "digest",
            ],
        )?;
        let records = block["records"]
            .as_array()
            .filter(|rows| !rows.is_empty() && rows.len() <= 64)
            .ok_or_else(|| err("ACCOUNT_HISTORY_SEGMENT_SIZE"))?;
        fingerprint(&block["digest"])?;
        let last = items
            .len()
            .checked_add(records.len())
            .ok_or_else(|| err("ACCOUNT_TECHNICAL_OVERFLOW"))?;
        if block["component"] != component
            || block["configuration"] != configuration
            || block["segment"] != index + 1
            || block["first"] != items.len() + 1
            || block["last"] != last
            || &block["previous"] != previous
        {
            return Err(err("ACCOUNT_HISTORY_SEGMENT_CHAIN"));
        }
        items
            .try_reserve(records.len())
            .map_err(|_| err("ACCOUNT_HISTORY_ALLOCATION"))?;
        let mut bytes = 0usize;
        for record in records {
            let entry = record
                .as_array()
                .filter(|entry| entry.len() == 3 && entry[0].is_null() && entry[1].is_u64())
                .ok_or_else(|| err("ACCOUNT_HISTORY_RECORD"))?;
            let size = onlyalpha_json::measure(&entry[2], MAX_COMMAND)
                .map_err(|_| err("ACCOUNT_TECHNICAL_COMMAND_BYTES"))?;
            bytes = add_bytes(bytes, size)?;
            *work = work
                .checked_sub(size)
                .ok_or_else(|| err("ACCOUNT_TECHNICAL_REFERENCE_WORK"))?;
            items.push(&entry[2]);
        }
        if block["record_bytes"] != bytes || bytes > 1 << 20 {
            return Err(err("ACCOUNT_HISTORY_SEGMENT_SIZE"));
        }
        let unsigned = onlyalpha_json::compact_without_root_member(block, "digest")
            .map_err(|_| err("ACCOUNT_HISTORY_ENCODING"))?;
        if block["digest"] != digest(&unsigned) {
            return Err(err("ACCOUNT_HISTORY_SEGMENT_DIGEST"));
        }
        previous = &block["digest"];
    }
    Ok(items)
}

impl<'a> Originals<'a> {
    fn checked(record: &'a Value, config: &Value) -> Result<Self, Error> {
        let mut work = compact_len(record);
        let account = commands(&record["segments"], "ACCOUNT", &hash(config), &mut work)?;
        let last = record["segments"]
            .as_array()
            .and_then(|blocks| blocks.last());
        if &record["head"] != last.map_or(&Value::Null, |block| &block["digest"]) {
            return Err(err("ACCOUNT_HISTORY_HEAD"));
        }
        if record["state"]["receipts"]
            .as_object()
            .is_none_or(|receipts| receipts.len() != account.len())
        {
            return Err(err("ACCOUNT_CHECKPOINT_RECEIPTS"));
        }
        let positions = record["positions"]
            .as_object()
            .ok_or_else(|| err("ACCOUNT_POSITION_DICTIONARY"))?;
        let configuration = text(&config["position_configuration"])?;
        let mut position = PositionReplay::default();
        if !positions.is_empty() {
            let entry = positions
                .get(configuration)
                .filter(|_| positions.len() == 1)
                .ok_or_else(|| err("ACCOUNT_POSITION_DICTIONARY"))?;
            row(entry, &["config", "segments", "last", "prefix"])?;
            fingerprint(&entry["prefix"])?;
            if onlyalpha_json::measure(&entry["config"], MAX_COMMAND).is_err()
                || hash(&entry["config"]) != configuration
            {
                return Err(err("ACCOUNT_POSITION_CONFIGURATION"));
            }
            position.commands = commands(&entry["segments"], "POSITION", configuration, &mut work)?;
            if entry["last"] != position.commands.len() {
                return Err(err("ACCOUNT_POSITION_COVERAGE"));
            }
            position.owner = Some(
                onlyalpha_position::Manager::new_finite_cash(entry["config"].clone())
                    .map_err(|e| Error(e.to_string()))?,
            );
        }
        // 分配重建状态之前先排除悬空、越界和无主原件。重复原命令可指向已核验的历史版本。
        let mut coverage = None;
        for command in &account {
            if command["op"] == "VALUATION" {
                let payload = &command["payload"];
                row(payload, &["position_ref", "intent"])?;
                let reference = &payload["position_ref"];
                row(
                    reference,
                    &[
                        "configuration",
                        "first",
                        "last",
                        "state_version",
                        "prefix",
                        "trade_lineage",
                        "checkpoint",
                    ],
                )?;
                let last = usize::try_from(uint(&reference["last"])?)
                    .map_err(|_| err("ACCOUNT_POSITION_COVERAGE"))?;
                for field in ["prefix", "trade_lineage", "checkpoint"] {
                    fingerprint(&reference[field])?;
                }
                if position.owner.is_none()
                    || last > position.commands.len()
                    || reference["configuration"] != configuration
                    || reference["first"] != usize::from(last > 0)
                    || reference["state_version"] != last
                    || reference["checkpoint"] != payload["intent"]["position_evidence"]
                {
                    return Err(err("ACCOUNT_POSITION_REFERENCE"));
                }
                coverage = Some(coverage.map_or(last, |seen: usize| seen.max(last)));
            }
        }
        if coverage != position.owner.as_ref().map(|_| position.commands.len()) {
            return Err(err("ACCOUNT_POSITION_COVERAGE"));
        }
        Ok(Self { account, position })
    }
}

#[derive(Default)]
pub(crate) struct PositionReplay<'a> {
    owner: Option<onlyalpha_position::Manager>,
    commands: Vec<&'a Value>,
    consumed: usize,
}

impl<'a> PositionReplay<'a> {
    pub(crate) fn for_performance(record: &'a Value, config: &Value) -> Result<Self, Error> {
        Ok(Originals::checked(record, config)?.position)
    }
    pub(crate) fn apply(
        &mut self,
        candidate: &mut Manager,
        command: &Value,
    ) -> Result<Outcome, Error> {
        if command["op"] != "VALUATION" || candidate.checkpoint_version != 6 {
            return candidate.apply_inner(command);
        }
        let payload = &command["payload"];
        let intent = &payload["intent"];
        let alias = key("valuation", text(&intent["valuation"])?);
        if candidate.state.semantic.get(&alias).is_some() {
            // 仅允许原语义完全相同的重复记录，不能回退已消费的仓位游标。
            let outcome = candidate.apply_inner(command)?;
            if outcome.status != Status::Duplicate {
                return Err(err("ACCOUNT_POSITION_REFERENCE_CONFLICT"));
            }
            return Ok(outcome);
        }
        let owner = self
            .owner
            .as_mut()
            .ok_or_else(|| err("ACCOUNT_POSITION_DICTIONARY"))?;
        let last = usize::try_from(uint(&payload["position_ref"]["last"])?)
            .map_err(|_| err("ACCOUNT_POSITION_COVERAGE"))?;
        let delta = self
            .commands
            .get(self.consumed..last)
            .ok_or_else(|| err("ACCOUNT_POSITION_COVERAGE"))?;
        for original in delta {
            let result = owner.apply(original).map_err(|e| Error(e.to_string()))?;
            if result.status == onlyalpha_position::Status::Conflict {
                return Err(err("ACCOUNT_POSITION_REPLAY"));
            }
        }
        self.consumed = last;
        let effect = owner.value(intent).map_err(|e| Error(e.to_string()))?;
        if effect.replay_input_ref() != payload {
            return Err(err("ACCOUNT_POSITION_REFERENCE_CONFLICT"));
        }
        candidate.apply_valuation(command, &effect)
    }
}

impl Manager {
    pub(crate) fn check_finite_append(&self, command_bytes: usize) -> Result<(), Error> {
        let count = self.state.journal.len();
        count
            .checked_add(1)
            .ok_or_else(|| err("ACCOUNT_TECHNICAL_OVERFLOW"))?;
        let bytes = add_bytes(self.journal_bytes, usize::from(count != 0))?;
        add_bytes(bytes, command_bytes)?;
        Ok(())
    }
    pub(crate) fn check_finite_indexes(&self) -> Result<(), Error> {
        let commands = self.state.journal.len();
        if self.state.receipts.len() != commands
            || self.state.position_trades.len() > commands
            || self.state.reservation_orders.len() > commands
        {
            return Err(err("ACCOUNT_CHECKPOINT_INDEX"));
        }
        check_reservation_index(
            self.state.reservations.len(),
            self.state.terminal_reservations.len(),
            self.state.reservation_orders.len(),
        )
    }
    pub(crate) fn checkpoint6(&self) -> Result<Value, Error> {
        let CommandJournal::Segmented(history) = &self.state.journal else {
            return Err(err("ACCOUNT_HISTORY_FORMAT"));
        };
        let mut record = json!({"schema_version":6,"config":self.config,"positions":{}});
        record["state"] = self.state();
        record["segments"] = history.segments();
        record["head"] = record["segments"]
            .as_array()
            .and_then(|blocks| blocks.last())
            .map_or(Value::Null, |last| last["digest"].clone());
        if let Some(prefix) = &self.position_prefix {
            record["positions"][text(&self.config["position_configuration"])?] = prefix.record();
        }
        onlyalpha_json::validate_record(&record)
            .map_err(|_| err("ACCOUNT_TECHNICAL_CHECKPOINT_LIMIT"))?;
        Ok(record)
    }
    pub(crate) fn replay6(&self, record: &Value, extension: bool) -> Result<Self, Error> {
        let Originals {
            account,
            mut position,
        } = Originals::checked(record, &self.config)?;
        if extension
            && (account.len() <= self.state.journal.len()
                || account
                    .iter()
                    .zip(self.state.journal.iter())
                    .any(|(new, old)| *new != old.as_ref()))
        {
            return Err(err("ACCOUNT_CHECKPOINT_PREFIX"));
        }
        let mut candidate = self.fresh()?;
        for (index, command) in account.into_iter().enumerate() {
            let outcome = position.apply(&mut candidate, command)?;
            if outcome.status == Status::Conflict
                || candidate.state.journal.len() != index + 1
                || candidate.state.journal[index].as_ref() != command
                || candidate.state.receipts.get(text(&command["command_id"])?)
                    != Some(&hash(command))
            {
                return Err(err("ACCOUNT_REPLAY_RECEIPT"));
            }
        }
        if position.consumed != position.commands.len()
            || extension
                && self.position_prefix.as_ref().is_some_and(|earlier| {
                    candidate
                        .position_prefix
                        .as_ref()
                        .is_none_or(|now| !now.continues(earlier))
                })
            || candidate.checkpoint_record()?.0.as_ref() != record
        {
            return Err(err("ACCOUNT_CHECKPOINT_STATE"));
        }
        Ok(candidate)
    }
    pub(crate) fn commands6<'a>(
        &self,
        record: &'a Value,
        final_snapshot: &Value,
    ) -> Result<Vec<(Cow<'a, Value>, String)>, Error> {
        let candidate = self.replay6(record, false)?;
        if candidate.snapshot() != *final_snapshot
            || usize::try_from(candidate.state.sequence).ok() != Some(candidate.state.journal.len())
        {
            return Err(err("ACCOUNT_CHECKPOINT_STATE"));
        }
        let mut commands = Vec::new();
        commands
            .try_reserve(candidate.state.journal.len())
            .map_err(|_| err("ACCOUNT_HISTORY_ALLOCATION"))?;
        for block in record["segments"]
            .as_array()
            .ok_or_else(|| err("ACCOUNT_HISTORY_SEGMENTS"))?
        {
            for entry in block["records"]
                .as_array()
                .ok_or_else(|| err("ACCOUNT_HISTORY_RECORD"))?
            {
                let original = &entry[2];
                commands.push((Cow::Borrowed(original), hash(original)));
            }
        }
        Ok(commands)
    }
}
