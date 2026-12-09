use super::*;
use onlyalpha_wasm_host::{
    io::{Route, RouteProtocol, RouteUse},
    source_plugin::types::{Currency, Instrument, Observation, ReferencePart, ReferenceRole},
};
use serde_json::json;
use std::sync::atomic::{AtomicU64, Ordering};

const CAPTURE: &str = "fixture";
const ARTIFACT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const LIMIT: usize = 16 * 1024;
const END_NS: i64 = 120_000_000_000;
const RECEIVED_NS: i64 = 120_001_000_107;
const FULL_PAGE: &[u8] = br#"[[0,"100","120","90","105","0",59999,"0",0,"0","0","0"],[60000,"105","120","90","110","0",119999,"0",0,"0","0","0"]]"#;
const REVISED_PAGE: &[u8] = br#"[[0,"100","120","90","106","0",59999,"0",0,"0","0","0"],[60000,"105","120","90","110","0",119999,"0",0,"0","0","0"]]"#;
const FIRST_PAGE: &[u8] = br#"[[0,"100","120","90","105.00","0",59999,"0",0,"0","0","0"]]"#;
const SECOND_PAGE: &[u8] = br#"[[60000,"105","120","90","110","0",119999,"0",0,"0","0","0"]]"#;

struct TestDirectory(PathBuf);

impl TestDirectory {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "onlyalpha-binance-recorder-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn scope(kind: UsdmHistoryKind) -> OperationRequest {
    let currency = |code: &str| Currency {
        code: code.into(),
        precision: 8,
        kind: "CRYPTO".into(),
    };
    let instrument = Instrument {
        id: "BTCUSDT-PERP.BINANCE".into(),
        raw_symbol: "BTCUSDT".into(),
        asset_class: "CRYPTOCURRENCY".into(),
        instrument_type: "CRYPTO_PERPETUAL".into(),
        market_type: "DERIVATIVE".into(),
        quote_currency: currency("USDT"),
        settlement_currency: currency("USDT"),
        base_currency: Some(currency("BTC")),
        margin_currency: Some(currency("USDT")),
        price_precision: 2,
        quantity_precision: 3,
        tick_size: ("0.01".into(), 2),
        step_size: ("0.001".into(), 3),
        multiplier: "1".into(),
        minimum_quantity: None,
        maximum_quantity: None,
        minimum_notional: None,
        maximum_notional: None,
        minimum_price: None,
        maximum_price: None,
        lot_size: None,
        version: "1".into(),
        activation: None,
        effective_from: None,
        effective_to: None,
        timezone: "UTC".into(),
        calendar_id: None,
        session_profile: None,
        status: "ACTIVE".into(),
    };
    OperationRequest::UsdmHistory(UsdmHistoryRequest {
        instrument,
        data_version: "fixture-series".into(),
        start_ms: 0,
        end_ms: 120_000,
        kind,
    })
}

fn identity() -> Identity {
    Identity {
        provider: "binance".into(),
        venue: "BINANCE".into(),
        market: "USD_M".into(),
        environment: "GLOBAL".into(),
        source_id: "BINANCE_USDM".into(),
    }
}

fn expected_endpoint(operation: &OperationRequest) -> (&'static str, &'static str, &'static str) {
    match history(operation).kind {
        UsdmHistoryKind::Mark => ("usdm-mark", "/fapi/v1/markPriceKlines", "symbol"),
        UsdmHistoryKind::Index => ("usdm-index", "/fapi/v1/indexPriceKlines", "pair"),
        _ => unreachable!(),
    }
}

fn history(operation: &OperationRequest) -> &UsdmHistoryRequest {
    let OperationRequest::UsdmHistory(history) = operation else {
        unreachable!()
    };
    history
}

