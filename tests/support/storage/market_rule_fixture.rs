//! Independent expectations for the official BTCUSDT sample and the frozen simulation rules.
use onlyalpha_json::{Value, compact_bytes, json, parse_record};
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    process::{Command, Output},
};

const DAY_NS: i64 = 1_796_083_200_000_000_000;
const MINUTE_NS: i64 = 60_000_000_000;
const SUBWINDOW_START: i64 = DAY_NS + (15 * 60 + 53) * MINUTE_NS;
const SUBWINDOW_END: i64 = DAY_NS + (16 * 60 + 5) * MINUTE_NS;
const SNAPSHOT: &str = "d22cf8352b6abc05c3eb74a503ad785732968e4dc372cff379ca6c85b77ccbb8";

// Start with the ZIP/member pins in test-data/crypto-backtest/usdm-official-day-sources-2026-12-01.json.
// Read the verified CSV in order. Spot normalizes each decimal before constructing OnlyPrice
// or OnlyQuantity. Keep that spelling (e.g. 59514.8) and the separate instrument precision
// (2 for OHLC, 5 for volume, 7 for quote volume). Preserve LAST/RAW, trade count, UTC open
// and exclusive close. Hash compact, sorted-key OnlyBar JSON arrays without a trailing LF.
const DAY_BARS: &str = "fccbb573203804fda37740d0a593fdac5dd12de8eec2dbe52292a9da6164370b";
const SUBWINDOW_BARS: &str = "38bc9aabdb991f338809217b8b1eeaacf455ec7f5d1cb9e2cbb3df662f131f00";
const FIRST_TWO_BARS: &str = "dd22a1d7ffbeee72de2df3433dc8ee71ba92c0c3c1a5c18ebd4c87e2f90fa27c";

/// 只选择已有官方原件中有独立摘要的 12 根，保留原修订及授权。
pub(super) fn select_subwindow(source: &mut Value) {
    assert_eq!(source["kind"], "RECORDED_REVISION");
    assert_eq!(source["start_ns"], DAY_NS);
    assert_eq!(source["end_ns"], DAY_NS + 1440 * MINUTE_NS);
    source["start_ns"] = json!(SUBWINDOW_START);
    source["end_ns"] = json!(SUBWINDOW_END);
}

fn digest(value: &Value) -> String {
    sha256(&compact_bytes(value))
}

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn check_self_digest(record: &Value, field: &str) {
    let mut unsigned = record.clone();
    let expected = unsigned.as_object_mut().unwrap().remove(field).unwrap();
    assert_eq!(expected, digest(&unsigned));
}

pub(super) fn assert_official_day_bars(bars: &Value) {
    assert_eq!(bars.as_array().unwrap().len(), 1440);
    assert_eq!(digest(bars), DAY_BARS);
}

pub(super) fn assert_rejected(
    validation: &Value,
    release: &Value,
    violation: &Value,
    expected: &Value,
) {
    check_self_digest(release, "release_manifest_fingerprint");
    check_self_digest(validation, "validation_fingerprint");
    assert_eq!(validation["status"], "REJECTED");
    assert_eq!(&validation["violation"], violation);
    assert_eq!(
        validation["release_manifest_fingerprint"],
        release["release_manifest_fingerprint"]
    );
    assert_eq!(validation["rule_binding"], release["market_rule"]);
    for field in [
        "instrument",
        "period_minutes",
        "start_ns",
        "end_ns",
        "bar_count",
        "bars_sha256",
    ] {
        assert_eq!(
            validation[field], expected[field],
            "规则拒绝须保留输入证明 {field}"
        );
    }
}

pub(super) fn assert_validated(validation: &Value, release: &Value) {
    assert_execution_market(release);
    assert_bar_validation(validation, release);
}

