use super::*;

#[test]
fn market_quantity_floor_is_checked_before_cash() {
    // 受控规则向量。市价过滤器没有独立步长，仍须满足 LOT_SIZE。
    let snapshot = SpotRuleSnapshot::capture(
        json!({
            "symbol":"BTCUSDT","baseAsset":"BTC","quoteAsset":"USDT",
            "status":"TRADING","isSpotTradingAllowed":true,"orderTypes":["MARKET"],
            "baseAssetPrecision":8,"quoteAssetPrecision":8,"quoteCommissionPrecision":8,
            "filters":[
                {"filterType":"LOT_SIZE","minQty":"0.00001000","maxQty":"9000.00000000","stepSize":"0.00001000"},
                {"filterType":"MARKET_LOT_SIZE","minQty":"0.00000000","maxQty":"261.18198650","stepSize":"0.00000000"},
                {"filterType":"NOTIONAL","minNotional":"5.00000000","maxNotional":"9000000.00000000",
                 "applyMinToMarket":true,"applyMaxToMarket":false,"avgPriceMins":5}
            ]
        }),
        OnlyTimestamp::from_unix_nanos(1_798_086_105_888_000_000_i64.into()),
        "controlled-quantity-window",
    )
    .unwrap();
    let price = BigDecimal::from(60_000);
    let reason = |q: &str| snapshot.rule_reason(&q.parse().unwrap(), &price).unwrap();
    assert_eq!(reason("261.18198"), None);
    assert_eq!(reason("261.18199"), Some("MARKET_LOT_SIZE"));
    assert_eq!(reason("261.18198650"), Some("LOT_SIZE"));
    assert_eq!(reason("0.00008"), Some("NOTIONAL"));
    assert_eq!(reason("0.00009"), None);
}