fn route(operation: &OperationRequest) -> Route {
    let (key, path, selector) = expected_endpoint(operation);
    let mut query_keys = ["endTime", "interval", "limit", "startTime", selector];
    query_keys.sort_unstable();
    Route {
        key: key.into(),
        host: "fixture.invalid".into(),
        port: 443,
        path: path.into(),
        purpose: RouteUse::SourceRead,
        protocol: RouteProtocol::Https {
            method: Method::Get,
            query_keys: query_keys.into_iter().map(String::from).collect(),
        },
        credential: None,
        authentication: Default::default(),
    }
}

fn archive_record(
    operation: &OperationRequest,
    capture: &str,
    request_id: u32,
    start_ms: i64,
    limit: i64,
    raw: &[u8],
) -> Vec<u8> {
    let route = route(operation);
    let (_, path, selector) = expected_endpoint(operation);
    let RouteProtocol::Https { query_keys, .. } = &route.protocol else {
        unreachable!()
    };
    let routes_sha256 = original_sha256(&onlyalpha_json::compact_bytes(&json!([{
        "authentication-headers": [], "authentication-query": [], "credential-version": null,
        "host": route.host, "key": route.key, "path": path, "port": route.port, "purpose": "source-read",
        "transport": {"https": {"method": "get", "query-keys": query_keys}},
    }])));
    let observation = Observation {
        request_id,
        stream_id: "rest".into(),
        event_type: path.into(),
        event_ns: None,
        provider_event_id: None,
        provider_sequence: None,
        facts: vec![],
    };
    let end_ms = history(operation).end_ms.min(start_ms + limit * 60_000) - 1;
    let transport = json!({"Http": {
        "request": {
            "route": route, "method": Method::Get, "body": [],
            "parameters": [[selector, "BTCUSDT"], ["startTime", &start_ms.to_string()], ["endTime", &end_ms.to_string()], ["limit", &limit.to_string()], ["interval", "1m"]],
            "query": format!("{selector}=BTCUSDT&startTime={start_ms}&endTime={end_ms}&limit={limit}&interval=1m")
        },
        "status": 200, "at": RECEIVED_NS, "retry": null
    }});
    let header = serde_json::to_vec(&(
        capture,
        ARTIFACT,
        routes_sha256,
        None::<String>,
        identity(),
        operation,
        observation,
        transport,
    ))
    .unwrap();
    // Original persisted envelope predates the exchange-info and transport-time proof.
    let mut bytes = b"OnlyAlpha.SourceObservation\0\x02".to_vec();
    bytes.extend(u32::try_from(header.len()).unwrap().to_be_bytes());
    bytes.extend(header);
    bytes.extend(raw);
    bytes
}

fn install_archive(directory: &Path, capture: &str, sequence: u64, bytes: &[u8]) -> Receipt {
    let receipt = Receipt {
        sequence,
        sha256: original_sha256(bytes),
    };
    let capture = directory.join(capture);
    fs::create_dir_all(&capture).unwrap();
    fs::write(
        capture.join(format!("{sequence:016}-{}", receipt.sha256)),
        bytes,
    )
    .unwrap();
    receipt
}

fn open(directory: &Path, capture: &str, operation: &OperationRequest) -> FileHistoryRecorder {
    FileHistoryRecorder::open(
        directory,
        capture,
        ARTIFACT,
        identity(),
        operation.clone(),
        Routes::new([route(operation)]).unwrap(),
        LIMIT,
        8,
    )
    .unwrap()
}

fn binding(server_time: i64) -> UsdmReferenceHistoryBinding {
    let bytes = serde_json::to_vec(&json!({
        "serverTime": server_time,
        "symbols": [{"symbol":"BTCUSDT","pair":"BTCUSDT","contractType":"PERPETUAL",
            "baseAsset":"BTC","quoteAsset":"USDT","marginAsset":"USDT"}],
    }))
    .unwrap();
    let expected = original_sha256(&bytes);
    let part = ReferencePart {
        role: ReferenceRole::UsdmExchangeInfo,
        source_ref: "/fapi/v1/exchangeInfo".into(),
        request_parameters: vec![],
        original_sha256: expected.clone(),
        bytes,
    };
    UsdmReferenceHistoryBinding::from_exchange_info(&part, &expected, "BTCUSDT").unwrap()
}

