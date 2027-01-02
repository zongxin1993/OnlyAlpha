use crate::{
    Manager,
    manager::{command_aliases, command_semantic, position_trade_record},
    model::*,
};
use onlyalpha_json::{compact_bytes, compact_len, parse_record, validate_record};
use serde_json::{Map, Value, json};
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

// One immutable representation of the original canonical checkpoint.
// This memo contains no Runtime/source or Ready authority.
pub(crate) struct CachedCheckpoint {
    bytes: Vec<u8>,
    fingerprint: String,
    record: Arc<Value>,
}

pub(crate) fn check_expanded_size(
    config: &Value,
    state: &Value,
    journal_bytes: usize,
) -> Result<(), Error> {
    // The empty array already contributes both brackets. journal_bytes adds
    // exact canonical command bytes and only the intervening commas.
    let envelope =
        compact_len(&json!({"schema_version":4,"config":config,"journal":[],"state":state}));
    envelope
        .checked_add(journal_bytes)
        .filter(|size| *size <= MAX_CHECKPOINT)
        .ok_or_else(|| err("ACCOUNT_CHECKPOINT_BOUND"))?;
    Ok(())
}
pub(crate) fn with_payload(command: &Value, payload: Value) -> Result<Value, Error> {
    let mut encoded = Map::new();
    for (key, value) in command
        .as_object()
        .ok_or_else(|| err("ACCOUNT_CHECKPOINT_JOURNAL"))?
    {
        if key != "payload" {
            encoded.insert(key.clone(), value.clone());
        }
    }
    encoded.insert("payload".into(), payload);
    Ok(Value::Object(encoded))
}
fn validate_dictionary(value: &Value, segmented: bool) -> Result<(), Error> {
    let positions = value["positions"]
        .as_object()
        .ok_or_else(|| err("ACCOUNT_CHECKPOINT_DICTIONARY"))?;
    let mut sizes = BTreeMap::new();
    for (reference, position) in positions {
        fingerprint(&json!(reference))?;
        let bytes = compact_bytes(position);
        if digest(&bytes) != *reference {
            return Err(err("ACCOUNT_CHECKPOINT_POSITION_DIGEST"));
        }
        sizes.insert(reference.as_str(), bytes.len());
    }
    let journal = value["journal"]
        .as_array()
        .ok_or_else(|| err("ACCOUNT_CHECKPOINT_JOURNAL"))?;
    let mut used = BTreeSet::new();
    let mut expanded = 0_usize;
    for (index, command) in journal.iter().enumerate() {
        let mut size = compact_len(command);
        if command["op"] == "VALUATION" {
            let payload = row(&command["payload"], &["intent", "position_ref"])?;
            fingerprint(&payload["position_ref"])?;
            let reference = text(&payload["position_ref"])?;
            if payload["intent"]["position_evidence"] != reference {
                return Err(err("ACCOUNT_CHECKPOINT_POSITION_REFERENCE"));
            }
            let position_size = sizes
                .get(reference)
                .ok_or_else(|| err("ACCOUNT_CHECKPOINT_POSITION_REFERENCE"))?;
            // Both payloads have the same number of fields. Canonical SHA
            // text has no escapes: replacing position_ref with position
            // removes four key bytes and the quoted reference value.
            size = size
                .checked_sub("position_ref".len() - "position".len() + reference.len() + 2)
                .and_then(|size| size.checked_add(*position_size))
                .ok_or_else(|| err("ACCOUNT_CHECKPOINT_BOUND"))?;
            used.insert(reference);
        }
        if segmented && size > MAX_CHECKPOINT {
            return Err(err("ACCOUNT_CHECKPOINT_BOUND"));
        }
        expanded = expanded
            .checked_add(size)
            .and_then(|size| size.checked_add(usize::from(index != 0)))
            .ok_or_else(|| err("ACCOUNT_CHECKPOINT_BOUND"))?;
    }
    if used.len() != positions.len() {
        return Err(err("ACCOUNT_CHECKPOINT_UNUSED_POSITION"));
    }
    if segmented {
        return Ok(());
    }
    check_expanded_size(&value["config"], &value["state"], expanded)
}
// Compare the full original command without hydrating another copy of its
// repeated Position source. The entire incoming dictionary was checked first.
fn original_command_matches(
    version: u8,
    checkpoint: &Value,
    encoded: &Value,
    original: &Value,
) -> Result<bool, Error> {
    if version != 5 || encoded["op"] != "VALUATION" {
        return Ok(encoded == original);
    }
    if original["op"] != "VALUATION" {
        return Ok(false);
    }
    let current = row(&original["payload"], &["position", "intent"])?;
    let payload = &encoded["payload"];
    let reference = text(&payload["position_ref"])?;
    let fields = encoded
        .as_object()
        .ok_or_else(|| err("ACCOUNT_CHECKPOINT_JOURNAL"))?;
    let previous = original
        .as_object()
        .ok_or_else(|| err("ACCOUNT_CHECKPOINT_JOURNAL"))?;
    Ok(fields.len() == previous.len()
        && fields.iter().all(|(key, value)| {
            if key == "payload" {
                payload["intent"] == current["intent"]
                    && checkpoint["positions"][reference] == current["position"]
            } else {
                previous.get(key) == Some(value)
            }
        }))
}
fn expand_command<'a>(
    version: u8,
    checkpoint: &'a Value,
    encoded: &'a Value,
) -> Result<Cow<'a, Value>, Error> {
    if version != 5 || encoded["op"] != "VALUATION" {
        return Ok(Cow::Borrowed(encoded));
    }
    let payload = &encoded["payload"];
    let reference = text(&payload["position_ref"])?;
    Ok(Cow::Owned(with_payload(encoded, {
        let mut original = json!({"schema_version":1,"intent":payload["intent"]});
        original["position"] = checkpoint["positions"][reference].clone();
        original
    })?))
}

