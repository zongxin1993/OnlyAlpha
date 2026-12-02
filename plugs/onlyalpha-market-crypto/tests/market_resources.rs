use bigdecimal::BigDecimal;
use onlyalpha_domain::time::OnlyUtcDateTime;
use onlyalpha_market_crypto::{
    market_policy::{MarketBinding, Product},
    reference::Reference,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

const SPOT: &str = include_str!("fixtures/spot-resource.json");
const PUBLIC: &str = include_str!("fixtures/usdm-public-resource.json");
const ACCOUNT: &str = include_str!("fixtures/usdm-account-resource.json");
const SPOT_ID: &str = "e4c82bd4451aa9e664123fd869a2606ec0374d15a483a18bf010351b0349abc6";
const PUBLIC_ID: &str = "c6dc923c8046a2ea65702e00b6b287d87d565ab9de6e06a3cc0f280640ce88e8";
const ACCOUNT_ID: &str = "9b2e6c286c3e3f0ce34f4b364fab6df106debb300591f71d08569a9c3bc10737";
const PERP: &str = "BTCUSDT-PERP.BINANCE";

fn d(n: &str) -> BigDecimal {
    n.parse().unwrap()
}
fn t(s: &str) -> OnlyUtcDateTime {
    s.parse().unwrap()
}
fn v(s: &str) -> Value {
    serde_json::from_str(s).unwrap()
}
fn usdm_config() -> Value {
    json!({"public_reference_resource_id":"public","expected_public_reference_fingerprint":PUBLIC_ID,
        "account_reference_resource_id":"account","expected_account_reference_fingerprint":ACCOUNT_ID,
        "requested_position_mode":"NETTING","requested_margin_mode":"CROSS","requested_leverage":"10",
        "maker_fee_rate":"0.0002","taker_fee_rate":"0.0005"})
}
fn usdm_resources() -> BTreeMap<String, Reference> {
    BTreeMap::from([
        ("public".into(), Reference::load(&v(PUBLIC)).unwrap()),
        ("account".into(), Reference::load(&v(ACCOUNT)).unwrap()),
    ])
}
#[test]
fn original_resources_verify_content_authority_document_and_blob_identity() {
    for (raw, id, provider, sha) in [
        (
            SPOT,
            SPOT_ID,
            "onlyalpha-plugin-binance-spot/reference@2",
            "1e01aa21f4a7c17e64d53293a49c725fee45d71dd609fc3641a940c69a14dde5",
        ),
        (
            PUBLIC,
            PUBLIC_ID,
            "onlyalpha-plugin-binance-usdm/reference@2",
            "e4957e833276f6968d8b35edf77f6c4d650e4358f4d12178b9aa70b19b00cc9c",
        ),
        (
            ACCOUNT,
            ACCOUNT_ID,
            "onlyalpha-plugin-binance-usdm/reference@2",
            "b48bcaf6afbcdea71f8319ea71eccadc066146aa958cf17ded0a4ea34ae1c37c",
        ),
    ] {
        let payload = v(raw);
        let resource = Reference::load(&payload).unwrap();
        assert_eq!(resource.fingerprint(), id);
        assert_eq!(resource.payload(), &payload);
        let bytes = json!({"schema_version":2,"resource_id":"exact","provider_id":provider,"payload":payload}).to_string();
        assert_eq!(
            Reference::document(bytes.as_bytes(), sha, "exact")
                .unwrap()
                .fingerprint(),
            id
        );
        assert!(Reference::document(bytes.as_bytes(), &"0".repeat(64), "exact").is_err());
        assert!(Reference::document(bytes.as_bytes(), sha, "another").is_err());
        for invalid in [
            bytes.replace(r#""schema_version":2"#, r#""schema_version":1"#),
            bytes.replace(
                r#""resource_id":"exact""#,
                r#""resource_id":"exact","resource_id":"exact""#,
            ),
            bytes.replace(provider, "onlyalpha-plugin-binance-other/reference@2"),
        ] {
            let rebound_sha: String = Sha256::digest(invalid.as_bytes())
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect();
            assert!(Reference::document(invalid.as_bytes(), &rebound_sha, "exact").is_err());
        }
        let mut changed = payload;
        let root = if raw == SPOT {
            &mut changed["authority"]
        } else {
            &mut changed
        };
        root["references"][0]["content_fingerprint"] = json!("0".repeat(64));
        assert!(Reference::load(&changed).is_err());
    }
}
#[test]
fn spot_rule_records_require_canonical_json_integers_for_both_rule_scopes() {
    let original = v(SPOT);
    let rows = original["authority"]["references"].as_array().unwrap();
    let at = t("2026-08-28T10:00:00Z");
    let rule = |integer| {
        json!({
            "rule_type":"EXCHANGE_MAX_NUM_ORDERS",
            "category":"CAPACITY",
            "values":[["count",integer],["maximum",u64::MAX],["decimal_text","-0.00"]]
        })
    };
    let valid = rule(json!(0));
    let invalid = rule(v("-0"));
    assert!(Reference::spot(at, json!([valid]), rows.clone()).is_ok());
    assert_eq!(
        Reference::spot(at, json!([invalid]), rows.clone()).unwrap_err(),
        "REFERENCE_RULE_VALUE"
    );

    let mut rows = rows.clone();
    rows[0]["rules"] = json!([valid]);
    assert!(Reference::spot(at, json!([]), rows.clone()).is_ok());
    rows[0]["rules"] = json!([invalid]);
    assert_eq!(
        Reference::spot(at, json!([]), rows).unwrap_err(),
        "REFERENCE_RULE_VALUE"
    );
}

#[test]
fn spot_exact_as_of_filters_and_static_limit_notional() {
    let resources = BTreeMap::from([("spot".into(), Reference::load(&v(SPOT)).unwrap())]);
    let config = json!({"reference_resource_id":"spot","expected_reference_fingerprint":SPOT_ID,"maker_fee_rate":"0.001","taker_fee_rate":"0.001"});
    let binding = MarketBinding::resolve(Product::Spot, &config, &resources).unwrap();
    let policy = binding
        .compile("BTCUSDT.BINANCE", t("2026-08-28T10:00:00Z"))
        .unwrap();
    assert!(
        binding
            .compile("BTCUSDT.BINANCE", t("2026-08-28T09:59:59Z"))
            .is_err()
    );
    let r = policy.record();
    assert_eq!(r["timezone"], "UTC");
    assert_eq!(r["continuous_24x7"], true);
    assert_eq!(r["position_mode"], "NETTING");
    assert_eq!(r["short_allowed"], false);
    assert_eq!(r["price_tick"], "0.01");
    assert_eq!(r["quantity_step"], "0.00001");
    assert_eq!(
        r["dynamic_price_requirements"][0]["reference_kind"],
        "VENUE_REFERENCE_PRICE_OR_TRADE_AVERAGE"
    );
    assert!(policy.validate_limit(&d("10"), &d("1")).is_ok());
    assert_eq!(
        policy.validate_limit(&d("4"), &d("1")),
        Err("NOTIONAL_BELOW_MINIMUM")
    );
    assert_eq!(
        policy.validate_limit(&d("101"), &d("1")),
        Err("NOTIONAL_ABOVE_MAXIMUM")
    );
    assert!(policy.validate_limit(&d("10.005"), &d("1")).is_err());
    assert!(policy.validate_limit(&d("10"), &d("1.000001")).is_err());
}

#[test]
fn spot_repeated_resolution_reproduces_policy_and_changed_minimum_notional_changes_it() {
    let at = t("2026-08-28T10:00:00Z");
    let compile = |reference: Reference| {
        let config = json!({"reference_resource_id":"spot","expected_reference_fingerprint":reference.fingerprint(),"maker_fee_rate":"0.001","taker_fee_rate":"0.001"});
        let resources = BTreeMap::from([("spot".into(), reference)]);
        let binding = MarketBinding::resolve(Product::Spot, &config, &resources).unwrap();
        let policy = binding.compile("BTCUSDT.BINANCE", at).unwrap();
        (binding.fingerprint().to_owned(), policy)
    };
    let original = v(SPOT);
    let (first_id, first) = compile(Reference::load(&original).unwrap());
    let (again_id, again) = compile(Reference::load(&original).unwrap());
    assert_eq!(first_id, again_id);
    assert_eq!(first.record(), again.record());
    assert_eq!(
        first.compiled_policy_json().unwrap(),
        again.compiled_policy_json().unwrap()
    );
    let authority = &original["authority"];
    let mut rows = authority["references"].as_array().unwrap().clone();
    assert_eq!(rows[0]["instrument_id"], "BTCUSDT.BINANCE");
    assert_eq!(rows[0]["minimum_notional"], "5");
    rows[0]["minimum_notional"] = json!("6");
    let changed = Reference::spot(at, authority["exchange_rules"].clone(), rows).unwrap();
    let (changed_id, changed) = compile(changed);
    assert_ne!(first_id, changed_id);
    assert_ne!(
        first.record()["policy_fingerprint"],
        changed.record()["policy_fingerprint"]
    );
    assert!(first.validate_limit(&d("5"), &d("1")).is_ok());
    assert_eq!(
        changed.validate_limit(&d("5"), &d("1")),
        Err("NOTIONAL_BELOW_MINIMUM")
    );
    assert!(changed.validate_limit(&d("6"), &d("1")).is_ok());
}
#[test]
fn usdm_requires_exact_account_and_compiles_a_continuous_bounded_curve() {
    let resources = usdm_resources();
    let c = usdm_config();
    let binding = MarketBinding::resolve(Product::Usdm, &c, &resources).unwrap();
    let policy = binding.compile(PERP, t("2026-09-01T08:00:01Z")).unwrap();
    assert_eq!(
        binding.fingerprint(),
        "636a9791c76c9e202bd20775d9efa2881bce3ce9ad8cbb760bdc296d16135d95"
    );
    let body = policy.compiled_policy_json().unwrap();
    let body_sha: String = Sha256::digest(body.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    assert_eq!(
        body_sha,
        "28646b75da194c9b7e596adadb4db5632872a2a9193faf41ecb0b278f3fdd509"
    );
    assert_eq!(policy.record()["policy_fingerprint"], body_sha);
    assert_eq!(v(&body)["compiled_policy_version"], 2);
    assert!(v(&body).get("policy_fingerprint").is_none());
    assert_eq!(policy.static_limit_rules().unwrap().policy(), &body_sha);
    assert_eq!(
        policy.record()["funding_schedule"]["interval_seconds"],
        14400
    );
    assert_eq!(
        policy.record()["funding_schedule"]["valuation_price_kind"],
        "MARK"
    );
    assert_eq!(policy.record()["position_mode"], "NETTING");
    for (notional, initial, maintenance) in [
        ("99999.99", "9999.999", "399.99996"),
        ("100000", "10000", "400"),
        ("100000.01", "10000.001", "400.00005"),
        ("500000", "50000", "2400"),
    ] {
        assert_eq!(
            policy.margin_requirement(&d(notional)).unwrap(),
            (d(initial), d(maintenance))
        );
    }
    for n in ["-1", "500000.01"] {
        assert!(policy.margin_requirement(&d(n)).is_err());
    }
    for date in ["2026-07-31T23:59:59Z", "2026-09-02T00:00:00Z"] {
        assert!(binding.compile(PERP, t(date)).is_err());
    }
    for (key, bad) in [
        ("requested_position_mode", "HEDGING"),
        ("requested_margin_mode", "ISOLATED"),
        ("requested_leverage", "11"),
        ("account_reference_resource_id", "missing"),
        ("account_reference_resource_id", "public"),
        ("expected_account_reference_fingerprint", PUBLIC_ID),
    ] {
        let mut cfg = c.clone();
        cfg[key] = json!(bad);
        assert!(MarketBinding::resolve(Product::Usdm, &cfg, &resources).is_err());
    }
}
#[test]
fn role_specific_fees_use_native_catalog_and_participate_in_composition() {
    let resources = usdm_resources();
    let mut c = usdm_config();
    let first = MarketBinding::resolve(Product::Usdm, &c, &resources).unwrap();
    c["taker_fee_rate"] = json!("0.0006");
    assert_ne!(
        first.fingerprint(),
        MarketBinding::resolve(Product::Usdm, &c, &resources)
            .unwrap()
            .fingerprint()
    );
    let broker = json!({"id":"VIRTUAL_SIMULATION_ZERO","version":"1","broker":"virtual","account":"account-1","families":["zero"]});
    let schedule = json!({"namespace":"BROKER","family":"zero","version":"1","from":0,"to":null,"scope":{"broker":"virtual","account":"account-1","currency":"USDT"},"rules":[{"id":"zero","type":"BROKER_COMMISSION","authority":"BROKER","direction":"CHARGE","scope":"FILL","resolution":"ORDER_FIXED","terms":[{"kind":"FIXED","amount":"0"}],"minimum":null,"maximum":null,"quantum":"0.00000001","rounding":"HALF_EVEN","pipeline":"ROUND_THEN_BOUNDS","side":null,"offset":null,"liquidity":null}]});
    assert!(first.fee_catalog(&broker, &[]).is_err());
    let catalog = first.fee_catalog(&broker, &[schedule]).unwrap();
    let subject = json!({"engine":"e","runtime":"r","account":"account-1","broker":"virtual","gateway":"virtual","generation":"a".repeat(64),"runtime_kind":"BACKTEST","cluster":"c","revision":"b".repeat(64),"instrument":PERP,"market":"BINANCE_USDM","venue":"BINANCE","instrument_class":"DERIVATIVE","currency":{"schema_version":1,"code":"USDT","precision":8,"currency_type":"CRYPTO"},"side":"BUY","offset":"OPEN"});
    let basis = json!({"notional":"60","quantity":"0.001","contracts":null,"currency":"USDT"});
    for (role, amount) in [("MAKER", "0.01200000"), ("TAKER", "0.03000000")] {
        let quote = catalog
            .quote_one_fill(subject.clone(), 1, 1, basis.clone(), Some(role))
            .unwrap()
            .record();
        assert_eq!(quote["charges"], amount);
    }
    assert!(catalog.quote_one_fill(subject, 1, 1, basis, None).is_err());
}
