use super::*;
use serde_json::{Value, json};

fn original(rows: Value) -> wit::ReferencePart {
    let bytes = serde_json::to_vec(&json!({"symbols": rows})).unwrap();
    wit::ReferencePart {
        role: wit::ReferenceRole::UsdmExchangeInfo,
        source_ref: "/fapi/v1/exchangeInfo".into(),
        request_parameters: vec![],
        original_sha256: sha256_hex(&bytes),
        bytes,
    }
}

fn linear() -> Value {
    json!({"symbol":"BTCUSDT","pair":"BTCUSDT","contractType":"PERPETUAL",
           "baseAsset":"BTC","quoteAsset":"USDT","marginAsset":"USDT"})
}

#[test]
fn historical_reference_selector_requires_the_original_usdm_catalogue() {
    let part = original(json!([linear()]));
    let required = part.original_sha256.clone();
    assert!(UsdmReferenceHistoryBinding::from_exchange_info(&part, &required, "BTCUSDT").is_ok());

    let mut wrong_role = part.clone();
    wrong_role.role = wit::ReferenceRole::UsdmFundingInfo;
    assert!(
        UsdmReferenceHistoryBinding::from_exchange_info(&wrong_role, &required, "BTCUSDT").is_err()
    );
    assert!(UsdmReferenceHistoryBinding::from_exchange_info(&part, &required, "ETHUSDT").is_err());

    let replacement = original(json!([linear(), {"symbol":"ETHUSDT"}]));
    assert_ne!(replacement.original_sha256, required);
    assert!(
        UsdmReferenceHistoryBinding::from_exchange_info(&replacement, &required, "BTCUSDT")
            .is_err()
    );
}

#[test]
fn coin_m_or_ambiguous_symbol_cannot_supply_a_linear_reference_binding() {
    for (field, replacement) in [
        ("pair", "BTCUSD"),
        ("marginAsset", "BTC"),
        ("contractType", "CURRENT_QUARTER"),
    ] {
        let mut row = linear();
        row[field] = json!(replacement);
        let part = original(json!([row]));
        assert!(
            UsdmReferenceHistoryBinding::from_exchange_info(
                &part,
                &part.original_sha256,
                "BTCUSDT"
            )
            .is_err()
        );
    }
    let ambiguous = original(json!([linear(), linear()]));
    assert!(
        UsdmReferenceHistoryBinding::from_exchange_info(
            &ambiguous,
            &ambiguous.original_sha256,
            "BTCUSDT"
        )
        .is_err()
    );

    let inverse = original(
        json!([{"symbol":"BTCUSD_PERP","pair":"BTCUSD","contractType":"PERPETUAL",
                                    "baseAsset":"BTC","quoteAsset":"USD","marginAsset":"BTC"}]),
    );
    assert!(
        UsdmReferenceHistoryBinding::from_exchange_info(
            &inverse,
            &inverse.original_sha256,
            "BTCUSD_PERP"
        )
        .is_err()
    );
}