impl Manager {
    fn checkpoint5(&self) -> Result<Value, Error> {
        let mut positions = Map::new();
        let mut journal = Vec::with_capacity(self.state.journal.len());
        for command in self.state.journal.iter() {
            if command["op"] != "VALUATION" {
                journal.push(command.as_ref().clone());
                continue;
            }
            let payload = row(&command["payload"], &["position", "intent"])?;
            fingerprint(&payload["intent"]["position_evidence"])?;
            let reference = text(&payload["intent"]["position_evidence"])?;
            if let Some(original) = positions.get(reference) {
                if original != &payload["position"] {
                    return Err(err("ACCOUNT_CHECKPOINT_POSITION_CONFLICT"));
                }
            } else {
                // One full source clone per unique body, never a large
                // Command clone followed by removal of that same body.
                positions.insert(reference.into(), payload["position"].clone());
            }
            journal.push(with_payload(
                command,
                json!({"schema_version":1,"intent":payload["intent"],"position_ref":reference}),
            )?);
        }
        let mut value = json!({"schema_version":5,"config":self.config});
        value["journal"] = Value::Array(journal);
        value["positions"] = Value::Object(positions);
        value["state"] = self.state();
        // Independently derive the weighted size and every dictionary digest;
        // the incremental counter never authenticates a serialized checkpoint.
        validate_dictionary(&value, self.state.journal.is_segmented())?;
        Ok(value)
    }
    fn cached_checkpoint(&self) -> Result<Arc<CachedCheckpoint>, Error> {
        if let Some(checkpoint) = self.checkpoint_cache.get() {
            return Ok(Arc::clone(checkpoint));
        }
        #[cfg(test)]
        CHECKPOINT_ENCODINGS.with(|n| n.set(n.get() + 1));
        let value = match self.checkpoint_version {
            4 => {
                json!({"schema_version":4,"config":self.config,"journal":self.state.journal.iter().map(std::sync::Arc::as_ref).collect::<Vec<_>>(),"state":self.state()})
            }
            5 => self.checkpoint5()?,
            6 => self.checkpoint6()?,
            _ => return Err(err("COMPONENT_CHECKPOINT_SCHEMA")),
        };
        let bytes = compact_bytes(&value);
        let fingerprint = digest(&bytes);
        let checkpoint = Arc::new(CachedCheckpoint {
            bytes,
            fingerprint,
            record: Arc::new(value),
        });
        let _ = self.checkpoint_cache.set(Arc::clone(&checkpoint));
        Ok(checkpoint)
    }
    pub(crate) fn matching_checkpoint(&self, other: &Self) -> Result<Option<String>, Error> {
        // 两次独立现货复演的字典必为空。按顺序核对每条原件，避免再生成整份候选检查点。
        if self.checkpoint_version == 5
            && other.checkpoint_version == 5
            && self.state.spot.is_some()
            && other.state.spot.is_some()
            && self.state.journal.is_segmented()
            && other.state.journal.is_segmented()
        {
            let state = self.state();
            let same = self.config == other.config
                && state == other.state()
                && self.state.journal.iter().eq(other.state.journal.iter());
            return Ok(same.then(|| {
                self.state
                    .journal
                    .spot_checkpoint5_fingerprint(&self.config, &state)
            }));
        }
        let left = self.cached_checkpoint()?;
        let right = other.cached_checkpoint()?;
        Ok(
            (left.bytes == right.bytes && left.fingerprint == right.fingerprint)
                .then(|| left.fingerprint.clone()),
        )
    }
    /// 仅供冻结现货分钟结果使用。V5 的每条原命令、恢复状态和原文摘要全量保留。
    pub fn minute_spot_checkpoint(&self) -> Result<Value, Error> {
        use onlyalpha_domain::execution_history::EconomicPages;
        if self.checkpoint_version != 5
            || !self.state.journal.is_segmented()
            || self.state.spot.is_none()
        {
            return Err(err("ACCOUNT_MINUTE_CONFIGURATION"));
        }
        let mut state = self.state();
        let pin = self
            .state
            .journal
            .spot_checkpoint5_fingerprint(&self.config, &state);
        let Value::Object(receipts) = state["receipts"].take() else {
            return Err(err("ACCOUNT_MINUTE_RECEIPTS"));
        };
        state["receipts"] = EconomicPages::encode(
            receipts
                .into_iter()
                .map(|(id, pin)| Value::Array(vec![Value::String(id), pin])),
        );
        let mut value = json!({"schema_version":2,"account_checkpoint_version":5,"config":self.config,"positions":{},"sha256":pin});
        value["state"] = state;
        value["journal"] = EconomicPages::encode(
            self.state
                .journal
                .iter()
                .map(|entry| entry.as_ref().clone()),
        );
        Ok(value)
    }

