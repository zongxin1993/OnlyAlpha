use super::*;

fn input() -> Value {
    let mut input: Value = serde_json::from_str(include_str!(
        "../../../../test-data/settlement/common-v1.json"
    ))
    .unwrap();
    input["scope"]["runtime_kind"] = json!("BACKTEST");
    input
}

fn config(input: &Value) -> Value {
    let mut cfg = json!({"currency": input["currency"]});
    for key in OWNER {
        cfg[key] = input["scope"][key].clone();
    }
    cfg
}

fn contract(configuration: &Value, quantum: &str) -> Value {
    let model = json!({
        "schema_version": 1, "kind": "GUARANTEED_FILL_QUANTUM", "runtime_kind": "BACKTEST",
        "minimum_fill_quantity": quantum, "configuration_fingerprint": digest(configuration),
        "policy_fingerprint": "a".repeat(64),
    });
    json!({
        "schema_version": 1, "kind": "BACKTEST_FILL_QUANTUM", "model_fingerprint": digest(&model),
        "model": model, "fee_estimate_assumptions_fingerprint": "b".repeat(64),
    })
}

fn fill(input: &Value, id: u64, quantity: &str, notional: &str) -> Instruction {
    let mut row = input.clone();
    row["side"] = json!("SELL");
    row["quantity"] = json!(quantity);
    row["gross_notional"] = json!(notional);
    row["trade"] = json!(format!("partial-{id}"));
    row["provenance"]["reference"] = json!(format!("partial-ref-{id}"));
    row["provenance"]["instruction"] = json!(format!("partial-evidence-{id}"));
    compile(row).unwrap()
}

#[test]
fn backtest_quantum_reserves_conservative_capacity_and_replays_the_exact_partial_order() {
    let input = input();
    let cfg = config(&input);
    let rule = contract(&cfg, "100");
    let mut too_small = Authority::new(cfg.clone(), 9).unwrap();
    let initial = too_small.checkpoint();
    assert_eq!(
        too_small
            .admit_fill_quantum_order(input["scope"].clone(), "order", "SELL", "1000", 0, &rule)
            .unwrap_err()
            .0,
        "SETTLEMENT_ADMISSION_CAPACITY",
    );
    assert_eq!(too_small.checkpoint(), initial);

    let mut authority = Authority::new(cfg.clone(), 10).unwrap();
    authority
        .admit_fill_quantum_order(input["scope"].clone(), "order", "SELL", "1000", 0, &rule)
        .unwrap();
    let before = authority.checkpoint();
    let wrong_quantum = fill(&input, 1, "650", "7150.00");
    assert_eq!(
        authority.register(&wrong_quantum).unwrap_err().0,
        "SETTLEMENT_FILL_QUANTUM_QUANTITY"
    );
    assert_eq!(authority.checkpoint(), before);

    let first = fill(&input, 2, "600", "6600.00");
    authority.register(&first).unwrap();
    let partial = authority.checkpoint();
    assert_eq!(partial["orders"]["order"]["fill_contract"], rule);
    assert_eq!(partial["instructions"].as_object().unwrap().len(), 1);
    authority.register(&first).unwrap();
    assert_eq!(authority.checkpoint(), partial);

    let mut restored = Authority::new(cfg, 10).unwrap();
    restored.restore(&partial, &digest(&partial)).unwrap();
    let too_much = fill(&input, 3, "500", "5500.00");
    assert_eq!(
        restored.register(&too_much).unwrap_err().0,
        "SETTLEMENT_ORDER_OVERFILL"
    );
    assert_eq!(restored.checkpoint(), partial);
    let second = fill(&input, 4, "400", "4400.00");
    restored.register(&second).unwrap();
    authority.register(&second).unwrap();
    assert_eq!(restored.checkpoint(), authority.checkpoint());
}

#[test]
fn quantum_manifest_rejects_bad_units_context_and_resealed_inconsistent_history() {
    let input = input();
    let cfg = config(&input);
    let mut authority = Authority::new(cfg.clone(), 10).unwrap();
    let empty = authority.checkpoint();
    for quantum in ["0", "100.0", "0.5", "300"] {
        let invalid = contract(&cfg, quantum);
        assert!(
            authority
                .admit_fill_quantum_order(
                    input["scope"].clone(),
                    "order",
                    "SELL",
                    "1000",
                    0,
                    &invalid,
                )
                .is_err(),
            "{quantum}"
        );
        assert_eq!(authority.checkpoint(), empty);
    }

    let mut foreign = cfg.clone();
    foreign["runtime_kind"] = json!("SIM");
    let mut sim = Authority::new(foreign, 10).unwrap();
    let mut scope_value = input["scope"].clone();
    scope_value["runtime_kind"] = json!("SIM");
    assert_eq!(
        sim.admit_fill_quantum_order(
            scope_value,
            "order",
            "SELL",
            "1000",
            0,
            &contract(&cfg, "100"),
        )
        .unwrap_err()
        .0,
        "SETTLEMENT_FILL_QUANTUM_RUNTIME"
    );

    authority
        .admit_fill_quantum_order(
            input["scope"].clone(),
            "order",
            "SELL",
            "1000",
            0,
            &contract(&cfg, "100"),
        )
        .unwrap();
    authority
        .register(&fill(&input, 1, "600", "6600.00"))
        .unwrap();
    let original = authority.checkpoint();
    let mut repaired_hash = original.clone();
    repaired_hash["orders"]["order"]["fill_contract"] = contract(&cfg, "250");
    let mut fresh = Authority::new(cfg, 10).unwrap();
    assert_eq!(
        fresh
            .restore(&repaired_hash, &digest(&repaired_hash))
            .unwrap_err()
            .0,
        "SETTLEMENT_FILL_QUANTUM_QUANTITY",
    );
    assert_eq!(fresh.checkpoint(), empty);
    fresh.restore(&original, &digest(&original)).unwrap();
    assert_eq!(fresh.checkpoint(), original);
}
