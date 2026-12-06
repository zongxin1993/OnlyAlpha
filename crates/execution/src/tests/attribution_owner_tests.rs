use super::*;
use crate::support;
use serde_json::json;

fn finite_configuration() -> (Value, Value) {
    let mut configuration = support::config();
    configuration["schema_version"] = json!(2);
    configuration["account_checkpoint_version"] = json!(5);
    let binding = json!({
        "configuration": hash(&configuration),
        "kernel_artifact": "a".repeat(64),
        "input_pin": "b".repeat(64),
    });
    (configuration, binding)
}

#[test]
fn selected_owner_cuts_preserve_completed_economics_and_applied_not_target_fees() {
    let (configuration, binding) = finite_configuration();
    let mut owner = WorkingState::for_run(configuration.clone(), &hash(&binding)).unwrap();
    let mut inputs = vec![
        support::open(1, "BUY"),
        support::stage(2, 1, "UNKNOWN"),
        support::fill(3, 1, "1", "10.00", "1.00"),
        support::fill(4, 1, "3", "10.00", "1.00"),
    ];
    for input in &inputs {
        owner.apply(input).unwrap();
    }
    assert_eq!(
        owner.attribution_cut(None).unwrap_err().0,
        "ATTRIBUTION_OWNER_VALUATION_REQUIRED"
    );
    let valuation = support::input(
        5,
        "VALUATION",
        json!({"schema_version":1,"valuation":"close-5","version":5,
            "position_evidence":owner.owners.payload_digest(1).unwrap(),
            "economic_version":owner.account_snapshot().unwrap()["economic_version"],
            "marks":[{"schema_version":1,"instrument":"600000.XSHG","mark":"12.00",
                "source_ref":"close-mark-5","family":"CLOSED_BAR","version":5,"time":5,"as_of_sequence":5}]}),
    );
    let step = owner.apply(&valuation).unwrap();
    let start = owner.attribution_cut(Some(&step)).unwrap();
    inputs.push(valuation);
    // Order 2 is bound to ns 5. Its admission follows the close at ns 5 in
    // execution order, so it belongs to the selected interval.
    let mut sell = support::open(6, "SELL");
    sell["time"] = sell["payload"]["fee_contract"]["binding"]["bound_at"]["unix_nanos"].clone();
    let closing_inputs = [
        sell,
        support::stage(7, 2, "UNKNOWN"),
        support::fill(8, 2, "1", "12.00", "1.00"),
        support::fill(9, 2, "3", "12.00", "1.00"),
    ];
    for input in &closing_inputs {
        owner.apply(input).unwrap();
    }
    assert!(owner.attribution_cut(Some(&step)).is_err());
    let end = owner.attribution_cut(None).unwrap();
    inputs.extend(closing_inputs);
    let (completed, window) = owner
        .finish_with_attribution(&inputs, &binding, 0, 9, start, end)
        .unwrap();
    assert_eq!(window.start.execution_prefix(), 5);
    assert_eq!(window.start.cash(), &"959".parse().unwrap());
    assert_eq!(window.start.market_value(), &"48".parse().unwrap());
    assert_eq!(window.start.equity(), &"1007".parse().unwrap());
    assert_eq!(window.start.valuation_source_ref(), Some("close-mark-5"));
    assert_eq!(window.start.positions().len(), 1);
    assert_eq!(
        window.start.positions()[0].instrument,
        "600000.XSHG".parse().unwrap()
    );
    assert_eq!(
        window.start.positions()[0].market_value,
        "48".parse().unwrap()
    );
    assert_eq!(window.start.ledger().equity, "1007".parse().unwrap());
    assert_eq!(window.end.execution_prefix(), 9);
    assert!(window.end.positions().is_empty());
    assert_eq!(window.end.equity(), &"1006".parse().unwrap());
    assert_ne!(
        window.start.account_checkpoint(),
        window.end.account_checkpoint()
    );
    assert_ne!(
        window.start.position_checkpoint(),
        window.end.position_checkpoint()
    );
    assert_ne!(
        window.start.ledger().checkpoint,
        window.end.ledger().checkpoint
    );
    assert!(window.account_no_external_flows);
    assert!(window.ledger_no_capital_flows);
    assert_eq!(window.fees.len(), 2);
    for (fee, ordinal, charges) in [(&window.fees[0], 8, "1"), (&window.fees[1], 9, "0")] {
        assert_eq!(fee.execution_prefix, ordinal);
        assert_eq!(fee.time_ns, ordinal as i64);
        assert_eq!(fee.trade, format!("trade-{ordinal}"));
        assert_eq!(fee.fee_instruction, format!("fee-{ordinal}"));
        assert_eq!(fee.charges, charges.parse().unwrap());
        assert!(fee.rebates.is_zero());
        assert_eq!(
            fee.transaction,
            format!("ETX-{}", hash(&inputs[ordinal as usize - 1]))
        );
    }
    let mut ordinary = WorkingState::new(configuration).unwrap();
    for input in &inputs {
        ordinary.apply(input).unwrap();
    }
    let ordinary = ordinary.finish(&inputs, &binding, 0, 9).unwrap();
    assert_eq!(completed.result(), ordinary.result());
}