    pub fn checkpoint(&self) -> Result<(Vec<u8>, String), Error> {
        let checkpoint = self.cached_checkpoint()?;
        Ok((checkpoint.bytes.clone(), checkpoint.fingerprint.clone()))
    }
    /// The exact canonical JSON used by `checkpoint`, shared as immutable data.
    /// This representation supplies no Runtime/source or Ready proof.
    pub fn checkpoint_record(&self) -> Result<(Arc<Value>, String), Error> {
        let checkpoint = self.cached_checkpoint()?;
        Ok((
            Arc::clone(&checkpoint.record),
            checkpoint.fingerprint.clone(),
        ))
    }
    /// All trade and fee commands in the exact current checkpoint. This is a
    /// borrowed owner query, not a way to authenticate or restore external data.
    pub fn checkpoint_fee_commands(
        &self,
        record: &Value,
    ) -> Result<impl Iterator<Item = &Value>, Error> {
        if self.cached_checkpoint()?.record.as_ref() != record {
            return Err(err("ACCOUNT_CHECKPOINT_STATE"));
        }
        Ok(self
            .state
            .journal
            .iter()
            .map(Arc::as_ref)
            .filter(|command| matches!(command["op"].as_str(), Some("TRADE" | "FEE"))))
    }
    /// Verify canonical journal, receipt and index bindings. Checkpoint6 also
    /// replays each referenced Position version before exposing compact commands.
    /// The finite result caller must prove that each returned command was applied.
    pub fn checkpoint_commands<'a>(
        &self,
        checkpoint: &'a Value,
        expected: &str,
        final_snapshot: &Value,
    ) -> Result<Vec<(Cow<'a, Value>, String)>, Error> {
        self.verify_record(checkpoint, expected, MAX_CHECKPOINT)?;
        if self.checkpoint_version == 6 {
            return self.commands6(checkpoint, final_snapshot);
        }
        let state = &checkpoint["state"];
        let template = self.state();
        let state_fields = state
            .as_object()
            .ok_or_else(|| err("ACCOUNT_CHECKPOINT_STATE"))?;
        if !state_fields
            .keys()
            .eq(template.as_object().expect("Account state").keys())
            || state["schema_version"] != template["schema_version"]
            || state["snapshot"] != *final_snapshot
        {
            return Err(err("ACCOUNT_CHECKPOINT_STATE"));
        }
        let journal = checkpoint["journal"]
            .as_array()
            .ok_or_else(|| err("ACCOUNT_CHECKPOINT_JOURNAL"))?;
        let receipts = state["receipts"]
            .as_object()
            .filter(|receipts| receipts.len() == journal.len())
            .ok_or_else(|| err("ACCOUNT_CHECKPOINT_RECEIPTS"))?;
        let mut seen = BTreeSet::new();
        let mut semantic = BTreeMap::new();
        let mut position_trades = Map::new();
        let mut commands = Vec::with_capacity(journal.len());
        for encoded in journal {
            let command = expand_command(self.checkpoint_version, checkpoint, encoded)?;
            let (normalized, command_id, _, operation) = self.checked_command(&command)?;
            let receipt = hash(&normalized);
            if normalized.as_ref() != command.as_ref()
                || receipts.get(&command_id).and_then(Value::as_str) != Some(receipt.as_str())
                || !seen.insert(command_id)
            {
                return Err(err("ACCOUNT_CHECKPOINT_RECEIPTS"));
            }
            let aliases = command_aliases(&normalized)?;
            if !aliases.is_empty() {
                let fingerprint = json!(command_semantic(&normalized)?);
                for alias in aliases {
                    if semantic
                        .insert(semantic_key_text(&alias), fingerprint.clone())
                        .is_some()
                    {
                        return Err(err("ACCOUNT_CHECKPOINT_SEMANTIC"));
                    }
                }
            }
            if operation == "TRADE" {
                position_trades.insert(
                    id(&normalized["payload"]["trade"])?,
                    position_trade_record(&normalized),
                );
            }
            commands.push((command, receipt));
        }
        if state["semantic"] != serde_json::to_value(semantic)? {
            return Err(err("ACCOUNT_CHECKPOINT_SEMANTIC"));
        }
        if state["position_trades"] != Value::Object(position_trades) {
            return Err(err("ACCOUNT_CHECKPOINT_POSITION_TRADES"));
        }
        Ok(commands)
    }
    fn check_checkpoint_record(&self, value: &Value) -> Result<(), Error> {
        let fields: &[&str] = match self.checkpoint_version {
            4 => &["config", "journal", "state"],
            5 => &["config", "journal", "positions", "state"],
            6 => &["config", "segments", "positions", "head", "state"],
            _ => return Err(err("COMPONENT_CHECKPOINT_SCHEMA")),
        };
        let record = checkpoint_row(value, self.checkpoint_version, fields)?;
        if record["config"] != self.config {
            return Err(err("ACCOUNT_CHECKPOINT_CONTEXT_OR_CANONICAL"));
        }
        if self.checkpoint_version == 5 {
            validate_dictionary(value, self.state.journal.is_segmented())?;
        }
        Ok(())
    }
    fn checked_checkpoint(&self, bytes: &[u8], expected: &str) -> Result<Value, Error> {
        fingerprint(&json!(expected))?;
        if digest(bytes) != expected {
            return Err(err("ACCOUNT_CHECKPOINT_DIGEST"));
        }
        let value = if self.state.journal.is_segmented() {
            let work = bytes
                .len()
                .checked_mul(63)
                .ok_or_else(|| err("ACCOUNT_TECHNICAL_OVERFLOW"))?;
            onlyalpha_json::parse_value_with_work_limit(
                bytes,
                &onlyalpha_domain::execution_history::checkpoint_limits(bytes.len()),
                work,
            )
            .and_then(|value| {
                validate_record(&value)?;
                Ok(value)
            })
        } else {
            parse_record(bytes, bytes.len())
        }
        .map_err(|_| err("ACCOUNT_CHECKPOINT_CONTEXT_OR_CANONICAL"))?;
        if compact_bytes(&value) != bytes {
            return Err(err("ACCOUNT_CHECKPOINT_CONTEXT_OR_CANONICAL"));
        }
        self.check_checkpoint_record(&value)?;
        Ok(value)
    }
    fn verify_record(&self, value: &Value, expected: &str, max_bytes: usize) -> Result<(), Error> {
        fingerprint(&json!(expected))?;
        validate_record(value).map_err(|_| err("ACCOUNT_CHECKPOINT_CONTEXT_OR_CANONICAL"))?;
        let bytes = compact_bytes(value);
        if !self.state.journal.is_segmented() && bytes.len() > max_bytes {
            return Err(err("ACCOUNT_CHECKPOINT_BOUND"));
        }
        if digest(&bytes) != expected {
            return Err(err("ACCOUNT_CHECKPOINT_DIGEST"));
        }
        self.check_checkpoint_record(value)
    }
    /// Replays an already decoded checkpoint, checking its caller-held fingerprint.
    pub fn restore_record(&mut self, value: &Value, expected: &str) -> Result<(), Error> {
        self.verify_record(value, expected, usize::MAX)?;
        self.restore_checked_record(value, None)
    }
    /// Replays an already decoded checkpoint with its Position and frozen-source proof.
    pub fn restore_record_with_funding(
        &mut self,
        value: &Value,
        expected: &str,
        position: &onlyalpha_position::Manager,
        cut: &onlyalpha_position::MarketSourceCut,
    ) -> Result<(), Error> {
        self.verify_record(value, expected, usize::MAX)?;
        self.restore_checked_record(value, Some((position, cut)))
    }
    pub fn restore(&mut self, bytes: &[u8], expected: &str) -> Result<(), Error> {
        self.restore_context(bytes, expected, None)
    }
    /// 含永续资金费的原 checkpoint 须由同一 Position 及冻结来源重新计算。
    pub fn restore_with_funding(
        &mut self,
        bytes: &[u8],
        expected: &str,
        position: &onlyalpha_position::Manager,
        cut: &onlyalpha_position::MarketSourceCut,
    ) -> Result<(), Error> {
        self.restore_context(bytes, expected, Some((position, cut)))
    }
    fn restore_context(
        &mut self,
        bytes: &[u8],
        expected: &str,
        context: Option<(
            &onlyalpha_position::Manager,
            &onlyalpha_position::MarketSourceCut,
        )>,
    ) -> Result<(), Error> {
        let value = self.checked_checkpoint(bytes, expected)?;
        self.restore_checked_record(&value, context)
    }
    fn restore_checked_record(
        &mut self,
        record: &Value,
        context: Option<(
            &onlyalpha_position::Manager,
            &onlyalpha_position::MarketSourceCut,
        )>,
    ) -> Result<(), Error> {
        if self.checkpoint_version == 6 {
            if context.is_some() {
                return Err(err("ACCOUNT_FINITE_CASH_CONFIG"));
            }
            *self = self.replay6(record, false)?;
            return Ok(());
        }
        let journal = record["journal"]
            .as_array()
            .ok_or_else(|| err("ACCOUNT_CHECKPOINT_JOURNAL"))?;
        let mut candidate = self.fresh()?;
        for encoded in journal {
            let command = expand_command(self.checkpoint_version, record, encoded)?;
            let before = candidate.state.journal.len();
            let input = command.as_ref();
            if candidate.state.perpetual
                && input["op"] == "ECONOMIC"
                && input["payload"]["kind"] == "FUNDING"
            {
                let (position, cut) =
                    context.ok_or_else(|| err("ACCOUNT_FUNDING_PRODUCER_REQUIRED"))?;
                let effect = position
                    .funding_at_trade_prefix(
                        cut,
                        &input["payload"]["funding_source"],
                        &candidate
                            .state
                            .position_trades
                            .iter()
                            .map(|(trade, _)| trade.clone())
                            .collect::<Vec<_>>(),
                    )
                    .map_err(|e| Error(e.0))?;
                candidate.apply_funding(input, &effect)?;
            } else if candidate.state.perpetual && input["op"] == "TRADE" {
                let (position, _) =
                    context.ok_or_else(|| err("ACCOUNT_TRADE_PRODUCER_REQUIRED"))?;
                let evidence = position
                    .trade_evidence(text(&input["payload"]["trade"])?)
                    .map_err(|e| Error(e.0))?;
                candidate.apply_position_trade(input, &evidence)?;
            } else if let Cow::Owned(expanded) = command {
                candidate.replay_minute_command(&Arc::new(expanded))?;
            } else {
                candidate.apply_inner(input)?;
            }
            if candidate.state.journal.len() != before + 1 {
                return Err(err("ACCOUNT_REPLAY_RECEIPT"));
            }
        }
        if candidate.state() != record["state"]
            || (self.checkpoint_version == 4
                && serde_json::to_value(
                    candidate
                        .state
                        .journal
                        .iter()
                        .map(std::sync::Arc::as_ref)
                        .collect::<Vec<_>>(),
                )? != record["journal"])
            || (self.checkpoint_version == 5 && candidate.checkpoint_record()?.0.as_ref() != record)
        {
            return Err(err("ACCOUNT_CHECKPOINT_STATE"));
        }
        *self = candidate;
        Ok(())
    }
    /// Extend only this exact canonical journal. This is not arbitrary cold
    /// recovery or a Runtime/source grant; a changed prefix never falls back.
    pub fn restore_exact_extension(&mut self, bytes: &[u8], expected: &str) -> Result<(), Error> {
        let record = self.checked_checkpoint(bytes, expected)?;
        self.extend_checked_record(&record, expected)
    }
    /// Extends only the exact prefix of an already decoded checkpoint.
    pub fn restore_record_extension(
        &mut self,
        record: &Value,
        expected: &str,
    ) -> Result<(), Error> {
        self.verify_record(record, expected, usize::MAX)?;
        self.extend_checked_record(record, expected)
    }
    fn extend_checked_record(&mut self, record: &Value, expected: &str) -> Result<(), Error> {
        if self.checkpoint_version == 6 {
            *self = self.replay6(record, true)?;
            return Ok(());
        }
        let journal = record["journal"]
            .as_array()
            .ok_or_else(|| err("ACCOUNT_CHECKPOINT_JOURNAL"))?;
        let prefix = self.state.journal.len();
        if journal.len() <= prefix {
            return Err(err("ACCOUNT_CHECKPOINT_PREFIX"));
        }
        for (encoded, original) in journal.iter().zip(self.state.journal.iter()) {
            if !original_command_matches(self.checkpoint_version, record, encoded, original)? {
                return Err(err("ACCOUNT_CHECKPOINT_PREFIX"));
            }
        }
        let mut candidate = self.clone();
        for encoded in &journal[prefix..] {
            let command = expand_command(self.checkpoint_version, record, encoded)?;
            let before = candidate.state.journal.len();
            let input = command.as_ref();
            if candidate.state.perpetual
                && input["op"] == "ECONOMIC"
                && input["payload"]["kind"] == "FUNDING"
            {
                return Err(err("ACCOUNT_FUNDING_PRODUCER_REQUIRED"));
            }
            if candidate.state.perpetual && input["op"] == "TRADE" {
                return Err(err("ACCOUNT_TRADE_PRODUCER_REQUIRED"));
            }
            candidate.apply_inner(input)?;
            if candidate.state.journal.len() != before + 1 {
                return Err(err("ACCOUNT_REPLAY_RECEIPT"));
            }
        }
        let (actual, fingerprint) = candidate.checkpoint_record()?;
        if actual.as_ref() != record || fingerprint != expected {
            return Err(err("ACCOUNT_CHECKPOINT_STATE"));
        }
        *self = candidate;
        Ok(())
    }
}

