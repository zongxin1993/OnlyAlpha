//! 用正式 Host 装入当次编译的在线和冻结来源工件，核对官方原件。
use onlyalpha_data_source_binance::{
    component_installation::{Artifact, install},
    reference_capture::original_sha256,
};
use onlyalpha_wasm_host::{
    ResourceBudget,
    io::{IoBudget, Routes, TransportQueue},
    manager::WasmPluginManager,
    source_plugin::types::*,
};
use std::{env, fs, path::Path};
#[path = "support/installation.rs"]
mod installation;
use installation::{bytes, declaration, spot_installation};

#[test]
fn typed_spot_installation_checks_profile_page_size_and_reconnect_window() {
    let dir =
        env::var_os("ONLYALPHA_WASM_CORE_DIR").expect("provide this build's core Wasm directory");
    let files = ["component", "lookup_verifier", "reference_verifier"]
        .map(|name| bytes(Path::new(&dir), name));
    let hashes = files.each_ref().map(|bytes| original_sha256(bytes));
    let artifact = |index: usize| Artifact {
        bytes: &files[index],
        sha256: &hashes[index],
    };
    for (profile, page, initial, maximum, expected) in [
        ("DEFAULT", 1000, 30_000_000_000, 30_000_000_000, true),
        ("STANDARD", 1000, 30_000_000_000, 30_000_000_000, false),
        ("DEFAULT", 1001, 30_000_000_000, 30_000_000_000, false),
        ("DEFAULT", 1000, 31_000_000_000, 30_000_000_000, false),
        ("DEFAULT", 1000, 30_000_000_000, 301_000_000_000, false),
        ("DEFAULT", 1000, 0, 30_000_000_000, false),
    ] {
        let mut input = spot_installation(&hashes[0]);
        let Configuration::Spot(config) = &mut input.configuration else {
            unreachable!()
        };
        config.endpoint_profile = profile.into();
        config.rest_page_size = page;
        config.reconnect_initial_ns = initial;
        config.reconnect_max_ns = maximum;
        let manager = WasmPluginManager::new(ResourceBudget::default()).unwrap();
        let result = install(&manager, artifact(0), artifact(1), artifact(2), input, None);
        assert_eq!(
            result.is_ok(),
            expected,
            "{profile} {page} {initial} {maximum}"
        );
    }
}

