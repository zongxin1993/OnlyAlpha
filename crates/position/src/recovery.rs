use crate::{Manager, Status, manager::CachedCheckpoint, model::*};
use onlyalpha_json::{compact_bytes, parse_record, validate_record};
use serde_json::{Value, json};
use std::sync::Arc;

#[cfg(test)]
std::thread_local! {
    pub(crate) static CHECKPOINT_ENCODINGS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    // 仅计构造缓存时复制的命令条数、参与摘要的规范字节数与摘要次数。
    pub(crate) static CACHE_WORK: std::cell::Cell<(usize, usize, usize)> = const { std::cell::Cell::new((0, 0, 0)) };
    // 恢复校验只计规范字节的重编码与摘要，包括被拒绝的原件。解析及限额预检另计。
    pub(crate) static RESTORE_WORK: std::cell::Cell<RestoreWork> = const { std::cell::Cell::new(RestoreWork {
        encodings: 0, encoded_bytes: 0, digests: 0, hashed_bytes: 0,
    }) };
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct RestoreWork {
    pub encodings: usize,
    pub encoded_bytes: usize,
    pub digests: usize,
    pub hashed_bytes: usize,
}

fn restore_bytes(value: &Value) -> Vec<u8> {
    let bytes = compact_bytes(value);
    #[cfg(test)]
    RESTORE_WORK.with(|work| {
        let mut current = work.get();
        current.encodings += 1;
        current.encoded_bytes += bytes.len();
        work.set(current);
    });
    bytes
}

fn restore_digest(bytes: &[u8]) -> String {
    #[cfg(test)]
    RESTORE_WORK.with(|work| {
        let mut current = work.get();
        current.digests += 1;
        current.hashed_bytes += bytes.len();
        work.set(current);
    });
    digest(bytes)
}

impl Manager {
    pub(crate) fn cached_checkpoint(&self) -> Result<&CachedCheckpoint, Error> {
        if let Some(checkpoint) = self.checkpoint_cache.get() {
            return Ok(checkpoint.as_ref());
        }
        #[cfg(test)]
        CHECKPOINT_ENCODINGS.with(|count| count.set(count.get() + 1));
        let mut record = json!({"schema_version":2,"config":self.config});
        // 直接移入已构造的完整状态，避免 json! 再遍历并复制全部历史。
        record["state"] = self.state();
        record["journal"] = Value::Array(self.journal().cloned().collect());
        onlyalpha_json::validate_record(&record)
            .map_err(|_| err("POSITION_CHECKPOINT_ENCODING"))?;
        let bytes = compact_bytes(&record);
        let fingerprint = digest(&bytes);
        #[cfg(test)]
        CACHE_WORK.with(|work| {
            let (commands, encoded, digests) = work.get();
            work.set((
                commands + record["journal"].as_array().unwrap().len(),
                encoded + bytes.len(),
                digests + 1,
            ));
        });
        let checkpoint = CachedCheckpoint {
            bytes,
            fingerprint,
            record: Arc::new(record),
            valuation_trades: std::sync::OnceLock::new(),
        };
        let _ = self.checkpoint_cache.set(Arc::new(checkpoint));
        // Shared readers observe the same immutable accepted owner state.
        Ok(self
            .checkpoint_cache
            .get()
            .expect("checkpoint initialized")
            .as_ref())
    }
    pub fn checkpoint(&self) -> Result<(Vec<u8>, String), Error> {
        let checkpoint = self.cached_checkpoint()?;
        Ok((checkpoint.bytes.clone(), checkpoint.fingerprint.clone()))
    }
    /// Borrow the original complete canonical checkpoint as immutable data.
    /// This representation grants no execution, source, Ready or restore proof.
    pub fn checkpoint_record(&self) -> Result<(Arc<Value>, String), Error> {
        let checkpoint = self.cached_checkpoint()?;
        Ok((
            Arc::clone(&checkpoint.record),
            checkpoint.fingerprint.clone(),
        ))
    }
    pub fn restore(&mut self, bytes: &[u8], expected: &str) -> Result<(), Error> {
        fingerprint(&json!(expected))?;
        if restore_digest(bytes) != expected {
            return Err(err("POSITION_CHECKPOINT_DIGEST"));
        }
        let value = if self.finite.is_some() || self.minute.is_some() {
            let work = bytes
                .len()
                .checked_mul(64)
                .ok_or_else(|| err("POSITION_TECHNICAL_WORK"))?;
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
        .map_err(|_| err("POSITION_CHECKPOINT_CANONICAL_OR_CONTEXT"))?;
        if restore_bytes(&value) != bytes {
            return Err(err("POSITION_CHECKPOINT_CANONICAL_OR_CONTEXT"));
        }
        self.restore_checked_record(&value)
    }

    /// Restores an already decoded checkpoint using a caller-held exact fingerprint.
    pub fn restore_record(&mut self, value: &Value, expected: &str) -> Result<(), Error> {
        fingerprint(&json!(expected))?;
        validate_record(value).map_err(|_| err("POSITION_CHECKPOINT_CANONICAL_OR_CONTEXT"))?;
        let bytes = restore_bytes(value);
        if restore_digest(&bytes) != expected {
            return Err(err("POSITION_CHECKPOINT_DIGEST"));
        }
        self.restore_checked_record(value)
    }

    fn restore_checked_record(&mut self, value: &Value) -> Result<(), Error> {
        let r = checkpoint_row(value, &["config", "journal", "state"])?;
        if r["config"] != self.config {
            return Err(err("POSITION_CHECKPOINT_CANONICAL_OR_CONTEXT"));
        }
        let journal = r["journal"]
            .as_array()
            .ok_or_else(|| err("POSITION_CHECKPOINT_JOURNAL"))?;
        let mut candidate = if self.finite.is_some() {
            if r["state"]["commands"]
                .as_object()
                .is_none_or(|commands| commands.len() != journal.len())
            {
                return Err(err("POSITION_CHECKPOINT_COMMANDS"));
            }
            Self::new_finite_cash(self.config.clone())?
        } else if self.minute.is_some() {
            Self::new_minute_replay(self.config.clone())?
        } else {
            Self::new(self.config.clone())?
        };
        for item in journal {
            let next = next_version(candidate.state.sequence)?;
            if !matches!(
                candidate.apply(item)?.status,
                Status::Applied | Status::Stale | Status::Duplicate
            ) || candidate.state.sequence != next
            {
                return Err(err("POSITION_CHECKPOINT_REPLAY"));
            }
        }
        if candidate.state() != r["state"] {
            return Err(err("POSITION_CHECKPOINT_STATE"));
        }
        *self = candidate;
        Ok(())
    }
}

#[cfg(test)]
#[path = "tests/checkpoint_cache_tests.rs"]
mod checkpoint_cache_tests;
