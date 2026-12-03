//! Spot Probe derives its reference and closed history from the same scoped HTTP sequence.
use super::*;

const TARGET: &str = "600000";

fn minute(opened: i64) -> Value {
    json!([
        opened,
        "10.00",
        "12.00",
        "9.00",
        "11.00",
        "1.50000",
        opened + 59_999,
        "16.50",
        2,
        "0.00",
        "0.00",
        "0"
    ])
}

fn reference(symbol: &str) -> Value {
    json!({"symbols":[{
        "symbol": symbol, "baseAsset": "BTC", "quoteAsset": "USDT", "status":"TRADING",
        "filters":[
            {"filterType":"PRICE_FILTER", "tickSize":"0.01"},
            {"filterType":"LOT_SIZE", "stepSize":"0.00001", "minQty":"0.00001"}
        ]
    }]})
}

fn probe(
    reference_query: &str,
    reference_response: &str,
    history_symbol: &str,
    history_rows: Value,
    expected_driver_calls: usize,
) -> Result<SourceOutput> {
    let symbols = serde_json::to_string(&[reference_query]).unwrap();
    let steps = [
        rest_read(1, "ping", &[]),
        rest_read(2, "time", &[]),
        rest_read(
            3,
            "exchange-info",
            &[("symbols", &symbols), ("showPermissionSets", "false")],
        ),
        rest_read(
            4,
            "klines",
            &[
                ("symbol", history_symbol),
                ("interval", "1m"),
                ("startTime", "60000"),
                ("endTime", "179999"),
                ("limit", "2"),
            ],
        ),
        ready_report(
            json!({"spot-symbol":TARGET}),
            &["connectivity", "reference-data", "historical-data"],
            30,
            Some("ready"),
        ),
    ];
    run_probe(
        FixtureKind::SpotHistoryProbe,
        &steps,
        vec![
            http_response(json!({})),
            http_response(json!({"serverTime":180_500})),
            http_response(reference(reference_response)),
            http_response(history_rows),
        ],
        30,
        expected_driver_calls,
    )
}

#[test]
fn reference_and_complete_minute_history_use_the_probed_symbol_and_server_time() {
    let output = probe(
        TARGET,
        TARGET,
        TARGET,
        json!([minute(60_000), minute(120_000)]),
        4,
    )
    .unwrap();
    let SourceOutput::Finished(wit::OperationResult::Probe(report)) = output else {
        panic!("expected the verified Spot probe report")
    };
    assert_eq!(report.target, wit::ProbeTarget::SpotSymbol(TARGET.into()));
    assert_eq!(report.status, Some(wit::ProbeStatus::Ready));
    assert_eq!(report.checks.len(), 3);
    for kind in [
        wit::ProbeCheckKind::Connectivity,
        wit::ProbeCheckKind::ReferenceData,
        wit::ProbeCheckKind::HistoricalData,
    ] {
        let check = report
            .checks
            .iter()
            .find(|check| check.check == kind)
            .unwrap();
        assert_eq!(check.status, wit::ProbeStatus::Ready);
        assert!(check.code.is_none());
    }
}

#[test]
fn another_symbols_reference_or_history_cannot_complete_the_selected_probe() {
    for (reference_query, reference_response, history_symbol, expected_driver_calls) in [
        ("000001", TARGET, TARGET, 2),
        (TARGET, "000001", TARGET, 3),
        (TARGET, TARGET, "000001", 3),
    ] {
        let error = probe(
            reference_query,
            reference_response,
            history_symbol,
            json!([minute(60_000), minute(120_000)]),
            expected_driver_calls,
        )
        .err()
        .expect("foreign symbol acquired Ready");
        assert!(
            error
                .to_string()
                .contains("WASM_SOURCE_PROBE_REQUEST_SCOPE"),
            "{error}"
        );
    }
}

#[test]
fn a_short_page_or_still_forming_minute_cannot_complete_the_probe_window() {
    for rows in [
        json!([minute(60_000)]),
        json!([minute(120_000), minute(180_000)]),
    ] {
        let error = probe(TARGET, TARGET, TARGET, rows, 4)
            .err()
            .expect("incomplete window acquired Ready");
        assert!(
            error.to_string().contains("WASM_SOURCE_PROBE_RELATION"),
            "{error}"
        );
    }
}

#[test]
fn spot_probe_rejects_undeclared_routes_options_and_early_history_before_handoff() {
    for request in [
        rest_read(1, "history", &[("symbol", TARGET)]),
        rest_read(
            1,
            "exchange-info",
            &[("symbols", "[\"600000\"]"), ("showPermissionSets", "true")],
        ),
        rest_read(
            1,
            "exchange-info",
            &[("symbols", "[\"000001\"]"), ("showPermissionSets", "false")],
        ),
        rest_read(
            1,
            "klines",
            &[
                ("symbol", TARGET),
                ("interval", "1m"),
                ("startTime", "60000"),
                ("endTime", "179999"),
                ("limit", "2"),
            ],
        ),
    ] {
        let error = run_probe(
            FixtureKind::SpotHistoryProbe,
            &[request],
            vec![http_response(json!({}))],
            30,
            0,
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("WASM_SOURCE_PROBE_REQUEST_SCOPE"),
            "{error}"
        );
    }
}