#[test]
fn finite_cash_owner_requires_a_unit_multiplier() {
    let (mut configuration, binding) = finite_configuration();
    configuration["instruments"][0]["multiplier"] = json!("2");
    assert_eq!(
        WorkingState::for_run(configuration, &hash(&binding))
            .err()
            .unwrap()
            .0,
        "EXECUTION_T0_MULTIPLIER"
    );
}

#[test]
fn identical_empty_working_states_are_distinct_but_one_state_can_supply_two_flat_cuts() {
    let (configuration, binding) = finite_configuration();
    let owner = WorkingState::for_run(configuration.clone(), &hash(&binding)).unwrap();
    let other = WorkingState::for_run(configuration.clone(), &hash(&binding)).unwrap();
    let start = owner.attribution_cut(None).unwrap();
    let foreign_end = other.attribution_cut(None).unwrap();
    assert_eq!(
        owner
            .finish_with_attribution(&[], &binding, 0, 9, start, foreign_end)
            .err()
            .unwrap()
            .0,
        "ATTRIBUTION_OWNER_PREFIX"
    );

    let owner = WorkingState::for_run(configuration.clone(), &hash(&binding)).unwrap();
    let start = owner.attribution_cut(None).unwrap();
    let end = owner.attribution_cut(None).unwrap();
    let mut foreign_binding = binding.clone();
    foreign_binding["input_pin"] = json!("c".repeat(64));
    assert_eq!(
        owner
            .finish_with_attribution(&[], &foreign_binding, 0, 9, start, end)
            .err()
            .unwrap()
            .0,
        "ATTRIBUTION_OWNER_PREFIX"
    );

    let owner = WorkingState::for_run(configuration, &hash(&binding)).unwrap();
    let start = owner.attribution_cut(None).unwrap();
    let end = owner.attribution_cut(None).unwrap();
    let (_, window) = owner
        .finish_with_attribution(&[], &binding, 0, 9, start, end)
        .unwrap();
    assert_eq!(window.start.execution_prefix(), 0);
    assert_eq!(window.end.execution_prefix(), 0);
    assert_eq!(window.start.cash(), &"1000".parse().unwrap());
    assert_eq!(window.end.equity(), window.start.cash());
    assert!(window.fees.is_empty());
    assert!(window.account_no_external_flows);
    assert!(window.ledger_no_capital_flows);
}

#[test]
fn journal_checks_causal_boundaries_and_does_not_net_flows() {
    let causes = BTreeMap::from([("close", 3), ("deposit", 4), ("withdrawal", 5), ("mark", 6)]);
    let journal = json!([
        {"cause":"close","op":"VALUATION"},
        {"cause":"deposit","op":"CASH_CHANGE","amount":"2"},
        {"cause":"withdrawal","op":"CASH_CHANGE","amount":"-2"},
        {"cause":"mark","op":"VALUATION"}
    ]);
    let non_flow = ["VALUATION"];
    let fees = BTreeMap::new();
    assert!(!verify_owner_journal(&journal, &causes, (3, 1), (6, 4), &non_flow, &fees).unwrap());
    assert!(verify_owner_journal(&journal, &causes, (5, 3), (6, 4), &non_flow, &fees).unwrap());
    assert_eq!(
        verify_owner_journal(&journal, &causes, (4, 1), (6, 4), &non_flow, &fees)
            .unwrap_err()
            .0,
        "ATTRIBUTION_OWNER_JOURNAL_PREFIX"
    );
    let mut foreign = journal;
    foreign[2]["cause"] = json!("different");
    assert_eq!(
        verify_owner_journal(&foreign, &causes, (3, 1), (6, 4), &non_flow, &fees)
            .unwrap_err()
            .0,
        "ATTRIBUTION_OWNER_JOURNAL_CAUSE"
    );
}

#[test]
fn owner_fee_check_needs_the_original_booking_even_if_the_net_matches() {
    let fee = AttributionOwnerFee {
        execution_prefix: 4,
        time_ns: 10,
        transaction: "ETX-original".to_owned(),
        trade: "trade".to_owned(),
        fee_instruction: "fee".to_owned(),
        charges: "3".parse().unwrap(),
        rebates: "1".parse().unwrap(),
    };
    let journal = json!([{"cause":"original","time":10,"op":"TRADE","payload":{
        "execution":"ETX-original","trade":"trade","fee_instruction":"fee","charges":"3","rebates":"1"
    }}]);
    let causes = BTreeMap::from([("original", 4)]);
    let fees = BTreeMap::from([(4, &fee)]);
    let verify =
        |journal: &Value| verify_owner_journal(journal, &causes, (3, 0), (4, 1), &["TRADE"], &fees);
    assert!(verify(&journal).unwrap());
    let mut changed = journal.clone();
    changed[0]["payload"]["charges"] = json!("4");
    changed[0]["payload"]["rebates"] = json!("2");
    assert_eq!(
        verify(&changed).unwrap_err().0,
        "ATTRIBUTION_OWNER_FEE_CAUSE"
    );
    let mut changed = journal;
    changed[0]["payload"]["fee_instruction"] = json!("another-fee");
    assert_eq!(
        verify(&changed).unwrap_err().0,
        "ATTRIBUTION_OWNER_FEE_CAUSE"
    );
}
