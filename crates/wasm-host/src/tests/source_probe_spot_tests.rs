use super::*;
use serde_json::json;

#[test]
fn exchange_symbol_and_two_closed_minutes_use_the_observed_filter_precisions() {
    let raw = json!({"symbols":[{
        "symbol":"BTCUSDT", "quoteAsset":"USDT", "baseAsset":"BTC", "status":"TRADING",
        "filters":[{"filterType":"PRICE_FILTER","tickSize":"0.01000000"},
                   {"filterType":"LOT_SIZE","stepSize":"0.00001000","minQty":"0.00001000"}]
    }]});
    let precision = reference_row(&raw, "BTCUSDT").unwrap();
    assert_eq!((precision.price, precision.quantity), (2, 5));
    assert!(reference_row(&raw, "ETHUSDT").is_none());
    assert!(valid_binance_symbol("币安人生USDT"));
    for invalid in ["", "btcusdt", "BTC/USDT", &"A".repeat(65)] {
        assert!(!valid_binance_symbol(invalid));
    }
    let mut numeric_tick = raw.clone();
    numeric_tick["symbols"][0]["filters"][0]["tickSize"] = json!(0.01);
    assert!(reference_row(&numeric_tick, "BTCUSDT").is_none());
    let mut duplicate = raw.clone();
    let filter = duplicate["symbols"][0]["filters"][1].clone();
    duplicate["symbols"][0]["filters"]
        .as_array_mut()
        .unwrap()
        .push(filter);
    assert!(reference_row(&duplicate, "BTCUSDT").is_none());
    let mut bad_grid = raw;
    bad_grid["symbols"][0]["filters"][1]["minQty"] = json!("0.000001");
    assert!(reference_row(&bad_grid, "BTCUSDT").is_none());

    for start in [0, 60_000] {
        let bar = json!([
            start,
            "10.000",
            "11.0",
            "9.00000",
            "10.5000",
            "1.230000",
            start + 59_999,
            "12.915000",
            3,
            "0",
            "0",
            "0"
        ]);
        assert!(closed_bar(&bar, "BTCUSDT", start, precision).is_some());
        // 汇总成交量和成交额保留原始有效位，委托步长只给出表示精度的下界。
        for (text, canonical, digits) in [
            ("0.000000001", "1E-9", 9),
            ("0.000000000000000001", "1E-18", 18),
        ] {
            let mut precise = bar.clone();
            precise[5] = json!(text);
            precise[7] = json!(text);
            let observed = crate::source_plugin::bar::kline(
                &precise,
                "BTCUSDT.BINANCE",
                1,
                precision.price,
                precision.quantity,
                true,
            )
            .unwrap();
            assert_eq!(observed.volume, (canonical.to_owned(), digits));
            assert_eq!(observed.quote_volume, Some((canonical.to_owned(), digits)));
            assert!(closed_bar(&precise, "BTCUSDT", start, precision).is_some());
        }
        for (column, wrong) in [
            (0, json!(start + 1)),
            (2, json!("9.0")),
            (4, json!(10.5)),
            (6, json!(start + 60_000)),
            (4, json!("10.501")),
            (5, json!("-1")),
            (5, json!("0.0000000000000000001")),
            (7, json!("0.0000000000000000001")),
            (8, json!(-1)),
        ] {
            let mut bad = bar.clone();
            bad[column] = wrong;
            assert!(
                closed_bar(&bad, "BTCUSDT", start, precision).is_none(),
                "column {column}"
            );
        }
    }
}

#[test]
fn depth_requires_the_linked_subscription_and_a_valid_snapshot_for_its_symbol() {
    use crate::io::{AuthenticationFields, Route, RouteProtocol};
    let subscription = br#"{"method":"SUBSCRIBE","params":["btcusdt@depth5@100ms"],"id":5}"#;
    let open = ProbeObservation {
        id: 4,
        opened_by: None,
        started_ns: 1,
        completed_ns: 2,
        monotonic: (1, 2),
        request: TransportRequest::Open {
            route: Route {
                key: "depth".into(),
                host: "example.test".into(),
                port: 443,
                path: "/ws".into(),
                purpose: RouteUse::SourceRead,
                protocol: RouteProtocol::Wss {
                    subscribe: subscription.to_vec(),
                    control: None,
                },
                credential: None,
                authentication: AuthenticationFields::default(),
            },
            subscribe: subscription.to_vec(),
        },
        outcome: TransportResult::Opened(0),
    };
    let raw = json!({"lastUpdateId":1,"bids":[["99.5","2.0"]],"asks":[["101","0"]]});
    let mut frame = ProbeObservation {
        id: 5,
        opened_by: Some(4),
        started_ns: 2,
        completed_ns: 3,
        monotonic: (2, 3),
        request: TransportRequest::Receive { stream: 743 },
        outcome: TransportResult::StreamMessage(StreamFrame {
            received_at_ns: 3,
            kind: FrameKind::Text,
            bytes: serde_json::to_vec(&raw).unwrap(),
        }),
    };
    let kind = wit::ProbeCheckKind::RealtimeData;
    assert!(belongs(kind, &open) && belongs(kind, &frame));
    assert!(!belongs(wit::ProbeCheckKind::HistoricalData, &frame));
    assert_eq!(
        ready(kind, "BTCUSDT", &[], &[&open, &frame]),
        Some(CheckVerdict::Ready)
    );
    assert_eq!(ready(kind, "ETHUSDT", &[], &[&open, &frame]), None);
    assert_eq!(ready(kind, "BTCUSDT", &[], &[&open, &frame, &frame]), None);
    frame.opened_by = Some(3);
    assert_eq!(ready(kind, "BTCUSDT", &[], &[&open, &frame]), None);
    frame.opened_by = Some(4);
    for (key, wrong) in [
        ("symbol", json!("ETHUSDT")),
        ("lastUpdateId", json!(-1)),
        ("bids", json!([])),
        ("bids", json!([[99, "2"]])),
        ("asks", json!([["101", "-1"]])),
    ] {
        let mut bad = raw.clone();
        bad[key] = wrong;
        if let TransportResult::StreamMessage(frame) = &mut frame.outcome {
            frame.bytes = serde_json::to_vec(&bad).unwrap();
        }
        assert_eq!(
            ready(kind, "BTCUSDT", &[], &[&open, &frame]),
            Some(CheckVerdict::Failed("MARKET_DATA_SOURCE_UNAVAILABLE"))
        );
    }
}
