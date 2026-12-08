use super::*;
use crate::base::OnlyDomainModel;
use serde_json::{Value, json};

fn quote_market_buy() -> Value {
    let instrument: OnlyInstrumentId = "BTCUSDT.X".parse().unwrap();
    let intent =
        OnlyExecutionIntent::from_offset(OnlyOrderSide::Buy, OnlyOffset::None, None).unwrap();
    json!({
        "schema_version":2, "request_id":{"schema_version":1,"value":"request"},
        "instrument_id":instrument.to_record(), "side":"BUY", "order_type":"MARKET",
        "quantity":null, "quote_budget":{"schema_version":1,"amount":"100.00","currency":{
            "schema_version":1,"code":"USDT","precision":2,"currency_type":"CRYPTO"
        }},
        "base_quantity_precision":3, "time_in_force":"GTC", "account_id":null,
        "offset":"NONE", "price":null, "stop_price":null, "expire_time":null,
        "tags":[], "metadata":{}, "execution_intent":intent.to_record()
    })
}

#[test]
fn quote_market_buy_round_trips_without_a_base_quantity() {
    let original = quote_market_buy();
    let order = OnlyOrderRequest::from_record(&original).unwrap();
    assert_eq!(order.to_record(), original);
}

#[test]
fn quote_market_buy_requires_a_single_positive_budget() {
    let original = quote_market_buy();
    for (path, invalid) in [
        ("/quote_budget/amount", json!("0.00")),
        ("/quote_budget/amount", json!("-0.01")),
        ("/base_quantity_precision", json!(19)),
        ("/base_quantity_precision", Value::Null),
        (
            "/quantity",
            json!({"schema_version":1,"value":"0.125","precision":3}),
        ),
        ("/side", json!("SELL")),
        ("/order_type", json!("LIMIT")),
    ] {
        let mut changed = original.clone();
        *changed.pointer_mut(path).unwrap() = invalid;
        assert!(OnlyOrderRequest::from_record(&changed).is_err(), "{path}");
    }
}
