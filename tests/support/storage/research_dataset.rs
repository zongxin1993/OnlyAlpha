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
            "checksum":pins["checksum_sha256"],"exchange_info":"b514f6abb3644700c13e7a7799a59ddc3e26f36a6b885359101db1310fcb2918"}}});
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
