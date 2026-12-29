use super::*;

#[test]
fn threshold_uses_exact_collateral_not_available_or_a_rounded_ratio() {
    for (cash, triggered) in [
        ("1.00000001", false),
        ("1.00000000", true),
        ("0.99999999", true),
        ("-1", true),
    ] {
        let mut account = json!({"maintenance_status":"CURRENT","maintenance_required":"1","collateral":cash,
            "maintenance_to_equity":"1.00000000","available_margin":"-10","flags":["INSUFFICIENT_MARGIN"]});
        assert_eq!(liquidation(&account).unwrap(), triggered);
        account["maintenance_status"] = json!("UNAVAILABLE");
        assert_eq!(
            liquidation(&account).unwrap_err().0,
            "MARGIN_MAINTENANCE_UNAVAILABLE"
        );
    }
}

fn event() -> Value {
    json!({"id":"adl-1","position_side":"LONG","opening_trade":"virtual-trade-00000001",
        "mark_fact_id":"stress-1","quantity":"1"})
}

fn fixture(price: &str, events: Value) -> (Value, Vec<Value>) {
    let sample: Value = serde_json::from_str(include_str!(
        "../../../../test-data/execution/linear-perpetual.json"
    ))
    .unwrap();
    let mut config = sample["config"].clone();
    let mut inputs = sample["inputs"].as_array().unwrap()[..6].to_vec();
    let mut mark = inputs[0]["payload"]["fact"].clone();
    mark["ts_init"] = inputs[5]["payload"]["fact"]["ts_init"].clone();
    mark["ts_event"] = mark["ts_init"].clone();
    mark["source_sequence"] = json!(50);
    mark["fact_id"] = json!("stress-1");
    mark["value"]["value"] = json!(price);
    mark["provider_evidence_id"] = json!("stress-row-1");
    mark["source_record_hash"] = json!(digest(price.as_bytes()));
    let rows = json!([{"raw_sha256":mark["source_record_hash"],"raw":price,"facts":[mark]}]);
    inputs[5]["payload"]["fact"] = mark;
    config["perpetual"]["source_cut_sha256"] = json!(hash(&rows));
    config["perpetual"]["source_rows"] = rows;
    config["perpetual"]["forced_reductions"] =
        json!({"schema_version":1,"model":"ONLYALPHA_CROSS_MARK_V1","adl_events":events});
    (config, inputs)
}

#[test]
fn model_rejects_unknown_references_duplicate_instructions_and_unversioned_terms() {
    let (base, _) = fixture("30.00", json!([event()]));
    Components::new(base.clone()).unwrap();
    for (k, v) in [
        ("schema_version", json!(2)),
        ("model", json!("UNBOUND")),
        ("adl_events", json!([event(), event()])),
        ("adl_events", json!([{"id":"incomplete"}])),
    ] {
        let mut cfg = base.clone();
        cfg["perpetual"]["forced_reductions"][k] = v;
        assert!(Components::new(cfg).is_err());
    }
    for (k, v) in [
        ("quantity", "0"),
        ("quantity", "-1"),
        ("mark_fact_id", "missing"),
        ("position_side", "ANY"),
    ] {
        let mut cfg = base.clone();
        cfg["perpetual"]["forced_reductions"]["adl_events"][0][k] = json!(v);
        assert!(Components::new(cfg).is_err());
    }
}

#[test]
fn replay_requires_actual_liquidation_before_advancing_to_the_next_frame() {
    let (config, inputs) = fixture("25.00", json!([]));
    let mut owners = Components::new(config).unwrap();
    for i in &inputs {
        owners.apply_operation(i).unwrap();
    }
    let obligation = owners.pending_reduction().unwrap().unwrap();
    assert_eq!(obligation.quantity, "2");
    assert_eq!(obligation.side, "LONG");
    assert_eq!(obligation.metadata["onlyalpha_reduction"], "LIQUIDATION");
    assert_eq!(
        obligation.metadata["opening_trade"],
        "virtual-trade-00000001"
    );
    let mut history = inputs.iter().collect::<Vec<_>>();
    let mut future = inputs[5].clone();
    future["time"] = json!(inputs[5]["time"].as_u64().unwrap() + 1);
    history.push(&future);
    assert_eq!(
        owners
            .replay_reductions(&history, uint(&inputs[0]["time"]).unwrap())
            .unwrap_err()
            .0,
        "EXECUTION_REDUCTION_INCOMPLETE"
    );
}

