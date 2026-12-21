use crate::{ApplyResult, Manager, model::*};
use onlyalpha_json::{compact_bytes, parse_record, validate_record};
use serde_json::{Value, json};
use std::sync::Arc;

#[derive(Debug)]
pub(crate) struct CachedCheckpoint {
    bytes: Vec<u8>,
    fingerprint: String,
    record: Arc<Value>,
}

#[cfg(test)]
std::thread_local! {
    static CHECKPOINT_ENCODINGS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}
impl Manager {
    /// 返回状态内的订单数组与完整订单检查点摘要，不缓存完整日志。
    pub fn checkpoint_orders(&self) -> (Value, String) {
        let mut state = self.state_record();
        let fingerprint = self.journal.checkpoint_fingerprint(1, &self.config, &state);
        (state["orders"].take(), fingerprint)
    }

    /// 仅在已有缓存时借用该版本的完整原件，不创建额外检查点。
    pub fn cached_checkpoint_record(&self) -> Option<(Arc<Value>, String)> {
        self.checkpoint_cache.get().map(|checkpoint| {
            (
                Arc::clone(&checkpoint.record),
                checkpoint.fingerprint.clone(),
            )
        })
    }

    fn cached_checkpoint(&self) -> &CachedCheckpoint {
        self.checkpoint_cache.get_or_init(|| {
            #[cfg(test)]
            CHECKPOINT_ENCODINGS.with(|count| count.set(count.get() + 1));
            let mut record = json!({"schema_version":1,"config":self.config});
            record["journal"] = Value::Array(
                self.journal
                    .iter()
                    .map(|row| row.as_ref().clone())
                    .collect(),
            );
            record["state"] = self.state_record();
            let bytes = compact_bytes(&record);
            CachedCheckpoint {
                fingerprint: digest(&bytes),
                bytes,
                record: Arc::new(record),
            }
        })
    }
    pub(crate) fn checkpoint_len(&self) -> usize {
        self.cached_checkpoint().bytes.len()
    }
    pub fn checkpoint(&self) -> Result<(Vec<u8>, String), Error> {
        let checkpoint = self.cached_checkpoint();
        Ok((checkpoint.bytes.clone(), checkpoint.fingerprint.clone()))
    }
    /// Exact immutable JSON used by the original canonical checkpoint encoder.
    /// This representation grants no Store, source, Ready or execution authority.
    pub fn checkpoint_record(&self) -> Result<(Arc<Value>, String), Error> {
        let checkpoint = self.cached_checkpoint();
        Ok((
            Arc::clone(&checkpoint.record),
            checkpoint.fingerprint.clone(),
        ))
    }
    pub fn restore(&mut self, bytes: &[u8], expected_digest: &str) -> Result<(), Error> {
        fingerprint(expected_digest)?;
        if digest(bytes) != expected_digest {
            return Err(err("ORDER_CHECKPOINT_DIGEST_OR_BOUND"));
        }
        let value = parse_record(bytes, bytes.len())
            .map_err(|_| err("ORDER_CHECKPOINT_NONCANONICAL_OR_CONTEXT"))?;
        if compact_bytes(&value) != bytes {
            return Err(err("ORDER_CHECKPOINT_NONCANONICAL_OR_CONTEXT"));
        }
        self.restore_checked_record(&value)
    }

    /// Restores an already decoded checkpoint using a caller-held exact fingerprint.
    pub fn restore_record(&mut self, value: &Value, expected_digest: &str) -> Result<(), Error> {
        fingerprint(expected_digest)?;
        validate_record(value).map_err(|_| err("ORDER_CHECKPOINT_NONCANONICAL_OR_CONTEXT"))?;
        let bytes = compact_bytes(value);
        if digest(&bytes) != expected_digest {
            return Err(err("ORDER_CHECKPOINT_DIGEST_OR_BOUND"));
        }
        self.restore_checked_record(value)
    }

    fn restore_checked_record(&mut self, value: &Value) -> Result<(), Error> {
        let r = row(value, &["config", "journal", "state"])?;
        if r["config"] != self.config {
            return Err(err("ORDER_CHECKPOINT_NONCANONICAL_OR_CONTEXT"));
        }
        let journal = r["journal"]
            .as_array()
            .ok_or_else(|| err("ORDER_CHECKPOINT_JOURNAL_INVALID"))?;
        let mut candidate = if self.journal.is_segmented() {
            Self::new_finite_cash(self.config.clone())?
        } else {
            Self::new(self.config.clone())?
        };
        for item in journal {
            if candidate.apply(item)?.result != ApplyResult::Applied {
                return Err(err("ORDER_CHECKPOINT_REPLAY_NOT_APPLIED"));
            }
        }
        if candidate.state_record() != r["state"] {
            return Err(err("ORDER_CHECKPOINT_STATE_MISMATCH"));
        }
        *self = candidate;
        Ok(())
    }
}