pub(super) fn assert_execution_market(release: &Value) {
    assert_eq!(release["schema_version"], 3);
    assert_eq!(release["contract"], "ONLYALPHA_LOCAL_BACKTEST_RELEASE_V3");
    check_self_digest(release, "release_manifest_fingerprint");
    let history = &release["market_rule"];
    let market = &release["execution_market"];
    let installation = &market["installation"];
    assert_eq!(release["execution_market_sha256"], digest(market));
    assert_eq!(release["simulation_sha256"], digest(&release["simulation"]));
    assert_eq!(
        release["simulation"],
        json!({
            "basis":"FROZEN_SIMULATION","reference_policy":"MODEL_NEXT_OPEN",
            "initial_cash":"10000","currency":"USDT","positions":[],
            "buy_multiplier":"1.0002","sell_multiplier":"0.9998",
            "fee_rate":"0.001","fee_currency":"USDT"
        })
    );
    assert_eq!(installation["plugin_id"], "onlyalpha-market-crypto");
    assert_eq!(installation["plugin_version"], "0.11.1");
    assert_eq!(market["artifact_size"], 2_281_310);
    assert_eq!(
        installation["artifact_sha256"],
        "cfedbbd9c01408d280376dd6710595ffcdb985eb8d9481422d7d51b444fec42b"
    );
    assert_eq!(history["artifact_size"], 1_194_451);
    assert_eq!(
        history["artifact_sha256"],
        "f09da04f1ee19902c2cc146f48e5a9982c6477d50a9aff5ef88ef2144ee93249"
    );
    assert_eq!(installation["plugin_id"], history["plugin_id"]);
    assert_eq!(installation["plugin_version"], history["plugin_version"]);
    assert_eq!(installation["implementation"], "rust-component");
    assert_eq!(
        installation["world"],
        "onlyalpha:provider/market-provider@1.0.0"
    );
    assert_eq!(
        installation["products"],
        json!([
            "CRYPTO_SPOT",
            "CRYPTO_USDM",
            "BINANCE_SPOT_EXPERIMENTAL_NEXT_OPEN"
        ])
    );
    assert_eq!(
        installation["selected_product"],
        "BINANCE_SPOT_EXPERIMENTAL_NEXT_OPEN"
    );
    assert_eq!(
        installation["host_runtime_version"],
        "onlyalpha-wasm-host/3.0.0"
    );
    assert_eq!(installation["component_handles"], 16);
    assert_eq!(
        installation["budget"],
        json!({
            "max_memory_bytes":16777216,"max_table_elements":10000,"max_instances":16,
            "max_tables":16,"max_memories":4,"max_fuel_per_call":50000000,
            "max_certification_fuel":50000000,"max_artifact_bytes":16777216,
            "max_host_lift_bytes":16777216,"max_snapshot_bytes":262144,"max_output_items":100000
        })
    );
    assert_ne!(installation["artifact_sha256"], history["artifact_sha256"]);
    let root = std::path::PathBuf::from(std::env::var_os("ONLYALPHA_SEMANTIC_STORE_ROOT").unwrap())
        .join("runtime/backtest-rule-originals");
    for (descriptor, size) in [
        (history, &history["artifact_size"]),
        (installation, &market["artifact_size"]),
    ] {
        let sha = descriptor["artifact_sha256"].as_str().unwrap();
        let bytes = std::fs::read(root.join(format!("{sha}.wasm"))).unwrap();
        assert!((1..=16 * 1024 * 1024).contains(&bytes.len()));
        assert_eq!(size.as_u64(), Some(bytes.len() as u64));
        assert_eq!(sha, sha256(&bytes));
    }
    for key in ["snapshot_sha256", "period_minutes", "from_ns", "until_ns"] {
        assert_eq!(market[key], history[key]);
    }
    let sha = history["snapshot_sha256"].as_str().unwrap();
    assert_eq!(sha, SNAPSHOT);
    let bytes = std::fs::read(root.join(format!("{sha}.snapshot.json"))).unwrap();
    assert_eq!(bytes.len(), 5_428);
    assert_eq!(sha, sha256(&bytes));
    let document = parse_record(&bytes, 128 * 1024).unwrap();
    assert_eq!(document["symbols"].as_array().unwrap().len(), 1);
    assert_eq!(document["serverTime"], 1_798_166_718_887_i64);
    assert_eq!(market["captured_at_ns"], 1_798_166_718_887_000_000_i64);
    assert_eq!(
        market["symbol_sha256"],
        "f0c29a4e317fe5ad719f8d445bd6df37966f7a63a456ae7d096543a9e1f619db"
    );
    assert_eq!(
        market["rules_fingerprint"],
        "1a0b9e917b0f71d46a9f385a8d551a9b785561c2ddb612deec2d8b7b8d4512d0"
    );
    let symbol = &document["symbols"][0];
    assert_eq!(market["symbol_sha256"], digest(symbol));
    assert_eq!(
        market["captured_at_ns"],
        history["configuration"]["captured_at_ns"]
    );
    assert_eq!(market["source_ref"], format!("exchangeInfo#{sha}"));
    assert_eq!(
        market["rules_fingerprint"],
        digest(&json!({
            "schema_version":1,"kind":"BINANCE_SPOT_RULE_SNAPSHOT",
            "captured_at":{"schema_version":1,"unix_nanos":market["captured_at_ns"]},
            "source_ref":market["source_ref"],"source_digest":market["symbol_sha256"],"raw_symbol":symbol
        }))
    );
    let instrument = &market["instrument"];
    assert_eq!(instrument["raw_symbol"]["value"], "BTCUSDT");
    assert_eq!(instrument["base_currency"]["code"], "BTC");
    assert_eq!(instrument["quote_currency"]["code"], "USDT");
    assert_eq!(
        instrument["settlement_currency"],
        instrument["quote_currency"]
    );
    assert_eq!(instrument["price_precision"], 2);
    assert_eq!(instrument["quantity_precision"], 5);
    assert_eq!(market["calendar"]["calendar_id"]["value"], "CRYPTO_UTC");
    assert_eq!(market["calendar"]["timezone"]["name"], "UTC");
}

