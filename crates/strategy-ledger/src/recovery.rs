use crate::{Manager, manager::CachedCheckpoint, model::*};
use onlyalpha_json::{compact_bytes, parse_record, validate_record};
use serde_json::{Value, json};
use std::sync::Arc;
impl Manager {
    /// 返回对账所需的原配置、终态和包含全部原命令的检查点摘要，不创建恢复原件。
    pub fn checkpoint_state(&self) -> (&Value, Value, String) {
        let state = self.state();
        let fingerprint = self.journal.checkpoint_fingerprint(2, &self.config, &state);
        (&self.config, state, fingerprint)
    }

    fn cached_checkpoint(&self) -> Result<&CachedCheckpoint, Error> {
        if let Some(checkpoint) = self.checkpoint_cache.get() {
            return Ok(checkpoint.as_ref());
        }
        #[cfg(test)]
        CHECKPOINT_ENCODINGS.with(|n| n.set(n.get() + 1));
        let mut record = json!({"schema_version":2,"config":self.config});
        record["journal"] = Value::Array(
            self.journal
                .iter()
                .map(|row| row.as_ref().clone())
                .collect(),
        );
        record["state"] = self.state();
        let record = Arc::new(record);
        let bytes = compact_bytes(record.as_ref());
        let fingerprint = digest(&bytes);
        let checkpoint = CachedCheckpoint {
            bytes,
            fingerprint,
            record,
        };
        let _ = self.checkpoint_cache.set(Arc::new(checkpoint));
        // Concurrent shared readers construct the same immutable state. A
        // successful set, or another reader winning it, always leaves a value.
        Ok(self
            .checkpoint_cache
            .get()
            .expect("checkpoint was initialized")
            .as_ref())
    }

    pub fn checkpoint(&self) -> Result<(Vec<u8>, String), Error> {
        let checkpoint = self.cached_checkpoint()?;
        Ok((checkpoint.bytes.clone(), checkpoint.fingerprint.clone()))
    }

    /// Exact JSON representation of the owning checkpoint encoder, with its
    /// original byte fingerprint. This detached immutable data grants no Store,
    /// source, Ready or execution authority.
    pub fn checkpoint_record(&self) -> Result<(Arc<Value>, String), Error> {
        let checkpoint = self.cached_checkpoint()?;
        Ok((
            Arc::clone(&checkpoint.record),
            checkpoint.fingerprint.clone(),
        ))
    }
    /// Extend this exact canonical data prefix without reapplying its commands.
    /// This validates data only; it supplies no Store, source or Ready proof.
    pub fn restore_exact_extension(&mut self, bytes: &[u8], expected: &str) -> Result<(), Error> {
        let value = Self::read_checkpoint(bytes, expected)?;
        self.extend_checked_record(&value, expected)
    }

    /// Extends only the exact prefix of an already decoded checkpoint.
    pub fn restore_record_extension(&mut self, value: &Value, expected: &str) -> Result<(), Error> {
        Self::verify_record(value, expected)?;
        self.extend_checked_record(value, expected)
    }

    fn read_checkpoint(bytes: &[u8], expected: &str) -> Result<Value, Error> {
        fingerprint(&json!(expected))?;
        if digest(bytes) != expected {
            return Err(err("LEDGER_CHECKPOINT_DIGEST"));
        }
        let value = parse_record(bytes, bytes.len())
            .map_err(|_| err("LEDGER_CHECKPOINT_CONTEXT_OR_CANONICAL"))?;
        if compact_bytes(&value) != bytes {
            return Err(err("LEDGER_CHECKPOINT_CONTEXT_OR_CANONICAL"));
        }
        Ok(value)
    }

    fn verify_record(value: &Value, expected: &str) -> Result<(), Error> {
        fingerprint(&json!(expected))?;
        validate_record(value).map_err(|_| err("LEDGER_CHECKPOINT_CONTEXT_OR_CANONICAL"))?;
        let bytes = compact_bytes(value);
        if digest(&bytes) != expected {
            return Err(err("LEDGER_CHECKPOINT_DIGEST"));
        }
        Ok(())
    }

