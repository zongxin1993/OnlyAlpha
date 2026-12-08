use crate::{
    market_policy::{MarketBinding, Product},
    reference::{Reference, raw_sha256},
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[test]
fn usd_m_replay_policy_and_fee_catalog_recompile_from_frozen_reference() {
    let public = include_bytes!("../../../../test-data/crypto-backtest/usdm-reference-public.json");
    let account =
        include_bytes!("../../../../test-data/crypto-backtest/usdm-reference-account.json");
    let public = Reference::document(
        public,
        "596838993e39e38944adb0c0502f3ce1924be7c1c90037f92a8ce9391a159f47",
        "BINANCE_USDM_PUBLIC",
    )
    .unwrap();
    let account = Reference::document(
        account,
        "9501cf5bc8e0a03f5e9b8429dda199f801de908c5d0674fa5369d15ea4dd0291",
        "BINANCE_USDM",
    )
    .unwrap();
    let binding = MarketBinding::resolve(
        Product::Usdm,
        &json!({
            "public_reference_resource_id":"public",
            "expected_public_reference_fingerprint":public.fingerprint(),
            "account_reference_resource_id":"account",
            "expected_account_reference_fingerprint":account.fingerprint(),
            "requested_position_mode":"NETTING","requested_margin_mode":"CROSS",
            "requested_leverage":"10","maker_fee_rate":"0.0002","taker_fee_rate":"0.0005",
        }),
        &BTreeMap::from([("public".into(), public), ("account".into(), account)]),
    )
    .unwrap();
    let input: Value = serde_json::from_str(include_str!(
        "../../../../test-data/crypto-backtest/usdm-run-configuration.json"
    ))
    .unwrap();
    let terms = &input["perpetual"];
    let policy = binding
        .compile(
            "BTCUSDT-PERP.BINANCE",
            "2026-09-01T00:00:00Z".parse().unwrap(),
        )
        .unwrap();
    let original = policy.compiled_policy_json().unwrap();
    assert_eq!(terms["compiled_policy_json"], original);
    assert_eq!(terms["policy_fingerprint"], raw_sha256(original.as_bytes()));
    assert_eq!(terms["market_binding"], binding.fingerprint());
    assert_eq!(terms["margin_segments"], policy.record()["margin_segments"]);
    assert_eq!(terms["multiplier"], "1");
    assert_eq!(
        policy.margin_requirement(&"120".parse().unwrap()).unwrap(),
        ("12".parse().unwrap(), "0.48".parse().unwrap())
    );
    assert_eq!(policy.record()["price_tick"], "0.10");
    assert_eq!(policy.record()["quantity_step"], "0.001");
    policy
        .validate_limit(&"60000".parse().unwrap(), &"0.002".parse().unwrap())
        .unwrap();
    let fees = &terms["fee_catalog"];
    let broker = json!({
        "id":"VIRTUAL_SIMULATION_ZERO","version":"1","broker":"virtual",
        "account":"backtest-account","families":["zero"],
    });
    let original_broker_schedule = fees["schedules"][0].clone();
    let rebuilt = binding
        .fee_catalog(&broker, &[original_broker_schedule])
        .unwrap();
    assert_eq!(&rebuilt.record(), fees);
    assert_eq!(
        fees["schedules"][1]["rules"][1]["terms"][0]["amount"],
        "0.0005"
    );
}