fn assert_bar_validation(validation: &Value, release: &Value) {
    check_self_digest(release, "release_manifest_fingerprint");
    check_self_digest(validation, "validation_fingerprint");
    assert_eq!(validation["schema_version"], 1);
    assert_eq!(validation["status"], "PASSED");
    assert!(validation.get("violation").unwrap().is_null());
    assert_eq!(
        validation["release_manifest_fingerprint"],
        release["release_manifest_fingerprint"]
    );
    let binding = &release["market_rule"];
    assert_eq!(&validation["rule_binding"], binding);
    assert_eq!(binding["plugin_id"], "onlyalpha-market-crypto");
    assert_eq!(binding["plugin_version"], "0.11.1");
    assert_eq!(
        binding["world"],
        "onlyalpha:provider/market-history-provider@1.0.0"
    );
    assert_eq!(binding["snapshot_sha256"], SNAPSHOT);
    assert_eq!(
        binding["configuration_sha256"],
        digest(&binding["configuration"])
    );
    assert_eq!(
        binding["configuration"]["rule_version"],
        binding["rule_version"]
    );
    assert_eq!(binding["basis"], "FROZEN_SIMULATION");
    assert_eq!(binding["market"], "CRYPTO_SPOT");
    assert_eq!(binding["instrument"], "BTCUSDT.BINANCE");
    assert_eq!(binding["period_minutes"], 1);
    assert_eq!(validation["instrument"], binding["instrument"]);
    assert_eq!(validation["period_minutes"], binding["period_minutes"]);

    let start = validation["start_ns"].as_i64().unwrap();
    let end = validation["end_ns"].as_i64().unwrap();
    assert!(binding["from_ns"].as_i64().unwrap() <= start);
    assert!(binding["until_ns"].as_i64().unwrap() >= end);
    let expected = if start == DAY_NS && end == DAY_NS + 1440 * MINUTE_NS {
        (1440, DAY_BARS)
    } else if start == DAY_NS && end == DAY_NS + 2 * MINUTE_NS {
        (2, FIRST_TWO_BARS)
    } else {
        assert_eq!(start, SUBWINDOW_START);
        assert_eq!(end, SUBWINDOW_END);
        (12, SUBWINDOW_BARS)
    };
    assert_eq!(validation["bar_count"], expected.0);
    assert_eq!(validation["bars_sha256"], expected.1);
}