#[cfg(test)]
mod checkpoint_cache_tests {
    use super::*;
    const FIXTURE: &str = include_str!("../../../test-data/order/domain-inputs.json");
    fn config() -> Value {
        json!({"schema_version":1,"engine_id":"engine","runtime_id":"runtime","gateway_id":"gateway","generation":"a".repeat(64)})
    }
    fn create() -> Value {
        let fixture: Value = serde_json::from_str(FIXTURE).unwrap();
        json!({"schema_version":1,"op":"CREATE","cluster_id":"cluster","account_id":"account","request":fixture["request"],"cause":"b".repeat(64),"at":1})
    }
    fn local(op: &str, at: u64) -> Value {
        json!({"schema_version":1,"op":op,"cluster_id":"cluster","order_id":"runtime-ORDER-000001","at":at})
    }
    fn fee() -> Value {
        let fixture: Value = serde_json::from_str(FIXTURE).unwrap();
        let mut command = local("FEE", 1);
        command["contract"] = fixture["fee_contract"].clone();
        command["contract"]["schema_version"] = json!(1);
        command
    }
    fn exact_original(owner: &Manager) -> Arc<Value> {
        // Independent original encoder expression: no cache value is used to
        // construct the expected canonical bytes or fingerprint.
        let journal = owner
            .journal
            .iter()
            .map(|entry| entry.as_ref().clone())
            .collect::<Vec<Value>>();
        let original = json!({"schema_version":1,"config":owner.config,"journal":journal,"state":owner.state_record()});
        let bytes = serde_json::to_vec(&original).unwrap();
        assert_eq!(owner.checkpoint_len(), bytes.len());
        let expected = digest(&bytes);
        let (record, fingerprint) = owner.checkpoint_record().unwrap();
        assert_eq!(record.as_ref(), &original);
        assert_eq!(serde_json::to_vec(record.as_ref()).unwrap(), bytes);
        assert_eq!(fingerprint, expected);
        assert_eq!(owner.checkpoint().unwrap(), (bytes, expected));
        record
    }

    #[test]
    fn command_byte_limit_preserves_order_state_and_numbering_in_both_profiles() {
        fn command(request: &str, bytes: usize) -> Value {
            let mut command = create();
            command["request"]["request_id"]["value"] = json!(request);
            // 保留多字节文本和需要转义的引号，按独立编码得到的字节差补齐合法元数据。
            command["request"]["metadata"] = json!({"note":"委托\"","padding":""});
            let used = serde_json::to_vec(&command).unwrap().len();
            command["request"]["metadata"]["padding"] = json!("x".repeat(bytes - used));
            assert_eq!(serde_json::to_vec(&command).unwrap().len(), bytes);
            command
        }

        assert_eq!(Manager::MAX_COMMAND_BYTES, 32_768);
        let below = command("request-1", 32_767);
        let over = command("request-2", 32_769);
        let exact = command("request-2", 32_768);
        for mut owner in [
            Manager::new(config()).unwrap(),
            Manager::new_finite_cash(config()).unwrap(),
        ] {
            let first = owner.apply(&below).unwrap();
            assert_eq!(first.result, ApplyResult::Applied);
            assert!(owner.recorded_commands().eq([&below]));
            let before = exact_original(&owner);
            assert_eq!(owner.apply(&over).unwrap_err().0, "ORDER_COMMAND_BOUND");
            assert_eq!(exact_original(&owner), before);
            assert!(owner.recorded_commands().eq([&below]));
            assert_eq!(owner.open("cluster"), [first.snapshot.unwrap()]);
            assert!(
                owner
                    .find_by_client("cluster", "runtime-CLIENT-000002")
                    .unwrap()
                    .is_none()
            );

            let second = owner.apply(&exact).unwrap();
            assert_eq!(second.result, ApplyResult::Applied);
            assert_eq!(
                second.snapshot.unwrap().order_id().value(),
                "runtime-ORDER-000002"
            );
            assert_eq!(owner.sequence, 2);
            assert_eq!(owner.journal[1].as_ref(), &exact);
            assert!(owner.recorded_commands().eq([&below, &exact]));
        }
    }

