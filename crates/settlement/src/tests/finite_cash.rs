use super::*;

struct Cash {
    input: Value,
    config: Value,
    contract: Value,
}

impl Cash {
    fn new() -> Self {
        let input: Value = serde_json::from_str(include_str!(
            "../../../../test-data/settlement/common-v1.json"
        ))
        .unwrap();
        let mut config = json!({"currency": input["currency"]});
        for key in OWNER {
            config[key] = input["scope"][key].clone();
        }
        let model = json!({
            "schema_version":1, "kind":"GUARANTEED_WHOLE_FILL", "runtime_kind":"BACKTEST",
            "maximum_fill_count":1, "configuration_fingerprint":digest(&config),
            "policy_fingerprint":"a".repeat(64)
        });
        let contract = json!({
            "schema_version":1, "kind":"BACKTEST_WHOLE_FILL", "maximum_fill_count":1,
            "model_fingerprint":digest(&model), "model":model,
            "fee_estimate_assumptions_fingerprint":"b".repeat(64)
        });
        Self {
            input,
            config,
            contract,
        }
    }

    fn owner(&self) -> Authority {
        Authority::new_finite_cash(self.config.clone()).unwrap()
    }

    fn order(&self, n: usize) -> Value {
        let mut input = self.input.clone();
        input["order"] = json!(format!("order-{n}"));
        input["scope"]["request"] = json!(format!("request-{n}"));
        input["trade"] = json!(format!("trade-{n}"));
        input["provenance"]["reference"] = json!(format!("source-{n}"));
        input["provenance"]["instruction"] = json!(format!("instruction-{n}"));
        input
    }

    fn admit(&self, owner: &mut Authority, n: usize) -> Result<(), Error> {
        let mut scope = self.input["scope"].clone();
        scope["request"] = json!(format!("request-{n}"));
        owner.admit_whole_fill_order(scope, &format!("order-{n}"), "BUY", "4", 0, &self.contract)
    }
}

fn commitments(owner: &Authority) -> (usize, usize, usize) {
    let active = owner.finite.as_ref().unwrap();
    (
        owner.instructions.len(),
        active.future.len(),
        active.pending.len(),
    )
}