fn reference_observation(
    operation: &OperationRequest,
    capture: &str,
    request_id: u32,
    start_ms: i64,
    raw: &[u8],
    binding: &UsdmReferenceHistoryBinding,
) -> SourceObservation {
    let legacy = archive_record(operation, capture, request_id, start_ms, 2, raw);
    let routes = Routes::new([route(operation)]).unwrap();
    let mut row = SourceObservation::decode(&legacy, &routes, LIMIT).unwrap();
    row.usdm_reference_history = Some(UsdmReferenceHistoryEvidence {
        exchange_info_sha256: binding.exchange_info_sha256().into(),
        request_started_at_ns: END_NS,
    });
    row
}

fn claim_facts(row: &mut SourceObservation, start_ms: i64) {
    let history = history(&row.operation);
    let family = reference_family(history.kind).unwrap();
    let SourceRaw::Http(page) = &row.raw else {
        unreachable!()
    };
    row.value.facts = normalize_page(
        &page.bytes,
        family,
        &history.instrument.id.parse().unwrap(),
        &history.data_version,
        start_ms,
        history.end_ms,
        2,
        page.received_at_ns,
    )
    .unwrap()
    .facts
    .iter()
    .map(|fact| reference_fact(family, fact))
    .collect();
}

fn read_window(
    recorder: &mut FileHistoryRecorder,
    operation: &OperationRequest,
    receipts: &[Receipt],
) -> Vec<ReferencePrice> {
    recorder.finish(operation, receipts).unwrap();
    receipts
        .iter()
        .flat_map(|receipt| recorder.read_confirmed(receipt).unwrap().value.facts)
        .map(|fact| {
            let Fact::ReferencePrice(fact) = fact else {
                panic!("参考价来源发出了另一类事实")
            };
            fact
        })
        .collect()
}

#[test]
fn legacy_raw_only_usdm_capture_is_readable_but_cannot_finish() {
    let directory = TestDirectory::new();
    let operation = scope(UsdmHistoryKind::Mark);
    let bytes = archive_record(&operation, CAPTURE, 1, 0, 2, FULL_PAGE);
    let receipt = install_archive(&directory.0, CAPTURE, 1, &bytes);
    let mut recorder = open(&directory.0, CAPTURE, &operation);
    let recorded = recorder.read_confirmed(&receipt).unwrap();
    assert!(matches!(recorded.raw, SourceRaw::Http(page) if page.bytes == FULL_PAGE));
    assert!(recorded.value.facts.is_empty());
    assert!(
        recorder.finish(&operation, &[receipt]).is_err(),
        "旧原页缺少独立目录与请求发起证明，却通过了完整切片核验"
    );
}