    #[test]
    fn canonical_checkpoint_cache_counts_cold_warm_and_both_actual_commit_paths() {
        let mut owner = Manager::new(config()).unwrap();
        CHECKPOINT_ENCODINGS.with(|count| count.set(0));
        let empty = exact_original(&owner);
        for _ in 0..3 {
            assert!(Arc::ptr_eq(&empty, &exact_original(&owner)));
        }
        assert_eq!(CHECKPOINT_ENCODINGS.with(std::cell::Cell::get), 1);
        let mut invalid = create();
        invalid["cause"] = json!("bad");
        assert!(owner.apply(&invalid).is_err());
        assert!(Arc::ptr_eq(&empty, &exact_original(&owner)));
        assert_eq!(owner.apply(&create()).unwrap().result, ApplyResult::Applied);
        let created = exact_original(&owner);
        assert!(!Arc::ptr_eq(&empty, &created));
        assert_eq!(CHECKPOINT_ENCODINGS.with(std::cell::Cell::get), 2);
        assert_eq!(
            owner.apply(&local("BEGIN_SUBMIT", 2)).unwrap().result,
            ApplyResult::Invalid
        );
        assert_eq!(
            owner.apply(&create()).unwrap().result,
            ApplyResult::Duplicate
        );
        let mut conflict = create();
        conflict["cause"] = json!("c".repeat(64));
        assert_eq!(
            owner.apply(&conflict).unwrap().result,
            ApplyResult::Conflict
        );
        assert!(Arc::ptr_eq(&created, &exact_original(&owner)));
        assert_eq!(CHECKPOINT_ENCODINGS.with(std::cell::Cell::get), 2);
        owner.apply(&fee()).unwrap();
        let funded = exact_original(&owner);
        assert!(!Arc::ptr_eq(&created, &funded));
        assert_eq!(CHECKPOINT_ENCODINGS.with(std::cell::Cell::get), 3);
        let mut detached = Arc::clone(&funded);
        Arc::make_mut(&mut detached)["state"] = Value::Null;
        assert_ne!(detached, funded);
        assert!(Arc::ptr_eq(&funded, &exact_original(&owner)));
        let inventory = owner.snapshots().collect::<Vec<_>>();
        assert_eq!(inventory.len(), 1);
        drop(inventory);
        owner.get("cluster", "runtime-ORDER-000001").unwrap();
        owner.submission("cluster", "runtime-ORDER-000001").unwrap();
        assert!(Arc::ptr_eq(&funded, &exact_original(&owner)));
        assert_eq!(CHECKPOINT_ENCODINGS.with(std::cell::Cell::get), 3);
    }
    #[test]
    fn finite_cash_keeps_terminal_orders_and_exact_aliases_across_segments() {
        let mut bounded = Manager::new(config()).unwrap();
        let mut owner = Manager::new_finite_cash(config()).unwrap();
        let mut command = create();
        let mut fail = local("FAIL", 2);
        fail["failure"] = json!({"schema_version":1,"code":"LOCAL","message":"not dispatched"});
        for i in 1..=1000 {
            let order = format!("runtime-ORDER-{i:06}");
            command["request"]["request_id"]["value"] = json!(format!("request-{i}"));
            fail["order_id"] = json!(order);
            if i <= 64 {
                assert_eq!(
                    bounded.apply(&command).unwrap().result,
                    ApplyResult::Applied
                );
                assert_eq!(bounded.apply(&fail).unwrap().result, ApplyResult::Applied);
            } else if i == 65 {
                let before = bounded.checkpoint().unwrap();
                assert_eq!(
                    bounded.apply(&command).unwrap_err().0,
                    "ORDER_CAPACITY_EXHAUSTED"
                );
                assert_eq!(bounded.checkpoint().unwrap(), before);
            }
            let outcome = owner.apply(&command).unwrap();
            assert_eq!(outcome.result, ApplyResult::Applied);
            assert_eq!(outcome.snapshot.unwrap().order_id().value(), order);
            assert_eq!(owner.open("cluster").len(), 1);
            if matches!(i, 63..=65 | 1000) {
                assert_eq!(owner.snapshots().count(), i);
                assert_eq!(owner.recent("cluster", 64).unwrap().len(), i.min(64));
                assert_eq!(
                    owner.recent("cluster", 1).unwrap()[0].order_id().value(),
                    order
                );
            }
            assert_eq!(owner.apply(&fail).unwrap().result, ApplyResult::Applied);
            assert!(owner.open("cluster").is_empty());
        }
        let checkpoint = owner.checkpoint().unwrap();
        let mut recovered = Manager::new_finite_cash(config()).unwrap();
        recovered.restore(&checkpoint.0, &checkpoint.1).unwrap();
        assert!(bounded.restore(&checkpoint.0, &checkpoint.1).is_err());
        for manager in [&mut owner, &mut recovered] {
            for i in [1, 63, 64, 65, 1000] {
                let client = format!("runtime-CLIENT-{i:06}");
                let found = manager.find_by_client("cluster", &client).unwrap().unwrap();
                assert_eq!(found.order_id().value(), format!("runtime-ORDER-{i:06}"));
                assert!(manager.find_by_client("other", &client).is_err());
            }
            let duplicate = manager.apply(&create()).unwrap();
            assert_eq!(duplicate.result, ApplyResult::Duplicate);
            assert_eq!(
                duplicate.snapshot.unwrap().order_id().value(),
                "runtime-ORDER-000001"
            );
            let mut conflict = create();
            conflict["cause"] = json!("c".repeat(64));
            assert_eq!(
                manager.apply(&conflict).unwrap().result,
                ApplyResult::Conflict
            );
            assert_eq!(manager.checkpoint().unwrap(), checkpoint);
        }
        let mut forged = owner.checkpoint_record().unwrap().0;
        Arc::make_mut(&mut forged)["journal"][128]["cause"] = json!("d".repeat(64));
        let bytes = compact_bytes(&forged);
        assert!(recovered.restore(&bytes, &digest(&bytes)).is_err());
        assert_eq!(recovered.checkpoint().unwrap(), checkpoint);
    }