#[test]
fn whole_fill_settlement_counts_actual_instructions_and_future_demand_at_511_512_513() {
    let cash = Cash::new();
    let mut owner = cash.owner();
    for n in 1..=512 {
        cash.admit(&mut owner, n).unwrap();
        assert_eq!(commitments(&owner), (0, n, 0));
    }
    let full = "SETTLEMENT_TECHNICAL_SLOTS 512 513";
    assert_eq!(cash.admit(&mut owner, 513).unwrap_err().0, full);
    assert_eq!(owner.issued, 512);
    cash.admit(&mut owner, 1).unwrap();
    let mut delayed = cash.order(1);
    delayed["policy"]["version"] = json!("delayed");
    delayed["policy"]["asset_trade_available"] = json!(1);
    let first = compile(delayed.clone()).unwrap();
    owner.register(&first).unwrap();
    owner.register(&first).unwrap();
    assert_eq!(commitments(&owner), (1, 511, 1));
    assert_eq!(cash.admit(&mut owner, 513).unwrap_err().0, full);
    assert!(owner.due("2026-10-26").unwrap().is_empty());
    assert_eq!(owner.due("2026-10-27").unwrap().len(), 1);
    assert!(owner.mature(first.id(), "2026-10-26", json!(2), 1).is_err());
    assert_eq!(commitments(&owner), (1, 511, 1));
    let mature = |owner: &mut Authority| {
        owner
            .mature(first.id(), "2026-10-27", json!(2), 1)
            .unwrap()
            .record()
    };
    let receipt = mature(&mut owner);
    assert_eq!(receipt["asset_quantity"], "4");
    assert_eq!(commitments(&owner), (1, 511, 0));
    cash.admit(&mut owner, 513).unwrap();
    assert_eq!(mature(&mut owner), receipt);
    assert_eq!(owner.sequence_head(), 1);
    assert_eq!(cash.admit(&mut owner, 514).unwrap_err().0, full);
    assert_eq!(owner.issued, 513);
    assert_eq!(owner.orders["order-513"]["ordinal"], 513);
    assert!(owner.due("2026-10-27").unwrap().is_empty());

    let mut partial = cash.order(2);
    partial["quantity"] = json!("2");
    assert_eq!(
        owner.register(&compile(partial).unwrap()).unwrap_err().0,
        "SETTLEMENT_WHOLE_FILL_QUANTITY_OR_COUNT"
    );
    for n in 2..=513 {
        let instruction = compile(cash.order(n)).unwrap();
        owner.register(&instruction).unwrap();
        assert_eq!(commitments(&owner), (n, 513 - n, 0));
        if n >= 511 {
            assert_eq!(
                owner.snapshot(instruction.id()).unwrap()["status"],
                "COMPLETED"
            );
            assert_eq!(owner.snapshots().len(), n);
        }
    }
    let saved = owner.checkpoint();
    assert_eq!(saved["schema_version"], 2);
    assert_eq!(saved["capacity"], 512);
    assert_eq!(saved["instructions"].as_object().unwrap().len(), 513);
    let hash = digest(&saved);
    let mut original = Authority::new(cash.config.clone(), 512).unwrap();
    assert_eq!(
        original.restore(&saved, &hash).unwrap_err().0,
        "SETTLEMENT_CHECKPOINT_INSTRUCTIONS"
    );
    let mut cold = cash.owner();
    cold.restore(&saved, &hash).unwrap();
    assert_eq!(commitments(&cold), (513, 0, 0));
    for n in [1, 256, 512, 513] {
        let trade = format!("trade-{n}");
        let expected = if n == 1 {
            delayed.clone()
        } else {
            cash.order(n)
        };
        assert_eq!(owner.finite_trade(&trade).unwrap(), &expected);
        assert_eq!(cold.finite_trade(&trade).unwrap(), &expected);
    }
    assert_eq!(
        cold.finite_trade("trade-514").unwrap_err().0,
        "SETTLEMENT_FINITE_TRADE_PROOF"
    );
    assert_eq!(
        original.finite_trade("trade-1").unwrap_err().0,
        "SETTLEMENT_FINITE_CASH_CONFIG"
    );
    assert_eq!(mature(&mut cold), receipt);
    cold.register(&first).unwrap();
    assert_eq!(cold.checkpoint(), saved);
    cash.admit(&mut cold, 514).unwrap();
    assert_eq!(cold.orders["order-514"]["ordinal"], 514);
    let mut reused = cash.order(514);
    reused["trade"] = json!("trade-1");
    assert_eq!(
        cold.register(&compile(reused).unwrap()).unwrap_err().0,
        "SETTLEMENT_TRADE_OR_SOURCE_CONFLICT"
    );
    assert_eq!(commitments(&cold), (513, 1, 0));
}

#[test]
fn finite_settlement_rejects_mixed_models_scope_and_resealed_conflicts() {
    let cash = Cash::new();
    let mut config = cash.config.clone();
    config["runtime_kind"] = json!("SIM");
    assert!(Authority::new_finite_cash(config).is_err());
    let mut owner = cash.owner();
    assert!(
        owner
            .admit_order(cash.input["scope"].clone(), "order-1", "BUY", "4", 0)
            .is_err()
    );
    cash.admit(&mut owner, 1).unwrap();
    let mut wrong_scope = cash.order(2)["scope"].clone();
    wrong_scope["revision"] = json!("other");
    assert!(
        owner
            .admit_whole_fill_order(wrong_scope, "order-2", "BUY", "4", 0, &cash.contract)
            .is_err()
    );
    let first = compile(cash.order(1)).unwrap();
    owner.register(&first).unwrap();
    let mut original = Authority::new(cash.config.clone(), 1).unwrap();
    cash.admit(&mut original, 1).unwrap();
    original.register(&first).unwrap();
    assert_eq!(
        cash.admit(&mut original, 2).unwrap_err().0,
        "SETTLEMENT_ADMISSION_CAPACITY"
    );
    cash.admit(&mut owner, 2).unwrap();
    let before = owner.checkpoint();
    for (path, value, reason) in [
        (
            "/policy/asset_trade_available",
            json!(1),
            "SETTLEMENT_POLICY_VERSION_CONFLICT",
        ),
        (
            "/calendar/holidays",
            json!([]),
            "SETTLEMENT_CALENDAR_VERSION_CONFLICT",
        ),
        (
            "/provenance/reference",
            json!("source-1"),
            "SETTLEMENT_TRADE_OR_SOURCE_CONFLICT",
        ),
        (
            "/provenance/instruction",
            json!("instruction-1"),
            "SETTLEMENT_TRADE_OR_SOURCE_CONFLICT",
        ),
    ] {
        let mut input = cash.order(2);
        *input.pointer_mut(path).unwrap() = value;
        assert_eq!(
            owner.register(&compile(input).unwrap()).unwrap_err().0,
            reason
        );
        assert_eq!(owner.checkpoint(), before);
    }
    let mut cold = cash.owner();
    let mut changed = before.clone();
    changed["orders"]["order-2"]["ordinal"] = json!(3);
    assert!(cold.restore(&changed, &digest(&changed)).is_err());
    changed = before.clone();
    changed["instructions"][first.id()]["flags"]["cash_booked"] = json!(false);
    assert!(cold.restore(&changed, &digest(&changed)).is_err());
    assert_eq!(cold.issued, 0);
    assert_eq!(commitments(&cold), (0, 0, 0));
    changed = before.clone();
    changed["orders"]["order-2"]["scope"]["request"] = json!(vec![0; 4097]);
    assert_eq!(
        cold.restore(&changed, &digest(&changed)).unwrap_err().0,
        "SETTLEMENT_ARRAY_BOUND"
    );
    cold.restore(&before, &digest(&before)).unwrap();
    cold.issued = u64::MAX;
    cash.admit(&mut cold, 1).unwrap();
    assert_eq!(
        cash.admit(&mut cold, 3).unwrap_err().0,
        "SETTLEMENT_SEQUENCE_EXHAUSTED"
    );
    assert_eq!(cold.checkpoint(), before);
}

