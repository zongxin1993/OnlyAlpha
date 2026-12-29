use onlyalpha::{
    admission::AdmissionOperator,
    research_dataset::{DatasetError, DatasetInput, materialize_dataset, observe_dataset},
};
use onlyalpha_json::{Value, json, parse_record};

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod acquisition_reentry;
pub(super) mod fault;

const DAY: i64 = 1_796_083_200_000;
const NEXT_DAY: i64 = 1_796_169_600_000;
const SOURCE_START: i64 = DAY + (15 * 60 + 53) * 60_000;
const SOURCE_END: i64 = DAY + (16 * 60 + 5) * 60_000;
const OBSERVATIONS_START: i64 = 1_796_140_560_000_000_000;
const OBSERVATIONS_END: i64 = 1_796_141_160_000_000_000;

async fn register_type(api: &AdmissionOperator, type_id: &str) -> String {
    let id = super::unique_command().as_str().to_owned();
    api.dispatch(
        "register_data_source",
        &json!({"command_id":super::unique_command().as_str(),
        "integration_id":id,"type_id":type_id}),
    )
    .await
    .unwrap();
    id
}

async fn publish(api: &AdmissionOperator, id: &str, previous: &Value, timeout: u64) -> Value {
    let reference = parse_record(
        include_bytes!(
            "../../../test-data/crypto-backtest/usdm-official-day-sources-2026-12-01.json"
        ),
        16_384,
    )
    .unwrap();
    let pins = &reference["archives"]["spot"];
    let request = json!({"command_id":super::unique_command().as_str(),"integration_id":id,"expected_revision":previous,
        "configuration":{"schema_version":1,"environment":"GLOBAL","timeout_ns":timeout,"day_start_ms":DAY,
            "member_sha256":pins["csv_sha256"],"objects":{"archive":pins["zip_sha256"],
            "checksum":pins["checksum_sha256"],"exchange_info":"d22cf8352b6abc05c3eb74a503ad785732968e4dc372cff379ca6c85b77ccbb8"}}});
    let publication = api.dispatch("publish_data_source", &request).await.unwrap();
    assert_eq!(
        api.dispatch("publish_data_source", &request).await.unwrap(),
        publication
    );
    publication
}

fn request(id: &str, revision: &Value, start_ms: i64, end_ms: i64) -> Value {
    json!({"integration_id":id,"integration_revision_fingerprint":revision,"instrument_id":"BTCUSDT.BINANCE","minutes":1,
        "start_ms":start_ms,"end_ms":end_ms,"files":{"archive":"archive","checksum":"checksum","exchange_info":"exchange_info"}})
}