struct IsolatedRoot(PathBuf);

impl Drop for IsolatedRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn copy_runtime(original: &Path) -> IsolatedRoot {
    let root = env::temp_dir().canonicalize().unwrap().join(format!(
        "onlyalpha-backtest-rule-{}",
        super::unique_command().as_str()
    ));
    fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
    let copy = IsolatedRoot(root);
    super::research_dataset::fault::copy_tree(&original.join("runtime"), &copy.0.join("runtime"));
    copy
}

/// The original files stay in the paired test store. Only the independently
/// opened test view loses or swaps rule originals. PostgreSQL and ClickHouse
/// still serve the same receipts and sealed rows.
pub(super) async fn assert_original_rule_recovery(
    binary: &std::path::Path,
    actor: &str,
    a_request: &Value,
    b_request: &Value,
    a_receipt: &Value,
    a_release: &Value,
    b_release: &Value,
    other_generation: &Value,
    price_tick: &Value,
    collection_eligible_segment: &Value,
) {
    use super::{research_dataset::fault::copy_tree, research_operator::Operator, unique_command};
    let original = PathBuf::from(env::var_os("ONLYALPHA_SEMANTIC_STORE_ROOT").unwrap());
    let copy = copy_runtime(&original);
    let wal = copy.0.join("market-data/wal");
    copy_tree(&original.join("market-data/wal"), &wal);
    let installations = copy.0.join("offline-installations");
    fs::DirBuilder::new()
        .mode(0o500)
        .create(&installations)
        .unwrap();
    let open = || {
        let mut process = Command::new(binary);
        process
            .env("ONLYALPHA_SEMANTIC_STORE_ROOT", &copy.0)
            .env("ONLYALPHA_SOURCE_INSTALLATIONS", &installations);
        Operator::spawn(&mut process, actor)
    };
    // Challenge the content address and the semantic binding independently.
    let originals = copy.0.join("runtime/backtest-rule-originals");
    let artifact = |descriptor: &Value| {
        originals.join(format!(
            "{}.wasm",
            descriptor["artifact_sha256"].as_str().unwrap()
        ))
    };
    let execution = artifact(&a_release["execution_market"]["installation"]);
    let preserved = copy.0.join("retained-execution");
    fs::rename(&execution, &preserved).unwrap();
    for failure in ["MISSING_EVIDENCE", "CORRUPT"] {
        if failure == "CORRUPT" {
            fs::copy(artifact(&b_release["market_rule"]), &execution).unwrap();
        }
        let mut operator = open();
        assert_eq!(
            operator
                .call("validate_backtest_input", a_request)
                .await
                .unwrap_err()["code"],
            failure
        );
        assert_eq!(
            operator
                .call("observe_backtest_preparation", a_request)
                .await
                .unwrap()["receipt"],
            *a_receipt
        );
        operator.close().await;
    }
    fs::rename(preserved, &execution).unwrap();
    let alternate = super::runtime_generation::deployment(
        binary,
        &[
            "runtime-generation",
            "observe-backtest-release",
            price_tick.as_str().unwrap(),
        ],
    )
    .unwrap();
    assert_eq!(alternate["release_manifest_fingerprint"], *price_tick);
    assert_eq!(alternate["schema_version"], 3);
    assert_eq!(
        alternate["semantic_store_id"],
        a_release["semantic_store_id"]
    );
    assert_ne!(
        alternate["market_rule"]["snapshot_sha256"],
        a_release["market_rule"]["snapshot_sha256"]
    );
    let snapshot = |release: &Value| {
        originals.join(format!(
            "{}.snapshot.json",
            release["market_rule"]["snapshot_sha256"].as_str().unwrap()
        ))
    };
    let primary = snapshot(a_release);
    let retained_snapshot = copy.0.join("retained-snapshot");
    fs::rename(&primary, &retained_snapshot).unwrap();
    fs::copy(snapshot(&alternate), &primary).unwrap();
    let mut substituted = open();
    assert_eq!(
        substituted
            .call("validate_backtest_input", a_request)
            .await
            .unwrap_err()["code"],
        "CORRUPT"
    );
    assert_eq!(
        substituted
            .call("observe_backtest_preparation", a_request)
            .await
            .unwrap()["receipt"],
        *a_receipt
    );
    substituted.close().await;
    fs::rename(retained_snapshot, &primary).unwrap();
    let (mut client, connection) = super::isolated_config()
        .connect(tokio_postgres::NoTls)
        .await
        .unwrap();
    let driver = tokio::spawn(connection);
    let before = authority_counts(&mut client).await;
    let mut unissued = super::runtime_generation::deployment(
        binary,
        &[
            "runtime-generation",
            "observe-backtest-release",
            other_generation.as_str().unwrap(),
        ],
    )
    .unwrap();
    assert_eq!(unissued["market_rule"], a_release["market_rule"]);
    assert_ne!(
        unissued["runtime_generation_fingerprint"],
        b_release["runtime_generation_fingerprint"]
    );
    for key in [
        "market_rule",
        "execution_market",
        "execution_market_sha256",
        "simulation",
        "simulation_sha256",
    ] {
        unissued[key] = b_release[key].clone();
    }
    assert_resealed_foreign_release_denied(binary, actor, &copy.0, a_release, unissued);
    assert_eq!(authority_counts(&mut client).await, before);
    drop(client);
    driver.await.unwrap().unwrap();
    let config = |release: &Value| {
        let sha = release["market_rule"]["configuration_sha256"]
            .as_str()
            .unwrap();
        assert_eq!(digest(&release["market_rule"]["configuration"]), sha);
        copy.0
            .join("runtime/backtest-rule-originals")
            .join(format!("{sha}.config.json"))
    };
    let a = config(a_release);
    let b = config(b_release);
    assert_ne!(a, b);
    let retained = copy.0.join("retained-a");
    fs::rename(&a, &retained).unwrap();
    let mut recovered = open();
    assert_eq!(
        recovered
            .call("validate_backtest_input", a_request)
            .await
            .unwrap_err()["code"],
        "MISSING_EVIDENCE"
    );
    let observation = recovered
        .call("observe_backtest_preparation", a_request)
        .await
        .unwrap();
    assert_eq!(observation["state"], "ACCEPTED");
    assert_eq!(&observation["receipt"], a_receipt);
    let proof = recovered
        .call("validate_backtest_input", b_request)
        .await
        .unwrap();
    assert_validated(&proof["rule_validation"], b_release);
    recovered.close().await;

    fs::copy(&b, &a).unwrap();
    let mut crossed = open();
    assert_eq!(
        crossed
            .call("validate_backtest_input", a_request)
            .await
            .unwrap_err()["code"],
        "CORRUPT"
    );
    crossed.close().await;
    fs::rename(retained, &a).unwrap();
    let mut restored = open();
    let proof = restored
        .call("validate_backtest_input", a_request)
        .await
        .unwrap();
    assert_validated(&proof["rule_validation"], a_release);
    restored.close().await;

    // This read view keeps all other sealed WALs. The actual paired store retains R1 as well.
    let ids = proof["segment_ids"].as_array().unwrap();
    assert_eq!(ids.len(), 1);
    assert_eq!(&ids[0], collection_eligible_segment);
    let segment = ids[0].as_str().unwrap();
    assert!(!segment.contains('/') && !segment.is_empty());
    let sealed = wal.join(format!("{segment}.sealed.wal"));
    assert!(wal.join(format!("{segment}.submitted.json")).is_file());
    assert!(wal.join(format!("{segment}.segment.json")).is_file());
    fs::remove_file(&sealed).unwrap();
    assert!(!sealed.try_exists().unwrap());
    let mut next = a_request.clone();
    assert_eq!(next["input"]["schema_version"], 3);
    next["preparation_command_id"] = unique_command().as_str().into();
    next["input"]["backtest_command_id"] = unique_command().as_str().into();
    let mut fresh = open();
    let receipt = fresh.call("prepare_backtest", &next).await.unwrap();
    let read = fresh.call("validate_backtest_input", &next).await.unwrap();
    assert_eq!(read["segment_ids"], proof["segment_ids"]);
    assert_eq!(
        read["market_data_revision_fingerprint"],
        proof["market_data_revision_fingerprint"]
    );
    assert_eq!(read["bar_fact_ids"], proof["bar_fact_ids"]);
    assert_validated(&read["rule_validation"], a_release);
    fresh.close().await;
    let mut independent = open();
    let seen = independent
        .call("observe_backtest_preparation", &next)
        .await
        .unwrap();
    assert_eq!(seen["state"], "ACCEPTED");
    assert_eq!(seen["receipt"], receipt);
    assert!(!sealed.try_exists().unwrap());
    independent.close().await;
}