fn order_snapshot() -> OnlyOrderSnapshot {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../../test-data/order/domain-inputs.json"
    ))
    .unwrap();
    let mut record = fixture["request"].clone();
    let id = |s: &str| json!({"schema_version":1,"value":s});
    let time = json!({"schema_version":1,"unix_nanos":1});
    let extra = json!({
        "schema_version":4,"order_id":id("order-1"),"client_order_id":id("client-1"),
        "venue_order_id":null,"runtime_id":id("runtime"),"cluster_id":id("cluster"),
        "account_id":id("account"),"status":"PENDING_CANCEL",
        "filled_quantity":{"schema_version":1,"value":"0","precision":0},
        "remaining_quantity":record["quantity"],"average_fill_price":null,
        "created_at":time,"updated_at":time,"submitted_at":time,"accepted_at":time,
        "cancel_requested_at":time,"cancelled_at":null,"filled_at":null,"rejected_at":null,
        "expired_at":null,"failed_at":null,"version":4,"last_external_sequence":null,
        "rejection":null,"failure":null,"fill_count":0,"cumulative_price_quantity":"0",
        "last_trade_id":null,"historical_fill_identity_missing":false,"fee_policy_binding":null,
        "fee_estimate":null,"funding_plan":null
    });
    record
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    OnlyOrderSnapshot::from_record(&record).unwrap()
}

#[test]
fn only_confirmed_unfilled_order_releases_once_with_original_order_evidence() {
    let cash = Cash::new();
    let mut owner = cash.owner();
    cash.admit(&mut owner, 1).unwrap();
    let pending = order_snapshot();
    assert!(owner.release_unfilled(&pending).is_err());
    assert_eq!(commitments(&owner), (0, 1, 0));
    let mut record = pending.to_record();
    record["status"] = json!("CANCELLED");
    record["cancelled_at"] = record["updated_at"].clone();
    record["version"] = json!(5);
    let terminal = OnlyOrderSnapshot::from_record(&record).unwrap();
    owner.release_unfilled(&terminal).unwrap();
    owner.release_unfilled(&terminal).unwrap();
    assert_eq!(commitments(&owner), (0, 0, 0));
    record["version"] = json!(6);
    assert!(
        owner
            .release_unfilled(&OnlyOrderSnapshot::from_record(&record).unwrap())
            .is_err()
    );
    let saved = owner.checkpoint();
    let hash = digest(&saved);
    let mut conservative = cash.owner();
    conservative.restore(&saved, &hash).unwrap();
    assert_eq!(commitments(&conservative), (0, 1, 0));
    let mut restored = cash.owner();
    assert!(restored.restore_with_orders(&saved, &hash, []).is_err());
    assert!(
        restored
            .restore_with_orders(&saved, &hash, [&terminal, &terminal])
            .is_err()
    );
    restored
        .restore_with_orders(&saved, &hash, [&terminal])
        .unwrap();
    assert_eq!(commitments(&restored), (0, 0, 0));
    assert!(
        restored
            .restore_with_orders(&saved, &hash, [&pending])
            .is_err()
    );
    assert!(restored.register(&compile(cash.order(1)).unwrap()).is_err());
    assert_eq!(restored.checkpoint(), saved);
}