    #[test]
    fn cold_order_previews_encode_the_same_prefix_once_and_commit_independently() {
        let mut owner = Manager::new(config()).unwrap();
        owner.apply(&create()).unwrap();
        CHECKPOINT_ENCODINGS.with(|count| count.set(0));
        let mut next = create();
        next["request"]["request_id"]["value"] = json!("second-order");
        for _ in 0..3 {
            let mut preview = owner.clone();
            assert_eq!(preview.apply(&next).unwrap().result, ApplyResult::Applied);
            assert_eq!(preview.snapshots().count(), 2);
            assert_eq!(owner.snapshots().count(), 1);
        }
        let original = exact_original(&owner);
        assert_eq!(CHECKPOINT_ENCODINGS.with(std::cell::Cell::get), 1);
        owner.apply(&fee()).unwrap();
        assert_ne!(exact_original(&owner), original);
        assert_eq!(CHECKPOINT_ENCODINGS.with(std::cell::Cell::get), 2);
    }
    #[test]
    fn checkpoint_cache_clone_mutation_restore_and_refusal_are_isolated() {
        let mut owner = Manager::new(config()).unwrap();
        owner.apply(&create()).unwrap();
        let original = exact_original(&owner);
        let mut fork = owner.clone();
        assert!(Arc::ptr_eq(&original, &exact_original(&fork)));
        fork.apply(&fee()).unwrap();
        let funded = exact_original(&fork);
        assert!(Arc::ptr_eq(&original, &exact_original(&owner)));
        owner.apply(&fee()).unwrap();
        assert_eq!(exact_original(&owner), funded);
        assert!(!Arc::ptr_eq(&funded, &exact_original(&owner)));
        fork.apply(&local("BEGIN_SUBMIT", 2)).unwrap();
        let submitted = exact_original(&fork);
        assert_ne!(submitted, exact_original(&owner));
        assert_eq!(owner.apply(&fee()).unwrap().result, ApplyResult::Duplicate);
        assert_eq!(
            fork.apply(&local("BEGIN_SUBMIT", 3)).unwrap().result,
            ApplyResult::Invalid
        );
        assert!(Arc::ptr_eq(&submitted, &exact_original(&fork)));
        let wire = fork.checkpoint().unwrap();
        let mut restored = Manager::new(config()).unwrap();
        restored.restore(&wire.0, &wire.1).unwrap();
        assert_eq!(exact_original(&restored), submitted);
        let before_failure = exact_original(&restored);
        let mut corrupt = wire.0.clone();
        corrupt.push(b' ');
        assert!(restored.restore(&corrupt, &wire.1).is_err());
        let mut corrupt: Value = serde_json::from_slice(&wire.0).unwrap();
        corrupt["state"]["sequence"] = json!(999);
        let bad = serde_json::to_vec(&corrupt).unwrap();
        assert!(restored.restore(&bad, &digest(&bad)).is_err());
        assert!(restored.restore_record(&corrupt, &digest(&bad)).is_err());
        assert!(
            restored
                .restore_record(&submitted, &"0".repeat(64))
                .is_err()
        );
        assert!(Arc::ptr_eq(&before_failure, &exact_original(&restored)));
        restored.restore_record(&submitted, &wire.1).unwrap();
        assert_eq!(restored.checkpoint().unwrap(), wire);
        assert_eq!(exact_original(&restored), submitted);
        assert!(Arc::ptr_eq(&submitted, &exact_original(&fork)));
    }
}