async fn authority_counts(client: &mut tokio_postgres::Client) -> Vec<i64> {
    let tx = client
        .build_transaction()
        .isolation_level(tokio_postgres::IsolationLevel::RepeatableRead)
        .read_only(true)
        .start()
        .await
        .unwrap();
    let mut counts: Vec<i64> = tx
        .query_one(
            "SELECT ARRAY[(SELECT count(*) FROM public.backtest_release_issuance),
                      (SELECT count(*) FROM public.research_preparation),
                      (SELECT count(*) FROM public.backtest_run),
                      (SELECT count(*) FROM public.backtest_run_attempt),
                      (SELECT count(*) FROM public.market_reference_seal),
                      (SELECT count(*) FROM public.backtest_source_authorization)]",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    // 节点登录不继承发布读取权。在同一只读快照中按原授权切换角色。
    tx.batch_execute("SET LOCAL ROLE onlyalpha_job_reader")
        .await
        .unwrap();
    let published: Vec<i64> = tx
        .query_one(
            "SELECT ARRAY[(SELECT count(*) FROM public.job_frozen_binding),
                      (SELECT count(*) FROM public.job_result_member),
                      (SELECT count(*) FROM public.job_publication)]",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    tx.rollback().await.unwrap();
    counts.extend(published);
    counts
}

