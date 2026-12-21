use super::*;
use crate::support;
use onlyalpha_domain::{fee::OnlyOrderFeePolicyBinding, time::OnlyTimestamp};
use serde_json::json;

#[path = "pending_cash_orders.rs"]
mod pending_cash_orders;

fn finite_owner() -> (WorkingState, Value) {
    let mut configuration = support::config();
    configuration["schema_version"] = json!(2);
    configuration["account_checkpoint_version"] = json!(5);
    let binding = json!({
        "configuration": hash(&configuration),
        "kernel_artifact": "a".repeat(64),
        "input_pin": "b".repeat(64),
    });
    (
        WorkingState::for_run(configuration, &hash(&binding)).unwrap(),
        binding,
    )
}

fn observe(owner: &mut WorkingState, input: &Value) -> CashFillObservation {
    let before = owner.cash_fill_before(input).unwrap();
    let step = owner.apply(input).unwrap();
    owner.cash_fill_after(before, &step).unwrap()
}

fn reseal_source(proof: &mut Value) {
    proof.as_object_mut().unwrap().remove("source_digest");
    proof["source_digest"] = json!(hash(proof));
}

fn reopen_at_close_time(time_ns: i64) -> [Value; 3] {
    let mut admission = support::open(9, "BUY");
    let mut submission = support::stage(10, 3, "UNKNOWN");
    let mut fill = support::fill(11, 3, "4", "10.00", "0.00");
    let order = support::order(3);
    let contract = &mut admission["payload"]["fee_contract"];
    let mut binding = OnlyOrderFeePolicyBinding::from_record(&contract["binding"])
        .unwrap()
        .input();
    binding.order_id = order.parse().unwrap();
    binding.bound_at = OnlyTimestamp::from_unix_nanos(time_ns.into());
    binding.fingerprint.clear();
    let binding = OnlyOrderFeePolicyBinding::create(binding).unwrap();
    contract["binding"] = binding.to_record();
    for bound in ["expected", "maximum"] {
        contract["estimate"][bound]["binding"] = binding.to_record();
        contract["estimate"][bound]["subject"]["order_id"] = binding.order_id().to_record();
    }
    contract["funding"]["order_id"] = binding.order_id().to_record();
    contract["funding"]["binding_fingerprint"] = json!(binding.fingerprint());
    admission["payload"]["order"] = json!(order);
    admission["payload"]["request"]["request_id"]["value"] = json!("request-3");
    admission["payload"]["market"]["request_digest"] =
        json!(hash(&admission["payload"]["request"]));
    fill["payload"]["fees"]["policy"] = json!(binding.fingerprint());
    reseal_source(&mut fill["payload"]["fees"]);
    for input in [&mut admission, &mut submission, &mut fill] {
        input["time"] = json!(time_ns);
    }
    [admission, submission, fill]
}

#[test]
fn completed_fills_keep_exact_book_pnl_reconciled_fees_and_same_time_reopen() {
    let (mut owner, binding) = finite_owner();
    let mut partial_close = support::fill(7, 2, "1", "12.00", "1.00");
    let mut final_close = support::fill(8, 2, "3", "12.00", "1.00");
    for input in [&mut partial_close, &mut final_close] {
        input["payload"]["fees"]["rebate_target"] = json!("0.50");
        reseal_source(&mut input["payload"]["fees"]);
    }
    let mut inputs = vec![
        support::open(1, "BUY"),
        support::stage(2, 1, "UNKNOWN"),
        support::fill(3, 1, "1", "9.99", "1.00"),
        support::fill(4, 1, "3", "10.00", "1.00"),
        support::open(5, "SELL"),
        support::stage(6, 2, "UNKNOWN"),
        partial_close,
        final_close,
    ];
    inputs.extend(reopen_at_close_time(8));
    assert!(owner.cash_allocation_snapshot().unwrap().is_none());
    let mut observations = Vec::new();
    for input in &inputs {
        if input["op"] == "FILL" {
            observations.push(observe(&mut owner, input));
        } else {
            owner.apply(input).unwrap();
        }
    }
    let ordinary_end = owner.cash_allocation_snapshot().unwrap();
    let (completed, fills) = owner
        .finish_with_cash_position_fills(&inputs, &binding, 0, 8, observations)
        .unwrap();
    let [open, add, partial, close, reopen] = fills.as_slice() else {
        panic!("expected one observation for every applied fill");
    };
    assert!(open.before.is_none());
    assert_eq!(open.after.quantity, "1".parse().unwrap());
    assert_eq!(add.before.as_ref(), Some(&open.after));
    assert_eq!(add.after.id, open.after.id);
    assert_eq!(add.after.remaining_cost, "39.99".parse().unwrap());
    assert_eq!(partial.before.as_ref(), Some(&add.after));
    assert_eq!(partial.after.id, open.after.id);
    assert_eq!(partial.after.quantity, "3".parse().unwrap());
    assert_eq!(partial.after.remaining_cost, "29.9925".parse().unwrap());
    assert_eq!(partial.after.realized_exact, "2.0025".parse().unwrap());
    assert_eq!(partial.charges, "1".parse().unwrap());
    assert_eq!(partial.rebates, "0.5".parse().unwrap());
    assert_eq!(close.before.as_ref(), Some(&partial.after));
    assert_eq!(close.after.id, open.after.id);
    assert!(close.after.quantity.is_zero());
    assert!(close.after.remaining_cost.is_zero());
    assert_eq!(close.after.realized_exact, "8.01".parse().unwrap());
    assert_eq!(close.trade, "trade-8");
    assert_eq!(close.order, support::order(2));
    assert_eq!(close.cluster, "cluster");
    assert_eq!(close.instrument, "600000.XSHG".parse().unwrap());
    assert_eq!(close.currency.code(), "CNY");
    assert_eq!(close.transaction, format!("ETX-{}", hash(&inputs[7])));
    assert_eq!(close.fee_instruction, "fee-8");
    assert!(close.charges.is_zero());
    assert!(close.rebates.is_zero());
    assert_eq!(reopen.before.as_ref(), Some(&close.after));
    assert_eq!(close.time_ns, reopen.time_ns);
    assert_eq!((close.execution_prefix, reopen.execution_prefix), (8, 11));
    assert_ne!(reopen.after.id, close.after.id);
    assert!(reopen.after.realized_exact.is_zero());
    assert_eq!(ordinary_end.as_ref(), Some(&reopen.after));

    let (mut ordinary, _) = finite_owner();
    for input in &inputs {
        ordinary.apply(input).unwrap();
    }
    let ordinary = ordinary.finish(&inputs, &binding, 0, 8).unwrap();
    assert_eq!(completed.result(), ordinary.result());
    assert_eq!(
        completed.account_checkpoint(),
        ordinary.account_checkpoint()
    );
}

