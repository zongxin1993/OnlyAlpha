use super::*;

fn config() -> Value {
    json!({"engine":"engine","runtime":"runtime","account":"cash","gateway":"gateway",
        "runtime_kind":"BACKTEST","generation":"a".repeat(64)})
}

fn seal(mut target: Value) -> Value {
    target.as_object_mut().unwrap().remove("source_digest");
    target["source_digest"] = json!(digest(&target));
    target
}

fn target(sequence: usize) -> Value {
    let mut scope = config();
    scope["schema_version"] = json!(1);
    scope["cluster"] = json!("single");
    scope["instrument"] = json!("asset.cash");
    scope["revision"] = json!("revision");
    scope["request"] = json!(format!("request-{sequence}"));
    seal(
        json!({"schema_version":1, "scope":scope, "family":"ORDER_FEE_ACCRUAL",
        "version":1, "as_of_sequence":sequence, "trade":format!("trade-{sequence}"),
        "instruction":format!("fee-{sequence}"), "source_ref":format!("source-{sequence}"),
        "order":format!("order-{sequence}"), "policy":"b".repeat(64),
        "currency":{"schema_version":1,"code":"USD","precision":2,"currency_type":"FIAT"},
        "charge_target":"0.13","rebate_target":"0.01"}),
    )
}

#[test]
fn whole_fill_targets_are_exactly_once_across_segments_and_cold_replay() {
    let mut owner = Manager::new_finite_cash(config()).unwrap();
    let first = target(1);
    let first_result = owner.apply_admitted_target(&first).unwrap().record();
    assert_eq!(first_result["charges"], "0.13");
    assert_eq!(first_result["rebates"], "0.01");
    let state = json!([
        {"admitted:trade-1":{"input":first,"result":first_result}},
        {"order-1":{"scope":first["scope"],"currency":first["currency"],
            "policy":first["policy"],"charges":"0.13","rebates":"0.01"}},
        {}, {}, {}, [], {}
    ]);
    assert_eq!(owner.checkpoint()["state_hash"], digest(&state));
    let mut original = Manager::new(config(), 4096).unwrap();
    assert_eq!(
        original.apply_admitted_target(&first).unwrap().record(),
        first_result
    );
    assert_eq!(owner.checkpoint(), original.checkpoint());
    let mut branch = owner.clone();
    for n in 2..=65 {
        let result = owner.apply_admitted_target(&target(n)).unwrap().record();
        assert_eq!(result["trade"], format!("trade-{n}"));
        assert_eq!(result["charges"], "0.13");
        assert_eq!(result["rebates"], "0.01");
    }
    let saved = owner.checkpoint();
    assert_eq!(saved["history"].as_array().unwrap().len(), 65);
    assert_eq!(saved["history"][64]["input"], target(65));
    assert_eq!(branch.checkpoint(), original.checkpoint());
    assert!(branch.restore(&saved, &digest(&saved)).is_err());
    assert_eq!(branch.checkpoint(), original.checkpoint());
    let mut restored = Manager::new_finite_cash(config()).unwrap();
    let mut changed = saved.clone();
    changed["history"][1]["input"]["charge_target"] = json!("0.12");
    assert_eq!(
        restored.restore(&changed, &digest(&changed)).unwrap_err().0,
        "FEE_SOURCE_DIGEST"
    );
    assert!(restored.history.is_empty());
    changed["history"][1]["input"] = seal(changed["history"][1]["input"].clone());
    assert_eq!(
        restored.restore(&changed, &digest(&changed)).unwrap_err().0,
        "FEE_CHECKPOINT_NONCANONICAL"
    );
    assert!(restored.history.is_empty());
    let mut wrong_kind = saved.clone();
    wrong_kind["history"][0]["kind"] = json!("RECONCILE");
    assert_eq!(
        restored
            .restore(&wrong_kind, &digest(&wrong_kind))
            .unwrap_err()
            .0,
        "FEE_FINITE_CASH_OPERATION"
    );
    assert!(restored.history.is_empty());
    restored.restore(&saved, &digest(&saved)).unwrap();
    assert_eq!(
        restored.apply_admitted_target(&first).unwrap().record(),
        first_result
    );
    for (field, error) in [
        ("trade", "FEE_TRADE_CONFLICT"),
        ("order", "FEE_WHOLE_FILL_COUNT"),
        ("source_ref", "FEE_SOURCE_ALIAS"),
        ("instruction", "FEE_TRADE_OR_APPLICATION_CONFLICT"),
    ] {
        let mut conflict = target(66);
        conflict[field] = first[field].clone();
        assert_eq!(
            restored
                .apply_admitted_target(&seal(conflict))
                .unwrap_err()
                .0,
            error
        );
    }
    for (field, value) in [
        ("/scope/cluster", "other"),
        ("/scope/instrument", "other.cash"),
        ("/scope/revision", "another-revision"),
        ("/currency/code", "CNY"),
    ] {
        let mut conflict = target(66);
        *conflict.pointer_mut(field).unwrap() = json!(value);
        assert_eq!(
            restored
                .apply_admitted_target(&seal(conflict))
                .unwrap_err()
                .0,
            "FEE_FINITE_CASH_SCOPE"
        );
    }
    let mut earlier = target(66);
    earlier["as_of_sequence"] = json!(64);
    assert_eq!(
        restored
            .apply_admitted_target(&seal(earlier))
            .unwrap_err()
            .0,
        "FEE_HISTORY_Sequence"
    );
    assert_eq!(restored.checkpoint(), saved);
    restored.apply_admitted_target(&target(66)).unwrap();
    owner.apply_admitted_target(&target(66)).unwrap();
    assert_eq!(restored.checkpoint(), owner.checkpoint());
}