fn observe_release(binary: &Path, actor: &str, root: &Path, fingerprint: &str) -> Output {
    Command::new(binary)
        .env("ONLYALPHA_SEMANTIC_STORE_ROOT", root)
        .env("ONLYALPHA_OPERATOR_SUBJECT_ID", actor)
        .args([
            "runtime-generation",
            "observe-backtest-release",
            fingerprint,
        ])
        .output()
        .unwrap()
}

fn assert_resealed_denied(
    binary: &Path,
    actor: &str,
    root: &Path,
    mut candidate: Value,
    expected: &str,
) {
    use std::{fs::OpenOptions, io::Write, os::unix::fs::OpenOptionsExt};
    let key = "release_manifest_fingerprint";
    candidate.as_object_mut().unwrap().remove(key).unwrap();
    let fingerprint = digest(&candidate);
    candidate[key] = json!(fingerprint);
    check_self_digest(&candidate, key);
    let path = root
        .join("runtime/backtest-release-manifests")
        .join(format!("{fingerprint}.json"));
    let mut bytes = compact_bytes(&candidate);
    bytes.push(b'\n');
    OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o400)
        .open(path)
        .unwrap()
        .write_all(&bytes)
        .unwrap();
    let output = observe_release(binary, actor, root, &fingerprint);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert_eq!(output.stderr.trim_ascii_end(), expected.as_bytes());
}

/// 保留原市场声明、执行契约和映像身份，换入另一市场成套的规则、模型及模拟参数。
/// 连同清单内的探针摘要一起重算，真实安装记录中的探针仍由原 Generation 持有。
fn crossed_minute_release(original: &Value, other: &Value) -> Value {
    let mut candidate = original.clone();
    for (field, pin) in [
        ("market_rule", "rule_binding_sha256"),
        ("execution_market", "execution_market_sha256"),
        ("model", "model_sha256"),
        ("simulation", "simulation_sha256"),
    ] {
        candidate[field] = other[field].clone();
        let hash = digest(&candidate[field]);
        if field != "market_rule" {
            assert_eq!(other[pin], hash);
            candidate[pin] = json!(hash);
        }
        if field != "simulation" {
            assert_eq!(other["probe"][pin], hash);
            candidate["probe"][pin] = json!(hash);
        }
    }
    assert_ne!(candidate["model"]["market"], candidate["market"]);
    assert_ne!(candidate["market_rule"]["market"], candidate["market"]);
    candidate
}