#[test]
fn spot_capture_binds_original_bytes_and_rejects_another_role() {
    let dir =
        env::var_os("ONLYALPHA_WASM_CORE_DIR").expect("provide this build's core Wasm directory");
    let dir = Path::new(&dir);
    let files = ["component", "lookup_verifier", "reference_verifier"].map(|n| bytes(dir, n));
    let hashes = files.each_ref().map(|bytes| original_sha256(bytes));
    let artifact = |index: usize| Artifact {
        bytes: &files[index],
        sha256: &hashes[index],
    };
    let manager = WasmPluginManager::new(ResourceBudget {
        max_fuel_per_call: 100_000_000,
        ..Default::default()
    })
    .unwrap();
    let installation = spot_installation(&hashes[0]);
    let mut session = install(
        &manager,
        artifact(0),
        artifact(1),
        artifact(2),
        installation,
        None,
    )
    .unwrap();
    let parts = [
        (
            ReferenceRole::SpotExchangeInfo,
            "/api/v3/exchangeInfo",
            include_bytes!("fixtures/spot-exchange.json").as_slice(),
        ),
        (
            ReferenceRole::SpotExecutionRules,
            "/api/v3/executionRules",
            include_bytes!("fixtures/spot-execution.json").as_slice(),
        ),
    ];
    let mut input = ReferenceInput {
        scope: ReferenceScope::Spot(SpotReferenceScope {
            environment: "SPOT_TESTNET".into(),
            request: SpotCaptureRequest {
                symbols: vec!["BTCUSDT".into(), "ETHUSDT".into()],
                captured_at: "2026-09-01T08:00:01Z".into(),
            },
        }),
        inputs: parts
            .into_iter()
            .map(|(role, path, raw)| ReferencePart {
                role,
                source_ref: path.into(),
                request_parameters: vec![("symbols".into(), r#"["BTCUSDT","ETHUSDT"]"#.into())],
                original_sha256: original_sha256(raw),
                bytes: raw.into(),
            })
            .collect(),
    };
    let capture = session.normalize_reference(&input).unwrap();
    assert_eq!(
        capture.capture_fingerprint,
        "f49853ae0a81ebcc8e1dca1c5f1ee682652f3cadbd13997fa78493855193173b"
    );
    let [doc] = capture.documents.as_slice() else {
        panic!("expected one Spot reference")
    };
    let loaded = onlyalpha_market_crypto::reference::Reference::document(
        &doc.bytes,
        &doc.document_sha256,
        &doc.id,
    )
    .unwrap();
    assert_eq!(loaded.fingerprint(), doc.fingerprint);
    input.inputs.swap(0, 1);
    assert!(session.normalize_reference(&input).is_err());
}
#[path = "support/wasm_frozen_references.rs"]
mod frozen_references;
#[path = "support/wasm_history.rs"]
mod history;

#[path = "support/wasm_bars.rs"]
mod bars;
#[path = "support/wasm_probe.rs"]
mod probe;
#[path = "support/wasm_spot_facts.rs"]
mod spot_facts;
#[path = "support/wasm_trade_gap.rs"]
mod trade_gap;

#[test]
fn frozen_contract_day_replays_identical_rows_in_both_worlds() {
    use onlyalpha_json::{json, parse_record};
    use onlyalpha_wasm_host::frozen_source::{
        FrozenArtifact, FrozenObject, FrozenRequest, FrozenSource,
    };
    let dir = env::var_os("ONLYALPHA_WASM_CORE_DIR").unwrap();
    let modules = ["frozen_component", "frozen_verifier"].map(|role| bytes(Path::new(&dir), role));
    let hashes = modules.each_ref().map(|wasm| original_sha256(wasm));
    let artifact = |index: usize| FrozenArtifact {
        bytes: &modules[index],
        sha256: &hashes[index],
    };
    let catalog = parse_record(
        include_bytes!(
            "../../../test-data/crypto-backtest/usdm-official-day-sources-2026-12-01.json"
        ),
        8192,
    )
    .unwrap();
    let pins = &catalog["archives"]["contract"];
    let zip: &[u8] = include_bytes!(
        "../../../test-data/crypto-backtest/binance-2026-12-01/contract/official-zip.body"
    );
    let checksum: &[u8] = include_bytes!(
        "../../../test-data/crypto-backtest/binance-2026-12-01/contract/official-checksum.body"
    );
    let model: &[u8] = include_bytes!("../../../test-data/crypto-backtest/usdm-instrument-v1.json");
    assert_eq!(
        original_sha256(model),
        "635595644baf34b88c85972eae5be1b8839dd56adaa39b8520e5c026db615e0e"
    );
    let originals = [
        ("archive", zip),
        ("checksum", checksum),
        ("instrument", model),
    ]
    .map(|(role, bytes)| FrozenObject {
        role: role.into(),
        sha256: original_sha256(bytes),
        bytes: bytes.to_vec(),
    });
    let request = FrozenRequest {
        instrument: "BTCUSDT-PERP.BINANCE".into(),
        minutes: 1,
        start_ms: 1_796_083_200_000,
        end_ms: 1_796_169_600_000,
    };
    let config = json!({"schema_version":3,"environment":"GLOBAL","timeout_ns":1_000_000_000,
        "objects":{"archive":pins["zip_sha256"],"checksum":pins["checksum_sha256"],"instrument":originals[2].sha256},
        "zip_uri":pins["zip_uri"],"day_start_ms":request.start_ms,"member_sha256":pins["csv_sha256"]});
    let source = FrozenSource::install(
        artifact(0),
        artifact(1),
        "onlyalpha-data-source-binance",
        &config,
    )
    .unwrap();
    let result = source.read(&request, &originals).unwrap();
    assert_eq!(result.provenance["market"], "USDM");
    assert_eq!(result.provenance["objects"], config["objects"]);
    assert_eq!(result.provenance["zip_uri"], pins["zip_uri"]);
    assert_eq!(result.provenance["member_sha256"], pins["csv_sha256"]);
    assert_eq!(result.bars.len(), 1440);
    assert_eq!(result.fact_ids.len(), 1440);
    let csv =
        include_str!("../../../test-data/crypto-backtest/binance-2026-12-01/contract/original.csv");
    assert_eq!(original_sha256(csv.as_bytes()), pins["csv_sha256"]);
    let mut lines = csv.lines().skip(1);
    for bar in result.bars {
        let close = lines.next().unwrap().split(',').nth(4).unwrap();
        assert_eq!(bar.close().value(), &close.parse().unwrap());
        assert_eq!(bar.ts_init(), bar.ts_event());
    }
    assert!(lines.next().is_none());
    let mut wrong = originals;
    wrong[0].bytes = include_bytes!(
        "../../../test-data/crypto-backtest/binance-2026-12-01/mark/official-zip.body"
    )
    .to_vec();
    wrong[0].sha256 = original_sha256(&wrong[0].bytes);
    assert!(source.read(&request, &wrong).is_err());
}
