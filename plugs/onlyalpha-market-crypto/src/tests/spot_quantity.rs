use super::*;

#[test]
fn market_quantity_floor_is_checked_before_cash() {
    // 使用单标的原始响应及其时标。快照只用于冻结模拟。
    let bytes = include_bytes!(
        "../../../../test-data/crypto-backtest/binance-2026-12-01/spot/exchangeInfo.json"
    );
    let sha = crate::reference::raw_sha256(bytes);
    assert_eq!(
        sha,
        "d22cf8352b6abc05c3eb74a503ad785732968e4dc372cff379ca6c85b77ccbb8"
    );
    let response: Value = serde_json::from_slice(bytes).unwrap();
    assert_eq!(response["symbols"].as_array().unwrap().len(), 1);
    let captured = i128::from(response["serverTime"].as_i64().unwrap()) * 1_000_000;
    let snapshot = SpotRuleSnapshot::capture(
        response["symbols"][0].clone(),
        OnlyTimestamp::from_unix_nanos(captured.into()),
        &format!("exchangeInfo#{sha}"),
    )
    .unwrap();
    assert_eq!(
        snapshot.record()["fingerprint"],
        "1a0b9e917b0f71d46a9f385a8d551a9b785561c2ddb612deec2d8b7b8d4512d0"
    );
    let price = BigDecimal::from(60_000);
    let reason = |q: &str| snapshot.rule_reason(&q.parse().unwrap(), &price).unwrap();
    // 市价过滤器没有独立步长，精确上限本身仍须满足 LOT_SIZE。
    assert_eq!(reason("196.13607"), None);
    assert_eq!(reason("196.13608"), Some("MARKET_LOT_SIZE"));
    assert_eq!(reason("196.13607615"), Some("LOT_SIZE"));
    assert_eq!(reason("0.00008"), Some("NOTIONAL"));
    assert_eq!(reason("0.00009"), None);
}