fn filled_order_record() -> Value {
    let mut record = order_snapshot().to_record();
    record["status"] = json!("FILLED");
    record["filled_quantity"] = record["quantity"].clone();
    record["remaining_quantity"]["value"] = json!("0");
    record["average_fill_price"] = record["price"].clone();
    record["filled_at"] = record["updated_at"].clone();
    record["fill_count"] = json!(1);
    record["cumulative_price_quantity"] = json!("40");
    record
}

#[test]
fn closed_orders_reopen_with_complete_inventory_past_4096() {
    let cash = Cash::new();
    let mut owner = cash.owner();
    let mut record = filled_order_record();
    let mut inventory = Vec::new();
    for n in 1..=4097 {
        cash.admit(&mut owner, n).unwrap();
        let input = cash.order(n);
        record["order_id"]["value"] = input["order"].clone();
        record["request_id"]["value"] = input["scope"]["request"].clone();
        record["last_trade_id"] = json!({"schema_version":1, "value":input["trade"]});
        inventory.push(OnlyOrderSnapshot::from_record(&record).unwrap());
        owner.register(&compile(input).unwrap()).unwrap();
        assert_eq!(commitments(&owner), (n, 0, 0));
    }
    let mut saved = owner.checkpoint();
    let hash = digest(&saved);
    drop(owner);
    let mut cold = cash.owner();
    assert_eq!(
        cold.restore_with_orders(&saved, &hash, &inventory[1..])
            .unwrap_err()
            .0,
        "SETTLEMENT_CHECKPOINT_ORDER_COVERAGE"
    );
    saved["orders"]["order-4097"]["ordinal"] = json!(4098);
    assert_eq!(
        cold.restore_with_orders(&saved, &digest(&saved), &inventory)
            .unwrap_err()
            .0,
        "SETTLEMENT_CHECKPOINT_ORDER_SEQUENCE"
    );
    assert_eq!(commitments(&cold), (0, 0, 0));
    saved["orders"]["order-4097"]["ordinal"] = json!(4097);
    cold.restore_with_orders(&saved, &hash, &inventory).unwrap();
    assert_eq!(cold.finite_trade("trade-1").unwrap(), &cash.order(1));
    cold.register(&compile(cash.order(1)).unwrap()).unwrap();
    cash.admit(&mut cold, 4098).unwrap();
    cold.register(&compile(cash.order(4098)).unwrap()).unwrap();
    assert_eq!(commitments(&cold), (4098, 0, 0));
}

#[test]
fn cold_settlement_matches_the_single_original_trade_and_order_status() {
    let cash = Cash::new();
    let mut owner = cash.owner();
    cash.admit(&mut owner, 1).unwrap();
    let empty = owner.checkpoint();
    owner.register(&compile(cash.order(1)).unwrap()).unwrap();
    let saved = owner.checkpoint();
    let hash = digest(&saved);
    let pending = order_snapshot();
    let mut record = filled_order_record();
    record["last_trade_id"] = json!({"schema_version":1,"value":"trade-1"});
    let filled = OnlyOrderSnapshot::from_record(&record).unwrap();
    record["last_trade_id"]["value"] = json!("another-trade");
    let other = OnlyOrderSnapshot::from_record(&record).unwrap();
    let mut cold = cash.owner();
    for (checkpoint, snapshot) in [(&saved, &pending), (&saved, &other), (&empty, &filled)] {
        assert_eq!(
            cold.restore_with_orders(checkpoint, &digest(checkpoint), [snapshot])
                .unwrap_err()
                .0,
            "SETTLEMENT_CHECKPOINT_ORDER_FILL"
        );
        assert_eq!(commitments(&cold), (0, 0, 0));
    }
    cold.restore_with_orders(&saved, &hash, [&filled]).unwrap();
    assert_eq!(commitments(&cold), (1, 0, 0));
    assert_eq!(cold.checkpoint(), saved);
}
