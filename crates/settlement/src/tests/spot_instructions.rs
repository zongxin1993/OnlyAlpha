use crate::compile;
use serde_json::{Value, json};

fn amount(code: &str, precision: u8, value: &str) -> Value {
    json!({"schema_version":1,"amount":value,"currency":{
        "schema_version":1,"code":code,"precision":precision,"currency_type":"CRYPTO"
    }})
}

fn fill(side: &str) -> Value {
    json!({
        "schema_version":3,"side":side,"order":"order","trade":"trade",
        "scope":{"schema_version":1,"engine":"e","runtime":"r","account":"a","gateway":"g",
                 "generation":"a".repeat(64),"runtime_kind":"BACKTEST","cluster":"c",
                 "revision":"r","instrument":"BTCUSDT.VENUE","request":"request"},
        "base":amount("BTC",3,"0.500"),"quote":amount("USDT",2,"56.00"),
        "fees":[{"amount":amount("BNB",3,"0.003"),"from_credit":false}],
        "trading_day":"2026-12-08","time":100,
        "policy":{"id":"IMMEDIATE_SPOT","version":"d".repeat(64),"kind":"SPOT"},
        "provenance":{"reference":"source","fingerprint":"b".repeat(64),"instruction":"origin"},
    })
}

#[test]
fn immediate_spot_instruction_moves_both_principal_assets_and_retains_third_asset_fee() {
    let buy = compile(fill("BUY")).unwrap().record();
    assert_eq!(buy["debit"], amount("USDT", 2, "56.00"));
    assert_eq!(buy["credit"], amount("BTC", 3, "0.500"));
    assert_eq!(buy["fees"][0]["amount"], amount("BNB", 3, "0.003"));
    assert_eq!(buy["schedule"]["asset_trade_available"], "2026-12-08");
    let sell = compile(fill("SELL")).unwrap().record();
    assert_eq!(sell["debit"], buy["credit"]);
    assert_eq!(sell["credit"], buy["debit"]);
    assert_ne!(buy["id"], sell["id"]);
}

#[test]
fn immediate_spot_income_fee_must_be_in_credit_asset_and_covered_by_this_fill() {
    let mut buy = fill("BUY");
    buy["fees"][0] = json!({"amount":amount("BNB",3,"0.003"),"from_credit":true});
    assert!(compile(buy.clone()).is_err());
    buy["fees"][0]["amount"] = amount("BTC", 3, "0.501");
    assert!(compile(buy).is_err());
}