#[test]
fn finite_fee_keeps_typed_limits_and_original_explicit_backpressure() {
    let mut foreign = config();
    foreign["runtime_kind"] = json!("LIVE");
    assert!(Manager::new_finite_cash(foreign).is_err());
    let mut original = Manager::new(config(), 1).unwrap();
    original.apply_admitted_target(&target(1)).unwrap();
    assert_eq!(
        original.apply_admitted_target(&target(2)).unwrap_err().0,
        "FEE_CAPACITY"
    );
    let mut owner = Manager::new_finite_cash(config()).unwrap();
    assert!(owner.reconcile(Value::Null, Value::Null).is_err());
    assert!(owner.history.is_empty());
    for n in 1..=4097 {
        owner.apply_admitted_target(&target(n)).unwrap();
        if n >= 4095 {
            assert_eq!(owner.history.len(), n);
            assert_eq!(owner.applications.len(), n);
        }
    }
    assert_eq!(owner.orders.len(), 4097);
    assert!(owner.admitted_sources.contains("source-4097"));
    let mut checkpoint = owner.checkpoint();
    assert_eq!(checkpoint["history"].as_array().unwrap().len(), 4097);
    let mut restored = Manager::new_finite_cash(config()).unwrap();
    let last = checkpoint["history"][4096].take();
    checkpoint["history"][4096] = json!({"input":vec![0; 4097]});
    assert_eq!(
        restored
            .restore(&checkpoint, &digest(&checkpoint))
            .unwrap_err()
            .0,
        "FEE_ARRAY_BOUND"
    );
    assert!(restored.history.is_empty());
    checkpoint["history"][4096] = last;
    let hash = digest(&checkpoint);
    let mut general = Manager::new(config(), 4096).unwrap();
    assert_eq!(
        general.restore(&checkpoint, &hash).unwrap_err().0,
        "FEE_ARRAY_BOUND"
    );
    restored.restore(&checkpoint, &hash).unwrap();
    assert_eq!(
        restored.apply_admitted_target(&target(1)).unwrap().record()["trade"],
        "trade-1"
    );
    let next = restored
        .apply_admitted_target(&target(4098))
        .unwrap()
        .record();
    assert_eq!(next["charges"], "0.13");
    assert_eq!(next["rebates"], "0.01");
    assert_eq!(restored.history.len(), 4098);
}
