use super::*;
use crate::{
    CommitIntent, Record, WorkingState, coordinate, support, verify_finite_backtest_result,
};
use onlyalpha_account::CashFlowMetric;

fn ready_source(config: Value) -> support::Harness {
    let mut harness = support::Harness::new(config).unwrap();
    for input in [
        support::open(1, "BUY"),
        support::stage(2, 1, "UNKNOWN"),
        support::fill(3, 1, "4", "10.00", "1.00"),
    ] {
        append(&mut harness, &input);
    }
    harness
}

fn append(harness: &mut support::Harness, input: &Value) -> String {
    let prepared = harness
        .prepare(input)
        .unwrap_or_else(|error| panic!("{} at {}: {error}", input["op"], input["time"]));
    coordinate(&mut harness.store, &mut harness.components, &prepared).unwrap();
    prepared.id().to_owned()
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
            store: &harness.store,
            at: 2,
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

struct BrokenPrefix<'a> {
    store: &'a support::MemoryStore,
    at: u64,
    unavailable: bool,
}

impl Store for BrokenPrefix<'_> {
    fn head(&self) -> Result<u64, Error> {
        self.store.head()
    }

    fn get(&self, sequence: u64) -> Result<Option<Record>, Error> {
        if sequence != self.at {
            return self.store.get(sequence);
        }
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

#[test]
fn cash_flow_performance_uses_first_ready_time_and_account_ending_observation() {
    const END: u64 = 365 * 86_400_000_000_000 + 1;
    let mut harness = ready_source(support::config());
    let first_transaction = harness.store.rows[0].prepared().id().to_owned();
    // The existing second-order fee contract was frozen at nanosecond 5.
    append(&mut harness, &support::open(5, "SELL"));

    let account = harness.components.account.snapshot();
    let position = harness.components.position.checkpoint().unwrap().1;
    let mut valuation = support::input(
        6,
        "VALUATION",
        json!({
            "schema_version": 1, "valuation": "cash-flow-end", "version": 1,
            "position_evidence": position, "economic_version": account["economic_version"],
            "marks": [{
                "schema_version": 1, "instrument": "600000.XSHG", "mark": "12.00",
                "source_ref": "cash-flow-mark", "family": "CLOSED_BAR", "version": 1,
                "time": END, "as_of_sequence": 6,
            }],
        }),
    );
    valuation["time"] = json!(END);
    let valuation_transaction = append(&mut harness, &valuation);
    let before = harness
        .components
        .cash_flow_performance(&harness.store)
        .unwrap();
    let RuntimeCashFlowWindow::FirstReadyTransaction {
        transaction,
        account,
    } = before.window()
    else {
        panic!("a complete nonempty Ready prefix has a window");
    };
    assert_eq!(transaction, &first_transaction);
    assert_eq!(account.start().time_nanos(), 1);
    assert_eq!(account.start().sequence(), 0);
    assert_eq!(account.end().time_nanos(), i128::from(END));
    assert!(account.end().command_hash().is_some());
    assert_eq!(account.report().start.equity, Some("1000".parse().unwrap()));
    assert_eq!(account.report().end.equity, Some("1007".parse().unwrap()));
    assert!(account.flows().is_empty());
    let expected = CashFlowMetric::Value("0.007".parse().unwrap());
    assert_eq!(account.report().time_weighted, expected);
    assert_eq!(account.report().money_weighted, expected);
    assert_eq!(before.source()["time"], END);
    assert_eq!(
        before.source()["head"]["transaction"],
        valuation_transaction
    );
    assert_eq!(
        before.source()["owners"][2]["checkpoint"],
        account.checkpoint()
    );

    let mut dispatch = support::stage(7, 2, "DISPATCHED");
    dispatch["time"] = json!(END + 1);
    let dispatch_transaction = append(&mut harness, &dispatch);
    let after = harness
        .components
        .cash_flow_performance(&harness.store)
        .unwrap();
    assert_eq!(after.source()["time"], END + 1);
    assert_eq!(after.source()["head"]["transaction"], dispatch_transaction);
    assert_ne!(before.source()["head"], after.source()["head"]);
    assert_eq!(after.window(), before.window());
}

#[test]
fn cash_flow_performance_distinguishes_empty_ready_and_invalid_sources() {
    let mut empty = support::Harness::new(support::config()).unwrap();
    let result = empty
        .components
        .cash_flow_performance(&empty.store)
        .unwrap();
    assert_eq!(result.window(), &RuntimeCashFlowWindow::EmptyReadyPrefix);
    assert_eq!(result.source()["sequence"], 0);
    assert!(result.source()["head"].is_null());
    assert!(result.source()["time"].is_null());

    let pending = empty.prepare(&support::open(1, "BUY")).unwrap();
    empty.install_projection(&pending, 0).unwrap();
    assert_eq!(
        empty
            .components
            .cash_flow_performance(&empty.store)
            .unwrap_err()
            .0,
        "EXECUTION_NOT_PROJECTION_READY"
    );

    let harness = ready_source(support::config());
    let owner = &harness.components;
    assert_eq!(
        owner
            .cash_flow_performance(&support::MemoryStore::default())
            .unwrap_err()
            .0,
        "EXECUTION_NOT_PROJECTION_READY"
    );
    for (unavailable, expected) in [
        (false, "EXECUTION_READY_SOURCE_MISSING"),
        (true, "TEST_STORE_UNAVAILABLE"),
    ] {
        let broken = BrokenPrefix {
            store: &harness.store,
            at: 2,
            unavailable,
        };
        assert_eq!(
            owner.cash_flow_performance(&broken).unwrap_err().0,
            expected
        );
    }
    let mut unready = harness.store.clone();
    unready.rows[1] = unready.rows[1].with_observed_flags(false, false).unwrap();
    assert_eq!(
        owner.cash_flow_performance(&unready).unwrap_err().0,
        "EXECUTION_READY_SOURCE_CONFLICT"
    );

    let mut config = support::config();
    config["initial_cash"] = json!("1100.00");
    config["capitals"]["cluster"] = json!("1100.00");
    let foreign = ready_source(config);
    assert_eq!(
        owner.cash_flow_performance(&foreign.store).unwrap_err().0,
        "EXECUTION_READY_SOURCE_CONFLICT"
    );
}

#[test]
fn cash_change_is_outside_official_execution_and_finite_result_operations() {
    let mut configuration = support::config();
    configuration["schema_version"] = json!(2);
    configuration["account_checkpoint_version"] = json!(5);
    let harness = support::Harness::new(configuration.clone()).unwrap();
    let cash_change = support::input(
        1,
        "CASH_CHANGE",
        json!({
            "schema_version": 1, "change": "deposit", "kind": "DEPOSIT",
            "amount": "50.00", "source_fact": "cash-source",
        }),
    );
    assert_eq!(
        harness.prepare(&cash_change).unwrap_err().0,
        "EXECUTION_OPERATION"
    );

    let kernel = "a".repeat(64);
    let pin = "b".repeat(64);
    let binding =
        json!({"configuration":hash(&configuration),"kernel_artifact":kernel,"input_pin":pin});
    let owner = WorkingState::new(configuration.clone()).unwrap();
    let completed = owner.finish(&[], &binding, 0, 1).unwrap();
    let verify = |result: &Value| {
        verify_finite_backtest_result(
            result,
            completed.account_checkpoint(),
            &configuration,
            &kernel,
            &pin,
            0,
            1,
        )
    };
    verify(completed.result()).unwrap();
    let mut altered = completed.result().clone();
    altered["facts"] = json!([{
        "sequence": 1, "transaction": format!("ETX-{}", hash(&cash_change)),
        "input": cash_change,
    }]);
    assert_eq!(verify(&altered).err().unwrap().0, "RESULT_FINITE_FACT");
}

#[test]
fn cash_flow_performance_rejects_the_perpetual_account_profile() {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../../test-data/execution/linear-perpetual.json"
    ))
    .unwrap();
    let mut config = fixture["config"].clone();
    config["perpetual"]["source_rows"] = json!([]);
    config["perpetual"]["source_cut_sha256"] = json!(digest(b"[]"));
    let harness = support::Harness::new(config).unwrap();
    assert_eq!(
        harness
            .components
            .cash_flow_performance(&harness.store)
            .unwrap_err()
            .0,
        "EXECUTION_CASH_FLOW_ACCOUNT_UNSUPPORTED"
    );
}