#[cfg(target_os = "linux")]
pub(super) fn minute_sources(perpetual: bool, grant: impl Fn(&Value)) -> (Value, Value, Value) {
    use std::{
        io::Write,
        path::Path,
        process::{Command, Stdio},
    };
    let binary = super::runtime_generation::binary("A");
    let id = super::unique_command().as_str().to_owned();
    let (kind, instrument) = if perpetual {
        ("binance.usdm.contract.archive", "BTCUSDT-PERP.BINANCE")
    } else {
        ("binance.spot.market_data", "BTCUSDT.BINANCE")
    };
    let mut prior = Value::Null;
    let mut first = Value::Null;
    let mut two_days = Value::Null;
    let mut full = Value::Null;
    let mut recorded = Vec::new();
    let roots = [
        "/previous/1",
        "/previous/2",
        "/previous/3",
        "/previous/4",
        "/sources",
    ];
    for (i, usdm_root) in roots.into_iter().enumerate() {
        let day = DAY + i as i64 * 86_400_000;
        let root = if perpetual { usdm_root } else { "/sources" };
        let installation =
            std::fs::read(Path::new(root).join(kind).join("installation.json")).unwrap();
        let policy = parse_record(&installation, 65536).unwrap();
        let cli = |op: &str, body: &Value| {
            let mut child = Command::new(&binary)
                .args(["market-source", op])
                .env("ONLYALPHA_SOURCE_INSTALLATIONS", root)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            child
                .stdin
                .take()
                .unwrap()
                .write_all(&onlyalpha_json::compact_bytes(body))
                .unwrap();
            let output = child.wait_with_output().unwrap();
            if !output.status.success() || !output.stderr.is_empty() {
                let code = parse_record(&output.stderr, 65536).unwrap_or(Value::Null);
                panic!("market-source {op} {}", code["code"]);
            }
            parse_record(&output.stdout, 1024 * 1024).unwrap()
        };
        let files = |config: &Value| {
            let mut paths = config["objects"].clone();
            if paths.get("exchange_info").is_some() {
                paths["exchange_info"] = json!("exchange_info");
            }
            paths
        };
        let config = &policy["configurations"][if perpetual { 0 } else { i }];
        assert_eq!(config["day_start_ms"], day);
        if perpetual && i != 0 {
            assert_eq!(policy["recorded_usdm_installations"], json!(recorded));
        }
        if i == 0 {
            cli(
                "register",
                &json!({"command_id":super::unique_command().as_str(),
                "integration_id":id,"type_id":kind}),
            );
        }
        let publication = cli(
            "publish",
            &json!({"command_id":super::unique_command().as_str(),
            "integration_id":id,"expected_revision":prior,"configuration":config}),
        );
        let revision = &publication["integration_revision_fingerprint"];
        assert_ne!(&prior, revision);
        if perpetual && root != "/sources" {
            recorded.push(super::sha256(&onlyalpha_json::compact_bytes(
                &publication["publication"]["installation"],
            )));
        }
        let item = json!({"integration_id":id,"integration_revision_fingerprint":revision,
            "instrument_id":instrument,"minutes":1,"start_ms":day,"end_ms":day+86_400_000,
            "files":files(config)});
        let mut batch = json!({"segments":[item]});
        if i != 0 {
            batch["base"] = full;
        }
        let imported = cli("import", &batch);
        let receipt = &imported["receipts"][0];
        assert_eq!(imported["receipts"].as_array().unwrap().len(), 1);
        assert_eq!(receipt["scope"]["start_ns"], day * 1_000_000);
        assert_eq!(receipt["scope"]["end_ns"], (day + 86_400_000) * 1_000_000);
        full = imported["source"].clone();
        assert_eq!(full["start_ns"], DAY * 1_000_000);
        assert_eq!(full["end_ns"], (day + 86_400_000) * 1_000_000);
        let mut one = full.clone();
        if i == 0 {
            assert_eq!(full["kind"], "RECORDED_REVISION");
            first = full.clone();
        } else {
            assert_eq!(full["kind"], "RECORDED_RANGE");
            let parts = one.as_object_mut().unwrap().remove("parts").unwrap();
            let parts = parts.as_array().unwrap();
            assert_eq!(parts.len(), i + 1);
            if i == 1 {
                assert_eq!(
                    parts[0]["market_data_revision_fingerprint"],
                    first["market_data_revision_fingerprint"]
                );
                two_days = full.clone();
            } else {
                assert_eq!(parts[..i], batch["base"]["parts"].as_array().unwrap()[..]);
            }
            assert_eq!(parts[i - 1]["end_ns"], parts[i]["start_ns"]);
            assert_ne!(
                parts[i - 1]["market_data_revision_fingerprint"],
                parts[i]["market_data_revision_fingerprint"]
            );
            one["kind"] = json!("RECORDED_REVISION");
            one.as_object_mut()
                .unwrap()
                .extend(parts[i].as_object().unwrap().clone());
        }
        assert_eq!(one["start_ns"], receipt["scope"]["start_ns"]);
        assert_eq!(one["end_ns"], receipt["scope"]["end_ns"]);
        assert_eq!(one["integration_id"], id);
        assert_eq!(one["integration_revision_fingerprint"], *revision);
        assert_eq!(
            one["market_data_revision_fingerprint"],
            receipt["revision_fingerprint"]
        );
        grant(&one);
        if perpetual {
            let mut paths = json!({});
            for role in ["MARK", "INDEX", "FUNDING"] {
                paths[role] = files(&policy["descriptor"]["references"]["configurations"][role]);
            }
            let sealed = cli("seal-references", &json!({"source":one,"files":paths}));
            assert_eq!(sealed["source"], one);
            for role in ["MARK", "INDEX", "FUNDING"] {
                assert_eq!(sealed["seals"][role]["evidence"]["role"], role);
                let mut reference = one.clone();
                reference["source_id"] = json!(format!(
                    "binance.usdm.{}.archive",
                    role.to_ascii_lowercase()
                ));
                grant(&reference);
            }
        }
        prior = revision.clone();
        super::report(format_args!(
            "minute_source {kind} day={day} revision={}",
            receipt["revision_fingerprint"]
        ));
    }
    (first, two_days, full)
}