#[cfg(test)]
mod dictionary_size_tests {
    use super::*;
    fn config() -> Value {
        json!({"schema_version":2,"engine":"e","runtime":"r","account":"a","gateway":"g","generation":"a".repeat(64),"account_type":"CASH","currency":{"schema_version":1,"code":"USD","precision":2,"currency_type":"FIAT"},"initial_cash":"100.00","position_configuration":"b".repeat(64)})
    }
    fn command(n: u64) -> Value {
        json!({"schema_version":1,"engine":"e","runtime":"r","account":"a","gateway":"g","generation":"a".repeat(64),"command_id":format!("现金-\\\"-{n}"),"cause":"b".repeat(64),"time":n,"op":"CASH_CHANGE","payload":{"schema_version":1,"change":format!("change-{n}"),"source_fact":format!("来源-\\\"-{n}"),"kind":"DEPOSIT","amount":"0.00"}})
    }
    #[test]
    fn immutable_checkpoint_encoding_is_shared_until_a_successful_state_change() {
        for version in [4, 5] {
            let fresh = || {
                if version == 4 {
                    Manager::new(config()).unwrap()
                } else {
                    Manager::new_checkpoint5(config()).unwrap()
                }
            };
            let mut owner = fresh();
            owner.apply(&command(1)).unwrap();
            let original = owner.checkpoint().unwrap();
            let mut fork = owner.clone();
            CHECKPOINT_ENCODINGS.with(|n| n.set(0));
            for _ in 0..4 {
                assert_eq!(owner.checkpoint().unwrap(), original);
                assert_eq!(fork.checkpoint().unwrap(), original);
            }
            assert_eq!(
                CHECKPOINT_ENCODINGS.with(std::cell::Cell::get),
                0,
                "unchanged actual owner was re-encoded"
            );
            fork.apply(&command(2)).unwrap();
            let changed = fork.checkpoint().unwrap();
            assert_ne!(changed, original);
            assert_eq!(owner.checkpoint().unwrap(), original);
            let mut restored = fresh();
            restored.restore(&changed.0, &changed.1).unwrap();
            assert_eq!(restored.checkpoint().unwrap(), changed);
            let mut invalid = command(3);
            invalid["payload"]["amount"] = json!("-1.00");
            assert!(fork.apply(&invalid).is_err());
            assert_eq!(fork.checkpoint().unwrap(), changed);
            let mut corrupt = changed.0.clone();
            corrupt.push(b' ');
            assert!(fork.restore(&corrupt, &changed.1).is_err());
            assert_eq!(fork.checkpoint().unwrap(), changed);
            let mut detached = owner.checkpoint().unwrap();
            detached.0.clear();
            assert_eq!(owner.checkpoint().unwrap(), original);
        }
    }
    fn exact_record(owner: &Manager) -> Arc<Value> {
        let (record, fingerprint) = owner.checkpoint_record().unwrap();
        let (bytes, original_fingerprint) = owner.checkpoint().unwrap();
        assert_eq!(serde_json::to_vec(record.as_ref()).unwrap(), bytes);
        assert_eq!(fingerprint, original_fingerprint);
        assert_eq!(digest(&bytes), fingerprint);
        record
    }
    #[test]
    fn cached_checkpoint_record_is_the_original_canonical_bytes_and_hash() {
        for version in [4, 5] {
            let owner = if version == 4 {
                Manager::new(config()).unwrap()
            } else {
                Manager::new_checkpoint5(config()).unwrap()
            };
            CHECKPOINT_ENCODINGS.with(|n| n.set(0));
            let record = exact_record(&owner);
            assert!(Arc::ptr_eq(&record, &exact_record(&owner)));
            assert_eq!(CHECKPOINT_ENCODINGS.with(std::cell::Cell::get), 1);
            let mut detached = Arc::clone(&record);
            Arc::make_mut(&mut detached)["state"] = Value::Null;
            assert_ne!(*detached, *record);
            assert!(Arc::ptr_eq(&record, &exact_record(&owner)));
            assert_eq!(CHECKPOINT_ENCODINGS.with(std::cell::Cell::get), 1);
        }
    }
    #[test]
    fn checkpoint_record_follows_owner_mutation_clone_restore_and_refusal() {
        for version in [4, 5] {
            let fresh = || {
                if version == 4 {
                    Manager::new(config()).unwrap()
                } else {
                    Manager::new_checkpoint5(config()).unwrap()
                }
            };
            let mut owner = fresh();
            let original = exact_record(&owner);
            let mut fork = owner.clone();
            assert!(Arc::ptr_eq(&original, &exact_record(&fork)));
            fork.apply(&command(1)).unwrap();
            let changed = exact_record(&fork);
            assert!(!Arc::ptr_eq(&original, &changed));
            assert!(Arc::ptr_eq(&original, &exact_record(&owner)));
            owner.apply(&command(2)).unwrap();
            assert!(!Arc::ptr_eq(&original, &exact_record(&owner)));
            assert!(Arc::ptr_eq(&changed, &exact_record(&fork)));
            let mut invalid = command(3);
            invalid["payload"]["amount"] = json!("-1.00");
            assert!(fork.apply(&invalid).is_err());
            assert!(Arc::ptr_eq(&changed, &exact_record(&fork)));
            assert_eq!(
                fork.apply(&command(1)).unwrap().status,
                crate::Status::Duplicate
            );
            assert!(Arc::ptr_eq(&changed, &exact_record(&fork)));
            let wire = fork.checkpoint().unwrap();
            let mut restored = fresh();
            restored.restore(&wire.0, &wire.1).unwrap();
            assert_eq!(*exact_record(&restored), *changed);
            let before_refusal = exact_record(&restored);
            let mut corrupt = wire.0.clone();
            corrupt.push(b' ');
            assert!(restored.restore(&corrupt, &wire.1).is_err());
            assert!(Arc::ptr_eq(&before_refusal, &exact_record(&restored)));
            fork.apply(&command(3)).unwrap();
            let extension = fork.checkpoint().unwrap();
            restored
                .restore_exact_extension(&extension.0, &extension.1)
                .unwrap();
            assert_eq!(*exact_record(&restored), *exact_record(&fork));
            assert!(!Arc::ptr_eq(&before_refusal, &exact_record(&restored)));
        }
    }
    #[test]
    fn cloned_owner_shares_immutable_journal_commands_without_changing_history() {
        for version in [4, 5] {
            let mut owner = if version == 4 {
                Manager::new(config()).unwrap()
            } else {
                Manager::new_checkpoint5(config()).unwrap()
            };
            owner.apply(&command(1)).unwrap();
            let original = owner.checkpoint().unwrap();
            let mut fork = owner.clone();
            let a: &Value = &owner.state.journal[0];
            let b: &Value = &fork.state.journal[0];
            assert!(
                std::ptr::eq(a, b),
                "a clone deep-copied an immutable accepted journal command"
            );
            fork.apply(&command(2)).unwrap();
            assert_eq!(owner.state.journal.len(), 1);
            assert_eq!(fork.state.journal.len(), 2);
            assert_eq!(owner.checkpoint().unwrap(), original);
            let changed = fork.checkpoint().unwrap();
            let mut cold = owner.fresh().unwrap();
            cold.restore(&changed.0, &changed.1).unwrap();
            assert_eq!(cold.checkpoint().unwrap(), changed);
        }
    }
    fn exact_original_size(owner: &Manager) {
        // Independent literal schema4 serialization, not the codec's budget helper.
        let full=serde_json::to_vec(&json!({"schema_version":4,"config":owner.config,"journal":owner.state.journal.iter().map(std::sync::Arc::as_ref).collect::<Vec<_>>(),"state":owner.state()})).unwrap();
        let empty = serde_json::to_vec(
            &json!({"schema_version":4,"config":owner.config,"journal":[],"state":owner.state()}),
        )
        .unwrap();
        assert_eq!(empty.len() + owner.journal_bytes, full.len());
    }
    #[test]
    fn original_utf8_journal_size_tracks_only_successful_appends_clone_and_restore() {
        for version in [4, 5] {
            let fresh = || {
                if version == 4 {
                    Manager::new(config()).unwrap()
                } else {
                    Manager::new_checkpoint5(config()).unwrap()
                }
            };
            let mut owner = fresh();
            exact_original_size(&owner);
            for n in 1..=3 {
                owner.apply(&command(n)).unwrap();
                exact_original_size(&owner);
            }
            let before = owner.checkpoint().unwrap();
            let count = owner.journal_bytes;
            assert_eq!(
                owner.apply(&command(3)).unwrap().status,
                crate::Status::Duplicate
            );
            assert_eq!(owner.journal_bytes, count);
            assert_eq!(owner.checkpoint().unwrap(), before);
            let mut redelivery = command(3);
            redelivery["command_id"] = json!("另一投递-\\\"");
            assert_eq!(
                owner.apply(&redelivery).unwrap().status,
                crate::Status::Duplicate
            );
            assert!(
                owner.journal_bytes > count,
                "a distinct retained receipt really appends its original command"
            );
            exact_original_size(&owner);
            let before = owner.checkpoint().unwrap();
            let count = owner.journal_bytes;
            let mut invalid = command(4);
            invalid["payload"]["amount"] = json!("-1.00");
            assert!(owner.apply(&invalid).is_err());
            assert_eq!(owner.journal_bytes, count);
            exact_original_size(&owner);
            let mut fork = owner.clone();
            fork.apply(&command(4)).unwrap();
            exact_original_size(&fork);
            assert_eq!(owner.checkpoint().unwrap(), before);
            assert_eq!(owner.journal_bytes, count);
            let fork_bytes = fork.checkpoint().unwrap();
            owner.apply(&command(5)).unwrap();
            exact_original_size(&owner);
            assert_eq!(fork.checkpoint().unwrap(), fork_bytes);
            let checkpoint = owner.checkpoint().unwrap();
            let mut restored = fresh();
            restored.restore(&checkpoint.0, &checkpoint.1).unwrap();
            exact_original_size(&restored);
            assert_eq!(restored.journal_bytes, owner.journal_bytes);
            assert_eq!(restored.checkpoint_version, version);
            assert_eq!(restored.checkpoint().unwrap(), checkpoint);
        }
    }
}

#[cfg(test)]
std::thread_local! {
    pub(crate) static ACCOUNT_COMMAND_REPLAYS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
std::thread_local! {static CHECKPOINT_ENCODINGS:std::cell::Cell<u64>=const{std::cell::Cell::new(0)};}
