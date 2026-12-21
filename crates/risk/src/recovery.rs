use crate::{Manager, manager::CachedCheckpoint, model::*};
use onlyalpha_json::{compact_bytes, parse_record, validate_record};
use serde_json::{Value, json};
use std::sync::Arc;
impl Manager {
    /// 返回组件终态和包含全部原命令的检查点摘要，不创建恢复原件。
    pub fn checkpoint_state(&self) -> (Value, String) {
        let state = self.state();
        let fingerprint = self.journal.checkpoint_fingerprint(1, &self.config, &state);
        (state, fingerprint)
    }

    fn checkpoint_value(&self, journal: Vec<Value>) -> Value {
        let mut record = json!({"schema_version":1,"config":self.config});
        record["journal"] = Value::Array(journal);
        record["state"] = self.state();
        record
    }

    pub(crate) fn checkpoint_size(&self, journal_bytes: usize) -> Option<usize> {
        // Replace the empty array with the full array, counting brackets once.
        let envelope =
            onlyalpha_json::measure(&self.checkpoint_value(Vec::new()), usize::MAX).ok()?;
        envelope.checked_add(journal_bytes.checked_sub(2)?)
    }

    fn cached_checkpoint(&self) -> Result<&CachedCheckpoint, Error> {
        if let Some(checkpoint) = self.checkpoint_cache.get() {
            return Ok(checkpoint.as_ref());
        }
        #[cfg(test)]
        CHECKPOINT_ENCODINGS.with(|n| n.set(n.get() + 1));
        let journal = self
            .journal
            .iter()
            .map(|row| row.as_ref().clone())
            .collect();
        let record = Arc::new(self.checkpoint_value(journal));
        let bytes = compact_bytes(record.as_ref());
        let fingerprint = digest(&bytes);
        let checkpoint = CachedCheckpoint {
            bytes,
            fingerprint,
            record,
        };
        let _ = self.checkpoint_cache.set(Arc::new(checkpoint));
        // Shared readers see the same immutable owner. Either this reader or
        // another successful set has now initialized the representation.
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

    /// Exact owning checkpoint JSON and its original byte fingerprint. This
    /// immutable data grants no Runtime source, Ready or execution authority.
    pub fn checkpoint_record(&self) -> Result<(Arc<Value>, String), Error> {
        let checkpoint = self.cached_checkpoint()?;
        Ok((
            Arc::clone(&checkpoint.record),
            checkpoint.fingerprint.clone(),
        ))
    }
    pub fn restore(&mut self, bytes: &[u8], expected: &str) -> Result<(), Error> {
        fp(&json!(expected))?;
        if digest(bytes) != expected {
            return Err(err("RISK_CHECKPOINT_DIGEST"));
        }
        let v = parse_record(bytes, bytes.len())
            .map_err(|_| err("RISK_CHECKPOINT_CONTEXT_OR_CANONICAL"))?;
        if compact_bytes(&v) != bytes {
            return Err(err("RISK_CHECKPOINT_CONTEXT_OR_CANONICAL"));
        }
        self.restore_checked_record(&v)
    }

    /// Restores an already decoded checkpoint using a caller-held exact fingerprint.
    pub fn restore_record(&mut self, v: &Value, expected: &str) -> Result<(), Error> {
        fp(&json!(expected))?;
        validate_record(v).map_err(|_| err("RISK_CHECKPOINT_CONTEXT_OR_CANONICAL"))?;
        let bytes = compact_bytes(v);
        if digest(&bytes) != expected {
            return Err(err("RISK_CHECKPOINT_DIGEST"));
        }
        self.restore_checked_record(v)
    }

    fn restore_checked_record(&mut self, v: &Value) -> Result<(), Error> {
        let r = row(v, &["config", "journal", "state"])?;
        if r["config"] != self.config {
            return Err(err("RISK_CHECKPOINT_CONTEXT_OR_CANONICAL"));
        }
        let journal = r["journal"]
            .as_array()
            .ok_or_else(|| err("RISK_CHECKPOINT_JOURNAL"))?;
        let mut candidate = if self.journal.is_segmented() {
            Self::new_finite_cash(self.config.clone())?
        } else {
            Self::new(self.config.clone())?
        };
        for c in journal {
            let before = candidate.journal.len();
            candidate.apply(c)?;
            if candidate.journal.len() != before + 1 {
                return Err(err("RISK_REPLAY_RECEIPT"));
            }
        }
        if candidate.journal.iter().map(Arc::as_ref).ne(journal.iter())
            || candidate.state() != r["state"]
        {
            return Err(err("RISK_CHECKPOINT_STATE"));
        }
        *self = candidate;
        Ok(())
    }
}

#[cfg(test)]
std::thread_local! {
    static CHECKPOINT_ENCODINGS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
#[path = "tests/checkpoint_tests.rs"]
mod checkpoint_tests;