pub(super) async fn import_research_sample() -> Value {
    import_window(SOURCE_START, SOURCE_END, None)
        .await
        .expect("正式来源采集失败")
}

async fn import_window(start_ms: i64, end_ms: i64, wrong: Option<&str>) -> Result<Value, Value> {
    crate::postgres_fixture::check_test_databases().expect("测试登录未隔离");
    let api = AdmissionOperator::from_env().unwrap();
    let id = register_type(&api, "binance.spot.market_data").await;
    let published = publish(&api, &id, &Value::Null, 1_000_000_000).await;
    let mut input = request(
        &id,
        &published["integration_revision_fingerprint"],
        start_ms,
        end_ms,
    );
    if wrong.is_some() {
        input["files"]["archive"] = "checksum".into();
    }
    let result = api.dispatch("import_frozen_bars", &input).await;
    api.close().await.unwrap();
    result
}

include!("../../issue/test_storage_research_dataset.rs");

fn sample_input(source: &Value) -> DatasetInput<'_> {
    DatasetInput {
        scope: &source["scope"],
        source_revision_fingerprint: source["revision_fingerprint"].as_str().unwrap(),
        observations_start_ns: OBSERVATIONS_START,
        observations_end_ns: OBSERVATIONS_END,
        warmup_rows: 2,
        forecast_bars: 1,
    }
}

async fn queries_and_observes_original_http_history() -> Value {
    crate::postgres_fixture::check_test_databases().expect("测试登录未隔离");
    let api = AdmissionOperator::from_env().unwrap();
    let id = register_type(&api, "binance.spot.history").await;
    let published = publish(&api, &id, &Value::Null, 2_000_000_000).await;
    let revision = &published["integration_revision_fingerprint"];
    let query = json!({"integration_id":id,"integration_revision_fingerprint":revision,"instrument_id":"BTCUSDT.BINANCE",
        "minutes":1,"start_ms":DAY,"end_ms":DAY+120_000});
    let mut wrong = query.clone();
    wrong["end_ms"] = json!(DAY + 180_000);
    assert_eq!(
        api.dispatch("query_history", &wrong).await.unwrap_err()["code"],
        "INVALID"
    );
    let history = api.dispatch("query_history", &query).await.unwrap();
    assert_eq!(history["bars"].as_array().unwrap().len(), 2);
    assert_eq!(history["bars"][0]["open"]["value"], "59612.77");
    assert_eq!(history["bars"][1]["close"]["value"], "59500.79");
    assert_eq!(
        history["fact_ids"],
        json!([
            "03dabc254a92ed0b746f5bc65db84963a2ff914d1e2d7ec5ecb92d533156d400",
            "ace8f8cd5c77153b6b35b09456baab99607f987b929ff371bde72002b9769dc8"
        ])
    );
    let mut day = request(&id, revision, DAY, NEXT_DAY);
    day["files"] = json!({"archive":"archive_archive","checksum":"archive_checksum","exchange_info":"archive_exchange_info"});
    let archive = api.dispatch("import_frozen_bars", &day).await.unwrap();
    api.close().await.unwrap();
    let observer = AdmissionOperator::from_env().unwrap();
    let recorded = observer
        .dispatch(
            "observe_history_acquisition",
            &json!({"request":query,"acquisition_id":history["acquisition_id"]}),
        )
        .await
        .unwrap();
    assert_eq!(recorded["bars"], history["bars"]);
    assert_eq!(recorded["fact_ids"], history["fact_ids"]);
    assert_eq!(recorded["source_revision"], history["revision_fingerprint"]);
    assert_eq!(
        recorded["integration"]["integration_revision_fingerprint"],
        *revision
    );
    let from_archive = observer
        .dispatch(
            "observe_frozen_acquisition",
            &json!({"request":day,"acquisition_id":archive["acquisition_id"]}),
        )
        .await
        .unwrap();
    assert_eq!(from_archive["integration"], recorded["integration"]);
    assert_eq!(from_archive["bars"].as_array().unwrap().len(), 1440);
    assert_eq!(
        &from_archive["bars"].as_array().unwrap()[..2],
        recorded["bars"].as_array().unwrap()
    );
    observer.close().await.unwrap();
    archive
}