/// A 已签发两个市场，跨市场替换必须在查签发记录前被拒绝。B 只签发了下一开盘，
/// 用 B 的真实安装凭证和同市场探针重封后应在核对 PostgreSQL 签发记录时被拒绝。
pub(super) async fn assert_minute_release_boundaries(
    client: &mut tokio_postgres::Client,
    slot: &str,
    binary: &Path,
    actor: &str,
    installed: &Value,
    fixture: &Value,
) {
    let original = PathBuf::from(env::var_os("ONLYALPHA_SEMANTIC_STORE_ROOT").unwrap());
    let copy = copy_runtime(&original);
    let before = authority_counts(client).await;
    let privileges = client
        .query_one(
            "SELECT has_table_privilege('public.backtest_release_issuance','INSERT')",
            &[],
        )
        .await
        .unwrap();
    assert!(!privileges.get::<_, bool>(0), "需要低权限业务连接");
    let issued = |key: &str| {
        let pin = fixture[key].as_str().unwrap();
        let output = observe_release(binary, actor, &copy.0, pin);
        assert!(output.status.success(), "{key} 的已签发清单不可读");
        let record = parse_record(output.stdout.trim_ascii_end(), 1 << 20).unwrap();
        assert_eq!(record["release_manifest_fingerprint"], pin);
        check_self_digest(&record, "release_manifest_fingerprint");
        record
    };
    let generation = installed["runtime_generation_fingerprint"]
        .as_str()
        .unwrap();
    let probe = |release: &Value| {
        let row = installed["tested_core"]["probe"]["executions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["capability"]["contract"] == release["execution_contract"])
            .unwrap();
        assert_eq!(row["evidence"]["profile"], release["profile"]);
        assert_eq!(row["evidence"]["market"], release["market"]);
        &row["evidence"]
    };
    let spot = issued("release_minute_spot");
    let usdm = issued("release_minute_usdm");
    assert_eq!(spot["profile"], "BTC_SPOT_MINUTE_BACKTEST_V1");
    assert_eq!(spot["market"], "BINANCE_SPOT");
    assert_eq!(usdm["profile"], "BTC_USDM_MINUTE_BACKTEST_V1");
    assert_eq!(usdm["market"], "BINANCE_USDM");
    assert_eq!(
        usdm["execution_contract"],
        "onlyalpha.backtest.minute-usdm-execution/2"
    );
    assert_eq!(
        usdm["market_rule"]["rule_version"],
        "ONLYALPHA_BINANCE_USDM_OFFICIAL_MINUTE_MODEL_V2"
    );
    for part in ["model", "simulation"] {
        assert_eq!(
            usdm[part]["venue_config"]["matching"]["type"],
            "NEXT_BAR_LINEAR_PERPETUAL_CROSS_V1"
        );
        assert_eq!(
            usdm[part]["forced_reductions"],
            json!({"schema_version":1,"model":"ONLYALPHA_CROSS_MARK_V1","adl_events":[]})
        );
        assert!(spot[part].get("forced_reductions").is_none());
    }
    if slot == "A" {
        for release in [&spot, &usdm] {
            assert_eq!(release["schema_version"], 4);
            assert_eq!(release["contract"], "ONLYALPHA_LOCAL_BACKTEST_RELEASE_V4");
            assert_eq!(release["runtime_generation_fingerprint"], generation);
            assert_eq!(
                release["artifact_sha256"],
                installed["loaded_image"]["artifact_sha256"]
            );
            assert_eq!(&release["probe"], probe(release));
            assert_eq!(release["model"]["market"], release["market"]);
            assert_eq!(release["market_rule"]["market"], release["market"]);
        }
        for (original, other) in [(&spot, &usdm), (&usdm, &spot)] {
            assert_resealed_denied(
                binary,
                actor,
                &copy.0,
                crossed_minute_release(original, other),
                "BACKTEST_MARKET_RULE_INSTALLATION_INVALID",
            );
            assert_eq!(authority_counts(client).await, before);
        }
        return;
    }
    assert_eq!(slot, "B");
    let b = issued("release_generation_b");
    assert_eq!(b["profile"], "BTC_SPOT_NEXT_OPEN_BACKTEST_V1");
    assert_eq!(b["runtime_generation_fingerprint"], generation);
    assert_eq!(
        b["artifact_sha256"],
        installed["loaded_image"]["artifact_sha256"]
    );
    for mut candidate in [spot, usdm] {
        let profile = candidate["profile"].as_str().unwrap();
        assert_ne!(candidate["runtime_generation_fingerprint"], generation);
        let row = client
            .query_one(
                "SELECT NOT EXISTS (SELECT FROM public.backtest_release_issuance
                                WHERE generation_fingerprint=$1 AND profile=$2)",
                &[&generation, &profile],
            )
            .await
            .unwrap();
        assert!(row.get::<_, bool>(0), "需要未签发的 B 分钟清单");
        for field in [
            "artifact_manifest_fingerprint",
            "artifact_sha256",
            "artifact_size",
            "target",
            "version",
            "runtime_generation_fingerprint",
            "installed_proof_fingerprint",
            "validation_evidence_fingerprint",
        ] {
            candidate[field] = b[field].clone();
        }
        candidate["probe"] = probe(&candidate).clone();
        assert_resealed_denied(
            binary,
            actor,
            &copy.0,
            candidate,
            "RESEARCH_RUNTIME_ORIGINAL_MISSING",
        );
        assert_eq!(authority_counts(client).await, before);
    }
}