#[test]
fn complete_usdm_reference_captures_reopen_with_their_original_ordered_receipts() {
    for (kind, price_kind) in [
        (UsdmHistoryKind::Mark, PriceKind::Mark),
        (UsdmHistoryKind::Index, PriceKind::Index),
    ] {
        let directory = TestDirectory::new();
        let operation = scope(kind);
        let binding = binding(1);
        let write_capture = |capture, pages: &[(i64, &[u8])]| {
            let mut recorder = open(&directory.0, capture, &operation)
                .with_usdm_reference_history(binding.clone())
                .unwrap();
            pages
                .iter()
                .enumerate()
                .map(|(index, &(start, raw))| {
                    let mut row = reference_observation(
                        &operation,
                        capture,
                        u32::try_from(index + 1).unwrap(),
                        start,
                        raw,
                        &binding,
                    );
                    claim_facts(&mut row, start);
                    let receipt = recorder.append(&row).unwrap();
                    assert_eq!(recorder.read_confirmed(&receipt).unwrap(), row);
                    receipt
                })
                .collect::<Vec<_>>()
        };
        let a = write_capture("a", &[(0, FULL_PAGE)]);
        let b = write_capture("b", &[(0, REVISED_PAGE)]);
        let split = write_capture("split", &[(0, FIRST_PAGE), (60_000, SECOND_PAGE)]);
        let reopen = |capture| {
            open(&directory.0, capture, &operation)
                .with_usdm_reference_history(binding.clone())
                .unwrap()
        };
        let mut recorder_a = reopen("a");
        let frozen_a = read_window(&mut recorder_a, &operation, &a);
        assert_eq!(frozen_a.len(), 2);
        assert!(frozen_a.iter().all(|fact| fact.kind == price_kind));
        assert_eq!(frozen_a[0].value.0, "105");
        assert_eq!(frozen_a[0].event_at, "1970-01-01T00:01:00Z");
        assert_eq!(frozen_a[0].initialized_at, "1970-01-01T00:02:00.001000Z");
        assert_ne!(a, b);
        assert!(recorder_a.finish(&operation, &b).is_err());
        assert!(recorder_a.read_usdm_reference_history(&b).is_err());
        assert!(recorder_a.read_confirmed(&b[0]).is_err());
        assert_eq!(read_window(&mut recorder_a, &operation, &a), frozen_a);
        drop(recorder_a);
        assert_eq!(read_window(&mut reopen("a"), &operation, &a), frozen_a);
        assert!(
            open(&directory.0, "a", &operation)
                .with_usdm_reference_history(self::binding(2))
                .is_err()
        );

        let revised = read_window(&mut reopen("b"), &operation, &b);
        assert_eq!(
            revised[0].lineage.data_version,
            frozen_a[0].lineage.data_version
        );
        assert_eq!(revised[0].value.0, "106");
        assert_ne!(revised[0].lineage.fact_id, frozen_a[0].lineage.fact_id);
        assert_eq!(revised[1].lineage.fact_id, frozen_a[1].lineage.fact_id);
        let original_rows = reopen("a").read_usdm_reference_history(&a).unwrap();
        let revised_rows = reopen("b").read_usdm_reference_history(&b).unwrap();
        assert_eq!(
            original_rows[0].source_cut_row()["facts"][0]["value"]["value"],
            "105"
        );
        assert_eq!(
            revised_rows[0].source_cut_row()["facts"][0]["value"]["value"],
            "106"
        );

        let mut split_recorder = reopen("split");
        let rows = split_recorder.read_usdm_reference_history(&split).unwrap();
        assert_eq!(rows.len(), 2);
        for (row, raw) in rows.iter().zip([FIRST_PAGE, SECOND_PAGE]) {
            let original = &raw[1..raw.len() - 1];
            assert_eq!(row.raw.as_bytes(), original);
            assert_eq!(
                row.source_cut_row()["raw_sha256"],
                original_sha256(original)
            );
            assert_eq!(row.request_started_at_ns, END_NS);
            assert_eq!(row.received_at_ns, RECEIVED_NS);
        }
        assert_eq!(
            rows[0].source_cut_row()["facts"][0]["value"]["value"],
            "105.00"
        );
        assert!(
            split_recorder
                .read_usdm_reference_history(&split[..1])
                .is_err()
        );
        assert!(
            split_recorder
                .read_usdm_reference_history(&[split[1].clone(), split[0].clone()])
                .is_err()
        );
        assert!(
            split_recorder
                .read_usdm_reference_history(&[b[0].clone(), split[1].clone()])
                .is_err()
        );
        let repaged = read_window(&mut split_recorder, &operation, &split);
        for (original, split) in frozen_a.iter().zip(&repaged) {
            assert_eq!(original.lineage.fact_id, split.lineage.fact_id);
            assert_eq!(original.event_at, split.event_at);
            assert_eq!(
                original.lineage.source_sequence,
                split.lineage.source_sequence
            );
        }
        assert_ne!(
            frozen_a[0].lineage.source_sha256,
            repaged[0].lineage.source_sha256
        );
        assert!(split_recorder.finish(&operation, &split[..1]).is_err());
        assert!(
            split_recorder
                .finish(&operation, &[split[1].clone(), split[0].clone()])
                .is_err()
        );

        let path = split_recorder.path(&split[1]).unwrap();
        fs::write(path, b"truncated archive").unwrap();
        assert!(split_recorder.read_confirmed(&split[1]).is_err());
        assert!(split_recorder.finish(&operation, &split).is_err());
        assert!(split_recorder.read_usdm_reference_history(&split).is_err());
    }
}