pub(super) async fn seals_and_recovers_official_input() {
    let day = queries_and_observes_original_http_history().await;
    let whole_day = materialize_dataset(DatasetInput {
        scope: &day["scope"],
        source_revision_fingerprint: day["revision_fingerprint"].as_str().unwrap(),
        observations_start_ns: 1_796_083_260_000_000_000,
        observations_end_ns: 1_796_169_660_000_000_000,
        warmup_rows: 0,
        forecast_bars: 1,
    })
    .await
    .unwrap();
    assert_eq!(whole_day.bars().len(), 1440);
    assert!(
        whole_day
            .bars()
            .iter()
            .all(|bar| *bar.is_closed() && bar.ts_event() == bar.ts_init())
    );

    let source = import_research_sample().await;
    assert_eq!(source["scope"]["start_ns"], 1_796_140_380_000_000_000_i64);
    assert_eq!(source["scope"]["end_ns"], 1_796_141_100_000_000_000_i64);
    let sealed = materialize_dataset(sample_input(&source)).await.unwrap();
    let recovered = observe_dataset(sealed.materialization_id(), sample_input(&source))
        .await
        .unwrap();
    assert_eq!(sealed.manifest(), recovered.manifest());
    assert_eq!(sealed.lineage(), recovered.lineage());
    assert_eq!(
        sealed.snapshot_fingerprint(),
        recovered.snapshot_fingerprint()
    );
    assert_eq!(sealed.bars(), recovered.bars());
    assert_eq!(recovered.manifest()["schema_version"], 2);
    assert_eq!(recovered.manifest()["row_count"], 12);
    assert_eq!(
        recovered.manifest()["definition"]["time_range"]["start"],
        "2026-12-01T15:54:00+00:00"
    );
    assert_eq!(
        recovered.manifest()["definition"]["time_range"]["end"],
        "2026-12-01T16:06:00+00:00"
    );
    let binding = &recovered.lineage()["market_data_revision_bindings"][0];
    assert_eq!(binding["revision_id"], source["revision_id"]);
    assert_eq!(
        binding["revision_fingerprint"],
        source["revision_fingerprint"]
    );
    assert_eq!(recovered.eligible_labels(), 9);
    assert_eq!(
        recovered.label_end_exclusive_ns(),
        1_796_141_100_000_000_000
    );
    let values = recovered.bars();
    assert_eq!(values.len(), 12);
    assert_eq!(values[0].close().value().to_string(), "60893.84");
    assert_eq!(values[11].close().value().to_string(), "61089.78");
}

pub(super) async fn rejects_inexact_source_or_content() {
    crate::postgres_fixture::check_test_databases().expect("测试登录未隔离");
    if fault::observe_child().await {
        return;
    }
    let wrong_archive_hash = "0000000000000000000000000000000000000000000000000000000000000000";
    let error = import_window(DAY, NEXT_DAY, Some(wrong_archive_hash))
        .await
        .unwrap_err();
    assert_eq!(error["code"], "CONFLICT");

    let source = import_research_sample().await;
    let original = materialize_dataset(sample_input(&source)).await.unwrap();
    let mut wrong_window = sample_input(&source);
    wrong_window.warmup_rows = 1;
    assert!(matches!(
        materialize_dataset(wrong_window).await,
        Err(DatasetError::SourceMismatch)
    ));

    let mut wrong_scope = source["scope"].clone();
    wrong_scope["instrument_id"] = "ETHUSDT.BINANCE".into();
    let mut wrong_symbol = sample_input(&source);
    wrong_symbol.scope = &wrong_scope;
    assert!(matches!(
        materialize_dataset(wrong_symbol).await,
        Err(DatasetError::Invalid)
    ));

    let mut missing = sample_input(&source);
    missing.source_revision_fingerprint =
        "0000000000000000000000000000000000000000000000000000000000000000";
    assert!(matches!(
        observe_dataset(original.materialization_id(), missing).await,
        Err(DatasetError::Missing)
    ));

    let different_materialization =
        "dataset-materialization:ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff";
    assert!(matches!(
        observe_dataset(different_materialization, sample_input(&source)).await,
        Err(DatasetError::SourceMismatch)
    ));
    let reread = observe_dataset(original.materialization_id(), sample_input(&source))
        .await
        .unwrap();
    assert_eq!(reread.manifest(), original.manifest());

    fault::check(&source, &original).await;
    let untouched = observe_dataset(original.materialization_id(), sample_input(&source))
        .await
        .unwrap();
    assert_eq!(untouched.manifest(), original.manifest());
    assert_eq!(untouched.bars(), original.bars());
}