fn assert_resealed_foreign_release_denied(
    binary: &std::path::Path,
    actor: &str,
    root: &std::path::Path,
    original: &Value,
    unissued: Value,
) {
    let mut changed = original.clone();
    changed["execution_market"]["captured_at_ns"] = json!(
        original["execution_market"]["captured_at_ns"]
            .as_i64()
            .unwrap()
            + 1000
    );
    let mut budget = original.clone();
    budget["execution_market"]["installation"]["budget"]["max_tables"] = json!(15);
    let mut instrument = original.clone();
    instrument["execution_market"]["instrument"]["quantity_precision"] = json!(4);
    let mut candidates = vec![changed, budget, instrument];
    for candidate in &mut candidates {
        candidate["execution_market_sha256"] = json!(digest(&candidate["execution_market"]));
    }
    let mut retired = original.clone();
    for field in [
        "execution_market",
        "execution_market_sha256",
        "simulation",
        "simulation_sha256",
    ] {
        retired.as_object_mut().unwrap().remove(field).unwrap();
        let mut incomplete = original.clone();
        incomplete.as_object_mut().unwrap().remove(field).unwrap();
        candidates.push(incomplete);
    }
    retired["market_rule"]
        .as_object_mut()
        .unwrap()
        .remove("artifact_size")
        .unwrap();
    retired["schema_version"] = json!(2);
    retired["contract"] = json!("ONLYALPHA_LOCAL_BACKTEST_RELEASE_V2");
    candidates.push(retired.clone());
    retired
        .as_object_mut()
        .unwrap()
        .remove("market_rule")
        .unwrap();
    retired["schema_version"] = json!(1);
    retired["contract"] = json!("ONLYALPHA_LOCAL_BACKTEST_RELEASE_V1");
    candidates.push(retired);
    let mut missing = original.clone();
    missing
        .as_object_mut()
        .unwrap()
        .remove("market_rule")
        .unwrap();
    candidates.push(missing);
    let corrupt = candidates
        .into_iter()
        .map(|value| (value, "RESEARCH_RUNTIME_HISTORY_CORRUPT"));
    for (candidate, expected) in corrupt.chain([(unissued, "RESEARCH_RUNTIME_ORIGINAL_MISSING")]) {
        assert_resealed_denied(binary, actor, root, candidate, expected);
    }
}