#[test]
fn independently_hashed_usdm_pages_cannot_replace_proof_or_extend_coverage() {
    let directory = TestDirectory::new();
    let operation = scope(UsdmHistoryKind::Mark);
    let binding = binding(1);
    for (capture, mutate) in [
        ("false-price", 0),
        ("false-raw", 1),
        ("early-request", 2),
        ("false-directory", 3),
        ("failed-response", 4),
    ] {
        let mut row = reference_observation(&operation, capture, 1, 0, FULL_PAGE, &binding);
        claim_facts(&mut row, 0);
        match mutate {
            0 => {
                let Fact::ReferencePrice(fact) = &mut row.value.facts[0] else {
                    unreachable!()
                };
                fact.value.0 = "106".into();
            }
            1 => {
                let SourceRaw::Http(raw) = &mut row.raw else {
                    unreachable!()
                };
                raw.bytes = REVISED_PAGE.to_vec();
            }
            2 => {
                row.usdm_reference_history
                    .as_mut()
                    .unwrap()
                    .request_started_at_ns = END_NS - 1
            }
            3 => {
                row.usdm_reference_history
                    .as_mut()
                    .unwrap()
                    .exchange_info_sha256 = self::binding(2).exchange_info_sha256().into()
            }
            4 => {
                let SourceRaw::Http(raw) = &mut row.raw else {
                    unreachable!()
                };
                raw.status = 503;
                row.value.facts.clear();
            }
            _ => unreachable!(),
        }
        let receipt = install_archive(&directory.0, capture, 1, &row.encode(LIMIT).unwrap());
        let mut recorder = open(&directory.0, capture, &operation);
        assert_eq!(recorder.read_confirmed(&receipt).unwrap(), row);
        if mutate == 3 {
            assert!(
                recorder
                    .with_usdm_reference_history(binding.clone())
                    .is_err()
            );
        } else {
            let mut recorder = recorder
                .with_usdm_reference_history(binding.clone())
                .unwrap();
            assert!(
                recorder
                    .read_usdm_reference_history(std::slice::from_ref(&receipt))
                    .is_err()
            );
            assert!(
                recorder.finish(&operation, &[receipt]).is_err(),
                "{capture}"
            );
        }
    }

    for (capture, second_page) in [("overlap", Some(FIRST_PAGE)), ("short", None)] {
        let mut recorder = open(&directory.0, capture, &operation)
            .with_usdm_reference_history(binding.clone())
            .unwrap();
        let mut first = reference_observation(&operation, capture, 1, 0, FIRST_PAGE, &binding);
        claim_facts(&mut first, 0);
        let mut receipts = vec![recorder.append(&first).unwrap()];
        if let Some(raw) = second_page {
            let duplicate = reference_observation(&operation, capture, 2, 60_000, raw, &binding);
            receipts.push(recorder.append(&duplicate).unwrap());
            assert_eq!(recorder.read_confirmed(&receipts[1]).unwrap(), duplicate);
        }
        assert!(recorder.finish(&operation, &receipts).is_err(), "{capture}");
    }
}