    fn checked_row<'a>(
        &self,
        value: &'a Value,
    ) -> Result<&'a serde_json::Map<String, Value>, Error> {
        let record = checkpoint_row(value, &["config", "journal", "state"])?;
        if record["config"] != self.config {
            return Err(err("LEDGER_CHECKPOINT_CONTEXT_OR_CANONICAL"));
        }
        Ok(record)
    }

    fn extend_checked_record(&mut self, value: &Value, expected: &str) -> Result<(), Error> {
        let record = self.checked_row(value)?;
        let journal = record["journal"]
            .as_array()
            .ok_or_else(|| err("LEDGER_CHECKPOINT_JOURNAL"))?;
        if journal.len() <= self.journal.len()
            || journal[..self.journal.len()]
                .iter()
                .zip(self.journal.iter())
                .any(|(a, b)| a != b.as_ref())
        {
            return Err(err("LEDGER_CHECKPOINT_EXTENSION_PREFIX"));
        }
        let mut candidate = self.clone();
        for command in &journal[self.journal.len()..] {
            let before = candidate.journal.len();
            candidate.apply(command)?;
            if candidate.journal.len() != before + 1 {
                return Err(err("LEDGER_REPLAY_RECEIPT"));
            }
        }
        let (actual, fingerprint) = candidate.checkpoint_record()?;
        if actual.as_ref() != value || fingerprint != expected {
            return Err(err("LEDGER_CHECKPOINT_STATE"));
        }
        *self = candidate;
        Ok(())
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
    /// Replays an already decoded checkpoint with its caller-held fingerprint.
    pub fn restore_record(&mut self, value: &Value, expected: &str) -> Result<(), Error> {
        Self::verify_record(value, expected)?;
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
        Self::verify_record(value, expected)?;
        self.restore_checked_record(value, Some((position, cut)))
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
        let value = Self::read_checkpoint(bytes, expected)?;
        self.restore_checked_record(&value, context)
    }

    fn restore_checked_record(
        &mut self,
        value: &Value,
        context: Option<(
            &onlyalpha_position::Manager,
            &onlyalpha_position::MarketSourceCut,
        )>,
    ) -> Result<(), Error> {
        let r = self.checked_row(value)?;
        let journal = r["journal"]
            .as_array()
            .ok_or_else(|| err("LEDGER_CHECKPOINT_JOURNAL"))?;
        let mut candidate = if !self.journal.is_segmented() {
            Self::new(self.config.clone())?
        } else if self.config["schema_version"] == 1 {
            Self::new_finite_cash(self.config.clone())?
        } else {
            Self::new_minute_replay(self.config.clone())?
        };
        for command in journal {
            let before = candidate.journal.len();
            let input = command;
            if input["op"] == "FUNDING" {
                let (position, cut) =
                    context.ok_or_else(|| err("LEDGER_FUNDING_PRODUCER_REQUIRED"))?;
                let effect = position
                    .funding_at_trade_prefix(
                        cut,
                        &input["payload"]["funding_source"],
                        &candidate
                            .trades
                            .iter()
                            .map(|(trade, _)| trade.clone())
                            .collect::<Vec<_>>(),
                    )
                    .map_err(|e| Error(e.0))?;
                candidate.apply_funding(input, &effect)?;
            } else if candidate.config["schema_version"] == 2 && input["op"] == "TRADE" {
                let (position, _) = context.ok_or_else(|| err("LEDGER_TRADE_PRODUCER_REQUIRED"))?;
                let evidence = position
                    .trade_evidence(text(&input["payload"]["trade"])?)
                    .map_err(|e| Error(e.0))?;
                candidate.apply_position_trade(input, &evidence)?;
            } else {
                candidate.apply(input)?;
            }
            if candidate.journal.len() != before + 1 {
                return Err(err("LEDGER_REPLAY_RECEIPT"));
            }
        }
        if serde_json::to_value(
            candidate
                .journal
                .iter()
                .map(std::sync::Arc::as_ref)
                .collect::<Vec<_>>(),
        )? != r["journal"]
            || candidate.state() != r["state"]
        {
            return Err(err("LEDGER_CHECKPOINT_STATE"));
        }
        *self = candidate;
        Ok(())
    }
}

#[cfg(test)]
#[path = "tests/recovery_extension_tests.rs"]
mod extension_tests;

#[cfg(test)]
std::thread_local! {static CHECKPOINT_ENCODINGS:std::cell::Cell<u64>=const{std::cell::Cell::new(0)};}
