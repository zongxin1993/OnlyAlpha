use crate::{Manager, digest};
use serde_json::{Value, json};

#[test]
fn signed_net_legs_release_minor_units_and_restore_the_final_remainder() {
    let fixture: Value =
        serde_json::from_str(include_str!("../../../../test-data/margin/common-v1.json")).unwrap();
    let mut config = fixture["config"].clone();
    config["observation_capacity"] = json!(8);
    config["entry_profile"] = json!("LINEAR_NETTING_CROSS");

    for side in ["LONG", "SHORT"] {
        let mut owner = Manager::new(config.clone(), 512).unwrap();
        let mut reserve = fixture["reserve"].clone();
        reserve["position_side"] = json!(side);
        reserve["quantity"] = json!("3");
        reserve["amount"] = json!("0.05");
        let entered = owner.apply(&reserve).unwrap();
        let reservation = entered.record()["after"]["id"].as_str().unwrap().to_owned();
        let use_margin = |owner: &Manager,
                          time: u64,
                          kind: &str,
                          order: &Value,
                          quantity: &str,
                          amount: &str,
                          maintenance: &str| {
            let previous = owner.snapshot(&reservation).unwrap();
            let mut input = reserve.clone();
            input["id"] = json!(format!("margin-{time}"));
            input["reservation"] = json!(reservation);
            input["source_order"] = order.clone();
            input["source_trade"] = json!(format!("trade-{time}"));
            input["source_ref"] = json!(format!("source-{time}"));
            input["time"] = json!(time);
            input["action"] = json!(kind);
            input["quantity"] = json!(quantity);
            input["amount"] = json!(amount);
            input["maintenance"] = json!(maintenance);
            input["expected_version"] = previous["version"].clone();
            input["before_hash"] = json!(digest(&previous));
            input
        };
        let fill = use_margin(
            &owner,
            2u64,
            "OCCUPY",
            &reserve["source_order"],
            "3",
            "0.05",
            "0.02",
        );
        owner.apply(&fill).unwrap();
        for (time, released, occupied) in [
            (3, "0.02", "0.03"),
            (4, "0.02", "0.01"),
            (5, "0.01", "0.00"),
        ] {
            let quote = owner.release_quote(&reservation, "1").unwrap();
            assert_eq!(quote["amount"], released);
            let close = use_margin(
                &owner,
                time,
                "RELEASE_OCCUPIED",
                &json!("close-order"),
                "1",
                released,
                quote["maintenance"].as_str().unwrap(),
            );
            owner.apply(&close).unwrap();
            assert_eq!(owner.snapshot(&reservation).unwrap()["occupied"], occupied);
        }
        let flat = owner.snapshot(&reservation).unwrap();
        assert_eq!(flat["entry_maintenance"], "0.00");
        assert_eq!(flat["maintenance"], "0.00");
        assert_eq!(flat["released"], "0.05");
        let checkpoint = owner.checkpoint();
        let mut restored = Manager::new(config.clone(), 512).unwrap();
        restored.restore(&checkpoint, &digest(&checkpoint)).unwrap();
        assert_eq!(restored.checkpoint(), checkpoint);
    }
}
