//! Public Backend coverage for protected local input and the published market rule.
use super::{
    backtest_preparation::request,
    market_rule_fixture::{assert_official_day_bars, assert_rejected, assert_validated},
    research_dataset::fault::copy_tree,
    research_operator::Operator,
    unique_command,
};
use onlyalpha_json::{Value, compact_bytes, encode_record, json, parse_record};
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const LOCAL: &str = "local.market_data";
const DAY_MS: i64 = 1_796_083_200_000;
const MINUTE_MS: i64 = 60_000;
const MINUTE_NS: i64 = 60_000_000_000;
const FACTS_SHA: &str = "3ae25762de3691fe86392300adabdd3fc817a92c030adf87984e44992ac1ea5c";
// Canonical single-element array for the official 00:00 UTC record. The
// original 59612.77 open is representable at 2 digits and off a 0.05 tick.
const FIRST_MINUTE_SHA: &str = "2c1bdd28a624539276e020861b5d84349c1489806f1b262dc580a240bf5dbe0a";

struct LocalInstallation(PathBuf);

impl LocalInstallation {
    fn copy() -> Self {
        let original = PathBuf::from(env::var_os("ONLYALPHA_SOURCE_INSTALLATIONS").unwrap());
        let copy = Self(env::temp_dir().canonicalize().unwrap().join(format!(
            "onlyalpha-local-input-{}",
            unique_command().as_str()
        )));
        copy_tree(&original.join(LOCAL), &copy.0.join(LOCAL));
        assert_eq!(copy.0.read_dir().unwrap().count(), 1);
        copy
    }

    fn command(&self, binary: &Path) -> Command {
        let mut command = Command::new(binary);
        command.env("ONLYALPHA_SOURCE_INSTALLATIONS", &self.0);
        command
    }

    fn policy(&self) -> PathBuf {
        self.0.join(LOCAL).join("installation.json")
    }

    fn input(&self, name: &str) -> PathBuf {
        self.0.join(LOCAL).join("input").join(name)
    }
}