#[test]
fn capture_requires_the_exact_immediate_fill_of_the_same_owner() {
    let (mut owner, _) = finite_owner();
    let (mut other, _) = finite_owner();
    let inputs = [support::open(1, "BUY"), support::stage(2, 1, "UNKNOWN")];
    for input in &inputs {
        owner.apply(input).unwrap();
        other.apply(input).unwrap();
    }
    let fill = support::fill(3, 1, "1", "10.00", "1.00");
    let mut changed = fill.clone();
    changed["source_ref"] = json!("other-source");
    let foreign = other.cash_fill_before(&fill).unwrap();
    let mismatched = owner.cash_fill_before(&changed).unwrap();
    let stale = owner.cash_fill_before(&fill).unwrap();
    let step = owner.apply(&fill).unwrap();
    for before in [foreign, mismatched] {
        assert_eq!(
            owner.cash_fill_after(before, &step).unwrap_err().0,
            "EXECUTION_CASH_FILL_PREFIX"
        );
    }
    owner
        .apply(&support::fill(4, 1, "3", "10.00", "1.00"))
        .unwrap();
    assert_eq!(
        owner.cash_fill_after(stale, &step).unwrap_err().0,
        "EXECUTION_CASH_FILL_PREFIX"
    );
    assert_eq!(
        owner.apply(&fill).unwrap_err().0,
        "EXECUTION_RUNTIME_SEQUENCE"
    );
    assert_eq!(
        owner.cash_allocation_snapshot().unwrap_err().0,
        "MEMORY_SESSION_FAILED"
    );
}

#[test]
fn completion_rejects_missing_duplicate_foreign_and_rebound_observations() {
    let inputs = [
        support::open(1, "BUY"),
        support::stage(2, 1, "UNKNOWN"),
        support::fill(3, 1, "1", "10.00", "1.00"),
        support::fill(4, 1, "3", "10.00", "1.00"),
    ];
    for mismatch in ["missing", "duplicate", "foreign", "rebound", "fee_history"] {
        let (mut owner, mut binding) = finite_owner();
        let (mut other, _) = finite_owner();
        for input in &inputs[..2] {
            owner.apply(input).unwrap();
            other.apply(input).unwrap();
        }
        let duplicate_before = owner.cash_fill_before(&inputs[2]).unwrap();
        let first_before = owner.cash_fill_before(&inputs[2]).unwrap();
        let step = owner.apply(&inputs[2]).unwrap();
        let first = owner.cash_fill_after(first_before, &step).unwrap();
        let duplicate = owner.cash_fill_after(duplicate_before, &step).unwrap();
        let foreign = observe(&mut other, &inputs[2]);
        let second = observe(&mut owner, &inputs[3]);
        let observations = match mismatch {
            "missing" => vec![first],
            "duplicate" => vec![first, duplicate],
            "foreign" => vec![foreign, second],
            "rebound" => {
                binding["input_pin"] = json!("c".repeat(64));
                vec![first, second]
            }
            "fee_history" => {
                Arc::make_mut(&mut owner.owners.meta)["fee_authority"]["history"] = json!([]);
                vec![first, second]
            }
            _ => unreachable!(),
        };
        let error = owner
            .finish_with_cash_position_fills(&inputs, &binding, 0, 4, observations)
            .err()
            .expect(mismatch);
        let expected = if mismatch == "fee_history" {
            "RECONCILIATION_FEE_HISTORY_UNAVAILABLE"
        } else {
            "EXECUTION_CASH_FILL_PREFIX"
        };
        assert_eq!(error.0, expected, "{mismatch}");
    }
}
