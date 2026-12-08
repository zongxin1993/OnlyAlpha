use super::*;

fn expired() -> Value {
    json!({
        "scope":{"engine":"engine","runtime":"runtime","gateway":"gateway","account":"account",
            "generation":"a".repeat(64),"runtime_kind":"BACKTEST"},
        "session":"stream","update_id":"expiry","source_sequence":3,
        "ts_event":20,"ts_init":20,"correlation":"order","causation":"submit",
        "quality":[],"kind":"EXPIRED","payload":{"order":"order","venue":"venue","reason":"",
            "filled":"0.500","filled_quote":"56.00"}
    })
}

#[test]
fn observed_terminal_amount_is_part_of_the_same_order_identity() {
    let original = expired();
    let terminal = Fact::decode(&original).unwrap();
    assert_eq!(terminal.record(), original);
    let mut changed = original;
    changed["payload"]["filled_quote"] = json!("56.01");
    let conflict = Fact::decode(&changed).unwrap();
    assert_eq!(terminal.identity(), conflict.identity());
    assert_ne!(terminal.fingerprint(), conflict.fingerprint());
}

#[test]
fn observed_terminal_amount_requires_both_original_totals_and_venue() {
    let original = expired();
    let mut partial = original.clone();
    partial["payload"].as_object_mut().unwrap().remove("filled");
    assert!(Fact::decode(&partial).is_err());
    let mut invalid = original;
    invalid["payload"]["filled"] = json!("0");
    assert!(Fact::decode(&invalid).is_err());
    invalid["payload"]["filled_quote"] = json!("0");
    invalid["payload"]["venue"] = Value::Null;
    assert!(Fact::decode(&invalid).is_err());
}