impl Drop for LocalInstallation {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn sha(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn configure_damage(
    root: &LocalInstallation,
    policy: &mut Value,
    configuration: &Value,
    label: &'static str,
    bytes: &[u8],
) -> (Value, &'static str) {
    let mut damaged = configuration.clone();
    damaged["objects"]["file"] = json!(sha(bytes));
    assert_ne!(damaged["objects"]["file"], configuration["objects"]["file"]);
    fs::OpenOptions::new()
        .mode(0o600)
        .create_new(true)
        .write(true)
        .open(root.input(label))
        .unwrap()
        .write_all(bytes)
        .unwrap();
    policy["configurations"]
        .as_array_mut()
        .unwrap()
        .push(damaged.clone());
    (damaged, label)
}

async fn publish_local(operator: &mut Operator, configuration: &Value) -> Value {
    let id = unique_command();
    operator
        .call(
            "register_data_source",
            &json!({"command_id":unique_command().as_str(),"integration_id":id.as_str(),"type_id":LOCAL}),
        )
        .await
        .unwrap();
    let publication = operator
        .call(
            "publish_data_source",
            &json!({"command_id":unique_command().as_str(),"integration_id":id.as_str(),
                "expected_revision":null,"configuration":configuration}),
        )
        .await
        .unwrap();
    assert_eq!(publication["publication"]["type_id"], LOCAL);
    assert_eq!(
        publication["publication"]["installation"]["configuration"],
        *configuration
    );
    let format = configuration["format"]
        .as_str()
        .unwrap()
        .to_ascii_lowercase();
    let files: Value = Value::Object(
        configuration["objects"]
            .as_object()
            .unwrap()
            .keys()
            .map(|role| (role.clone(), json!(format!("{format}-{role}"))))
            .collect(),
    );
    json!({"integration_id":id.as_str(),
        "integration_revision_fingerprint":publication["integration_revision_fingerprint"],
        "instrument_id":"BTCUSDT.BINANCE","minutes":1,
        "start_ms":DAY_MS,"end_ms":DAY_MS+1440*MINUTE_MS,"files":files})
}

async fn reject_import(operator: &mut Operator, label: &str, request: &Value, code: &str) {
    let error = operator
        .call("import_frozen_bars", request)
        .await
        .expect_err(label);
    assert_eq!(error["code"], code, "{label}");
}

async fn observe_import(
    mut command: Command,
    actor: &str,
    request: &Value,
    receipt: &Value,
) -> Value {
    // A full day's canonical Bars exceed the research operator's response frame.
    let body = encode_record(
        &json!({"request":request,"acquisition_id":receipt["acquisition_id"]}),
        16_384,
    )
    .unwrap();
    let actor = actor.to_owned();
    let result = tokio::task::spawn_blocking(move || {
        let mut child = command
            .args(["market-source", "observe-import"])
            .env("ONLYALPHA_OPERATOR_SUBJECT_ID", actor)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(&body).unwrap();
        child.wait_with_output().unwrap()
    })
    .await
    .unwrap();
    assert!(
        result.status.success(),
        "独立 CLI 读回原导入失败 {}",
        String::from_utf8_lossy(&result.stderr)
    );
    parse_record(result.stdout.trim_ascii_end(), 8 * 1024 * 1024).unwrap()
}

pub(super) async fn assert_local_ingress(binary: &Path, actor: &str) {
    let root = LocalInstallation::copy();
    let mut policy = parse_record(&fs::read(root.policy()).unwrap(), 65_536).unwrap();
    assert_eq!(policy["configuration_operator"], actor);
    assert_eq!(
        policy["descriptor"]["plugin_id"],
        "onlyalpha-data-source-local"
    );
    assert!(policy["descriptor"].get("history").is_none());
    let formats = ["CSV", "JSONL", "PARQUET"].map(|format| {
        policy["configurations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|configuration| configuration["format"] == format)
            .unwrap()
            .clone()
    });
    let csv = fs::read_to_string(root.input("csv-file")).unwrap();
    assert!(csv.lines().next().unwrap().ends_with(",\"fact_id\""));
    let missing_column = csv.replacen(",\"fact_id\"", "", 1);
    let wrong_unit = csv.replacen("\"1796083200000000\"", "\"1796083200000\"", 1);
    let parquet = fs::read(root.input("parquet-file")).unwrap();
    assert!(parquet.ends_with(b"PAR1"));
    let malformed = [
        configure_damage(
            &root,
            &mut policy,
            &formats[0],
            "missing-column",
            missing_column.as_bytes(),
        ),
        configure_damage(
            &root,
            &mut policy,
            &formats[0],
            "wrong-time-unit",
            wrong_unit.as_bytes(),
        ),
        configure_damage(
            &root,
            &mut policy,
            &formats[2],
            "truncated-parquet",
            &parquet[..parquet.len() - 8],
        ),
    ];
    // copy_tree 保留原安装文件的只读权限。只允许本例的私有副本注入反例。
    fs::set_permissions(root.policy(), fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(root.policy(), encode_record(&policy, 65_536).unwrap()).unwrap();

    let mut writer = Operator::spawn(&mut root.command(binary), actor);
    for (configuration, label) in malformed {
        let mut input = publish_local(&mut writer, &configuration).await;
        input["files"]["file"] = json!(label);
        reject_import(&mut writer, label, &input, "CONFLICT").await;
    }
    for configuration in &formats {
        let input = publish_local(&mut writer, configuration).await;
        if configuration["format"] == "CSV" {
            let mut wrong_symbol = input.clone();
            wrong_symbol["instrument_id"] = json!("ETHUSDT.BINANCE");
            reject_import(&mut writer, "错标的", &wrong_symbol, "CONFLICT").await;
            let mut wrong_period = input.clone();
            wrong_period["minutes"] = json!(5);
            reject_import(&mut writer, "错周期", &wrong_period, "CONFLICT").await;

            for (offset, (label, name, code)) in [
                ("错物理摘要", "parquet-file".to_owned(), "CONFLICT"),
                ("越界相对路径", "../installation.json".to_owned(), "CORRUPT"),
                (
                    "文件不存在",
                    "missing-input-file".to_owned(),
                    "MISSING_EVIDENCE",
                ),
                ("文件系统拒绝打开", "x".repeat(256), "UNAVAILABLE"),
            ]
            .into_iter()
            .enumerate()
            {
                let mut damaged = input.clone();
                damaged["end_ms"] = json!(DAY_MS + (offset as i64 + 1) * MINUTE_MS);
                damaged["files"]["file"] = json!(name);
                reject_import(&mut writer, label, &damaged, code).await;
            }
        }
        let receipt = writer.call("import_frozen_bars", &input).await.unwrap();
        assert!(receipt["seal_id"].is_string());
        writer.close().await;
        let observed = observe_import(root.command(binary), actor, &input, &receipt).await;
        assert_eq!(observed["acquisition_id"], receipt["acquisition_id"]);
        assert_eq!(observed["source_revision"], receipt["revision_fingerprint"]);
        assert_eq!(observed["seal"]["seal_id"], receipt["seal_id"]);
        assert_eq!(
            observed["integration"]["integration_revision_fingerprint"],
            input["integration_revision_fingerprint"]
        );
        assert_official_day_bars(&observed["bars"]);
        assert_eq!(observed["fact_ids"].as_array().unwrap().len(), 1440);
        assert_eq!(sha(&compact_bytes(&observed["fact_ids"])), FACTS_SHA);
        writer = Operator::spawn(&mut root.command(binary), actor);
    }
    writer.close().await;
}

pub(super) async fn assert_local_rule_validation(
    binary: &Path,
    actor: &str,
    selections: &[Value],
    release: &Value,
) {
    let root = LocalInstallation::copy();
    let mut reader = Operator::spawn(&mut root.command(binary), actor);
    assert_eq!(selections.len(), 3);
    for selection in selections {
        assert_eq!(selection["input"]["source"]["expected_type_id"], LOCAL);
        let result = reader
            .call("validate_backtest_input", selection)
            .await
            .unwrap();
        assert_eq!(result["bar_count"], 1440);
        assert_eq!(sha(&compact_bytes(&result["bar_fact_ids"])), FACTS_SHA);
        assert_validated(&result["rule_validation"], release);
    }
    reader.close().await;
}

fn observe_release(binary: &Path, actor: &str, fingerprint: &Value) -> Value {
    let result = Command::new(binary)
        .args([
            "runtime-generation",
            "observe-backtest-release",
            fingerprint.as_str().unwrap(),
        ])
        .env("ONLYALPHA_OPERATOR_SUBJECT_ID", actor)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    parse_record(result.stdout.trim_ascii_end(), 262_144).unwrap()
}

fn assert_period_mismatch(rule: &Value, bars: &Value, start_ns: i64, end_ns: i64) {
    use onlyalpha_wasm_host::market_history::{HistoricalMarketRules, PAGE_ROWS, Window};
    let root = PathBuf::from(env::var_os("ONLYALPHA_SEMANTIC_STORE_ROOT").unwrap())
        .join("runtime/backtest-rule-originals");
    let artifact = rule["artifact_sha256"].as_str().unwrap();
    let snapshot = rule["snapshot_sha256"].as_str().unwrap();
    let mut config = rule["configuration"].clone();
    config["period_minutes"] = json!(3);
    let bytes = compact_bytes(&config);
    let mut component = HistoricalMarketRules::load(
        &fs::read(root.join(format!("{artifact}.wasm"))).unwrap(),
        artifact,
        rule["plugin_id"].as_str().unwrap(),
        rule["plugin_version"].as_str().unwrap(),
        &bytes,
        &fs::read(root.join(format!("{snapshot}.snapshot.json"))).unwrap(),
    )
    .unwrap();
    let profile = component.profile();
    assert_eq!(profile.minutes, 3);
    assert_eq!(profile.instrument, "BTCUSDT.BINANCE");
    assert_eq!(profile.snapshot_sha256, snapshot);
    assert_eq!(profile.configuration_sha256, sha(&bytes));
    assert_eq!(rule["rule_version"], profile.rule_version);
    assert_eq!(rule["from_ns"], profile.from_ns);
    assert_eq!(rule["until_ns"], profile.until_ns);
    let window = Window {
        instrument: profile.instrument.clone(),
        minutes: 1,
        start_ns,
        end_ns,
    };
    assert_eq!(
        sha(&compact_bytes(bars)),
        "38bc9aabdb991f338809217b8b1eeaacf455ec7f5d1cb9e2cbb3df662f131f00"
    );
    let rows = bars.as_array().unwrap();
    assert_eq!(rows.len(), 12);
    for (index, page) in rows.chunks(PAGE_ROWS).enumerate() {
        let records: Vec<_> = page.iter().map(compact_bytes).collect();
        let violation = component
            .check_page(&window, (index * PAGE_ROWS) as u32, &records)
            .unwrap()
            .unwrap_err();
        assert_eq!(violation.code, "SPOT_HISTORY_INSTRUMENT_OR_PERIOD");
        assert_eq!(violation.row, None);
    }
}

pub(super) async fn assert_market_rule_negatives(
    binary: &Path,
    actor: &str,
    accepted_recorded_request: &Value,
    releases: &Value,
) {
    let input = &accepted_recorded_request["input"];
    assert_eq!(input["schema_version"], 3);
    let good = observe_release(binary, actor, &input["release_manifest_fingerprint"]);
    let coverage = observe_release(binary, actor, &releases["coverage"]);
    let price_tick = observe_release(binary, actor, &releases["price_tick"]);
    for release in [&good, &coverage, &price_tick] {
        assert_eq!(release["schema_version"], 3);
        assert_eq!(release["contract"], "ONLYALPHA_LOCAL_BACKTEST_RELEASE_V3");
    }
    assert_eq!(coverage["market_rule"]["period_minutes"], 1);
    assert!(
        coverage["market_rule"]["from_ns"].as_i64().unwrap()
            > input["source"]["start_ns"].as_i64().unwrap()
    );
    let good_rule = &good["market_rule"];
    let tick_rule = &price_tick["market_rule"];
    for field in [
        "artifact_sha256",
        "basis",
        "instrument",
        "period_minutes",
        "from_ns",
        "until_ns",
    ] {
        assert_eq!(
            tick_rule[field], good_rule[field],
            "价格网格正反例必须共用 {field}"
        );
    }
    assert_eq!(tick_rule["basis"], "FROZEN_SIMULATION");
    assert_ne!(tick_rule["snapshot_sha256"], good_rule["snapshot_sha256"]);

    let prepare = |source: &Value, release: &Value| {
        request(
            &input["origin"],
            source,
            input["expected_active_generation"].as_str().unwrap(),
            &release["release_manifest_fingerprint"],
        )
    };
    let mut subset = input["source"].clone();
    let day_ns = DAY_MS * 1_000_000;
    let start = day_ns + (15 * 60 + 53) * MINUTE_NS;
    let end = day_ns + (16 * 60 + 5) * MINUTE_NS;
    assert_ne!(start % (3 * MINUTE_NS), 0);
    subset["start_ns"] = json!(start);
    subset["end_ns"] = json!(end);
    let valid_subset = prepare(&subset, &good);
    let coverage_gap = prepare(&input["source"], &coverage);
    let mut first_minute = input["source"].clone();
    first_minute["end_ns"] = json!(day_ns + MINUTE_NS);
    let price_mismatch = prepare(&first_minute, &price_tick);
    let mut off_grid = subset;
    off_grid["start_ns"] = json!(start + MINUTE_NS / 2);
    off_grid["end_ns"] = json!(end + MINUTE_NS / 2);
    let off_grid = prepare(&off_grid, &good);
    let mut writer = Operator::open(binary, actor);
    let mut issued = Vec::new();
    for candidate in [&valid_subset, &coverage_gap, &price_mismatch] {
        issued.push(writer.call("prepare_backtest", candidate).await.unwrap());
    }
    assert_eq!(
        writer
            .call("prepare_backtest", &off_grid)
            .await
            .unwrap_err()["code"],
        "INVALID"
    );
    writer.close().await;

    let mut reader = Operator::open(binary, actor);
    let day = reader
        .call("validate_backtest_input", accepted_recorded_request)
        .await
        .unwrap();
    assert_validated(&day["rule_validation"], &good);
    let window = reader
        .call("validate_backtest_input", &valid_subset)
        .await
        .unwrap();
    assert_validated(&window["rule_validation"], &good);
    let source = &valid_subset["input"]["source"];
    let raw = reader
        .call("read_recorded_bars", &json!({"source":source}))
        .await
        .unwrap();
    assert_eq!(raw["source"], *source);
    assert_eq!(raw["evidence"]["acquisition_id"], day["acquisition_id"]);
    assert_eq!(
        raw["evidence"]["catalog"]["seal"]["seal_id"],
        day["seal_id"]
    );
    for field in [
        "acquisition_id",
        "seal_id",
        "segment_ids",
        "market_data_revision_fingerprint",
    ] {
        assert_eq!(window[field], day[field]);
    }
    assert_eq!(raw["bar_fact_ids"], window["bar_fact_ids"]);
    assert_eq!(
        window["bar_fact_ids"].as_array().unwrap().as_slice(),
        &day["bar_fact_ids"].as_array().unwrap()[953..965]
    );
    assert_period_mismatch(good_rule, &raw["bars"], start, end);
    // The original rule passed all 1440 rows. Bind the price-grid rejection to
    // its first fact, the same physical evidence, and the exact one-row digest
    // computed independently from the official original.
    let first_bar = json!({
        "acquisition_id":day["acquisition_id"],
        "market_data_revision_fingerprint":day["market_data_revision_fingerprint"],
        "seal_id":day["seal_id"],"segment_ids":day["segment_ids"],
        "bar_fact_ids":[day["bar_fact_ids"][0]],
        "rule_validation":{
            "instrument":day["rule_validation"]["instrument"],
            "period_minutes":1,"start_ns":day_ns,"end_ns":day_ns+MINUTE_NS,
            "bar_count":1,"bars_sha256":FIRST_MINUTE_SHA,
        },
    });
    for (candidate, receipt, release, baseline, violation) in [
        (
            &coverage_gap,
            &issued[1],
            &coverage,
            &day,
            json!({"code":"SPOT_HISTORY_RULE_COVERAGE","row_index":null}),
        ),
        (
            &price_mismatch,
            &issued[2],
            &price_tick,
            &first_bar,
            json!({"code":"SPOT_HISTORY_PRICE","row_index":0}),
        ),
    ] {
        let seen = reader
            .call("observe_backtest_preparation", candidate)
            .await
            .unwrap();
        assert_eq!(seen, json!({"state":"ACCEPTED","receipt":receipt}));
        let checked = reader
            .call("validate_backtest_input", candidate)
            .await
            .unwrap();
        for field in [
            "acquisition_id",
            "market_data_revision_fingerprint",
            "seal_id",
            "segment_ids",
            "bar_fact_ids",
        ] {
            assert_eq!(
                checked[field], baseline[field],
                "规则拒绝须使用原行情 {field}"
            );
        }
        assert_rejected(
            &checked["rule_validation"],
            release,
            &violation,
            &baseline["rule_validation"],
        );
        let future =
            json!({"command_id":candidate["input"]["backtest_command_id"],"kind":"BACKTEST"});
        let run = reader.call("observe_run", &future).await.unwrap();
        assert_eq!(run["state"], "NOT_ACCEPTED");
    }
    assert_eq!(
        reader
            .call("observe_backtest_preparation", &off_grid)
            .await
            .unwrap_err()["code"],
        "INVALID"
    );
    reader.close().await;
}
