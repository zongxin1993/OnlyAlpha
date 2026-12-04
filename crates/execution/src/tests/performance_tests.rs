use super::*;
use crate::{CommitIntent, Record, coordinate, support};

fn ready_source(config: Value) -> support::Harness {
    let mut harness = support::Harness::new(config).unwrap();
    for input in [
        support::open(1, "BUY"),
        support::stage(2, 1, "UNKNOWN"),
        support::fill(3, 1, "4", "10.00", "1.00"),
    ] {
        let prepared = harness.prepare(&input).unwrap();
        coordinate(&mut harness.store, &mut harness.components, &prepared).unwrap();
    }
    harness
}

#[test]
fn performance_is_bound_to_the_exact_ready_owners() {
    let harness = ready_source(support::config());
    let genesis = OnlyTimestamp::from_unix_nanos(0.into());
    let owner = &harness.components;
    let performance = owner.performance(&harness.store, &genesis).unwrap();
    assert_eq!(
        digest(&performance.encode().unwrap()),
        "c6ec9ac32a5601cf022d96b124c5e5a0c04d09b704ecfdabea1159e8dcf8ce75"
    );
    assert_eq!(
        performance.record()["performance"]["summary"]["return_since_start"],
        "-0.00100000"
    );

    let mut config = support::config();
    config["initial_cash"] = json!("1100.00");
    config["capitals"]["cluster"] = json!("1100.00");
    let foreign = ready_source(config);
    assert_eq!(
        owner.performance(&foreign.store, &genesis).unwrap_err().0,
        "EXECUTION_READY_SOURCE_CONFLICT"
    );
    for unavailable in [false, true] {
        let broken = BrokenPrefix {
            head: harness.store.head().unwrap(),
            unavailable,
        };
        let error = owner.performance(&broken, &genesis).unwrap_err();
        assert_eq!(
            error.0,
            if unavailable {
                "TEST_STORE_UNAVAILABLE"
            } else {
                "EXECUTION_READY_SOURCE_MISSING"
            }
        );
    }
}

struct BrokenPrefix {
    head: u64,
    unavailable: bool,
}

impl Store for BrokenPrefix {
    fn head(&self) -> Result<u64, Error> {
        Ok(self.head)
    }

    fn get(&self, _: u64) -> Result<Option<Record>, Error> {
        if self.unavailable {
            return Err(err("TEST_STORE_UNAVAILABLE"));
        }
        Ok(None)
    }

    fn commit(&mut self, _: &CommitIntent) -> Result<Record, Error> {
        unreachable!()
    }

    fn mark_ready(&mut self, _: u64) -> Result<(), Error> {
        unreachable!()
    }

    fn acknowledge(&mut self, _: u64) -> Result<(), Error> {
        unreachable!()
    }
}