#[test]
fn a_later_funding_fact_cannot_authorize_an_earlier_reduction() {
    let (cfg, inputs) = fixture("25.00", json!([]));
    let owners = Components::new(cfg).unwrap();
    let at = uint(&inputs[5]["time"]).unwrap();
    for command in [
        json!({"op":"CANCEL","time":at,"payload":{"reason":"FORCED_REDUCTION"}}),
        json!({"op":"ADMIT","time":at,"payload":{"request":{"request_id":{"value":"SYSTEM-REDUCE-7"}}}}),
    ] {
        let mut prefix = inputs.iter().collect::<Vec<_>>();
        prefix.push(&command);
        let future = json!({"op":"FUNDING","time":at+1});
        prefix.push(&future);
        assert_eq!(
            owners.replay_reductions(&prefix, at - 1).unwrap_err().0,
            "EXECUTION_REDUCTION_FUNDING_UNRESOLVED"
        );
    }
}

#[test]
fn precision_exception_is_bound_to_the_model_and_quantity_keeps_its_precision() {
    let (mut cfg, _) = fixture("25.00", json!([]));
    let spec = json!({"price_precision":2,"quantity_precision":3});
    let mut request =
        json!({"order_type":"LIMIT","price":{"precision":8},"quantity":{"precision":3}});
    let check =
        |cfg: &Value, r: &Value| crate::planning::admission_quantity_precision(cfg, &spec, r);
    assert!(check(&cfg, &request).is_err());
    request["metadata"] = json!({"onlyalpha_reduction":"ADL"});
    assert_eq!(check(&cfg, &request).unwrap(), 3);
    let owners = Components::new(cfg.clone()).unwrap();
    let forged = json!({"payload":{"request":request}});
    assert!(owners.verify_reduction_admission(&forged).is_err());
    request["quantity"]["precision"] = json!(4);
    assert!(check(&cfg, &request).is_err());
    request["quantity"]["precision"] = json!(3);
    cfg["perpetual"]
        .as_object_mut()
        .unwrap()
        .remove("forced_reductions");
    assert!(check(&cfg, &request).is_err());
}

#[test]
fn an_unfrozen_mark_and_an_unjustified_system_cancel_cannot_trigger_a_close() {
    let (config, mut inputs) = fixture("30.00", json!([]));
    let mut owners = Components::new(config).unwrap();
    let cancel = json!({"payload":{"reason":"FORCED_REDUCTION","request_id":"SYSTEM-CANCEL-7"}});
    assert_eq!(
        owners.verify_reduction_cancel(&cancel).unwrap_err().0,
        "EXECUTION_REDUCTION_CANCEL"
    );
    inputs[5]["payload"]["fact"]["value"]["value"] = json!("25.00");
    for input in &inputs {
        owners.apply_operation(input).unwrap();
    }
    assert_eq!(
        owners.pending_reduction().unwrap_err().0,
        "EXECUTION_REDUCTION_MARK_UNAVAILABLE"
    );
}

#[test]
fn adl_requires_the_exact_cycle_side_and_remaining_quantity() {
    for (k, v) in [
        ("quantity", "1"),
        ("quantity", "3"),
        ("opening_trade", "other"),
        ("position_side", "SHORT"),
    ] {
        let mut adl = event();
        adl[k] = json!(v);
        let (config, inputs) = fixture("30.00", json!([adl]));
        let mut owners = Components::new(config).unwrap();
        for i in &inputs {
            owners.apply_operation(i).unwrap();
        }
        if v == "1" {
            let r = owners.pending_reduction().unwrap().unwrap();
            assert_eq!(r.quantity, "1");
            assert_eq!(r.metadata["onlyalpha_reduction"], "ADL");
            assert_eq!(r.metadata["adl_event_id"], "adl-1");
            assert!(owners.verify_reductions_complete().is_err());
        } else {
            assert_eq!(
                owners.pending_reduction().unwrap_err().0,
                "EXECUTION_ADL_POSITION"
            );
        }
    }
}
