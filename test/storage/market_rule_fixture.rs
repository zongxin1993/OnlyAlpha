//! Independent expectations for the official BTCUSDT Spot sample and its original rule release.
use onlyalpha_json::{Value, compact_bytes};
use sha2::{Digest, Sha256};

const DAY_NS: i64 = 1_796_083_200_000_000_000;
const MINUTE_NS: i64 = 60_000_000_000;
const SNAPSHOT: &str = "17c1af454f64fa886870ea0c9b4faf276c98f10385084d13062c442cd1248afc";

// Start with the ZIP/member pins in test-data/crypto-backtest/usdm-official-day-sources-2026-12-01.json.
// Read the verified CSV in order. Spot normalizes each decimal before constructing OnlyPrice
// or OnlyQuantity. Keep that spelling (e.g. 59514.8) and the separate instrument precision
// (2 for OHLC, 5 for volume, 7 for quote volume). Preserve LAST/RAW, trade count, UTC open
// and exclusive close. Hash compact, sorted-key OnlyBar JSON arrays without a trailing LF.
const DAY_BARS: &str = "fccbb573203804fda37740d0a593fdac5dd12de8eec2dbe52292a9da6164370b";
const SUBWINDOW_BARS: &str = "38bc9aabdb991f338809217b8b1eeaacf455ec7f5d1cb9e2cbb3df662f131f00";
const FIRST_TWO_BARS: &str = "dd22a1d7ffbeee72de2df3433dc8ee71ba92c0c3c1a5c18ebd4c87e2f90fa27c";

fn digest(value: &Value) -> String {
    Sha256::digest(compact_bytes(value))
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
    assert_eq!(release["schema_version"], 2);
    assert_eq!(release["contract"], "ONLYALPHA_LOCAL_BACKTEST_RELEASE_V2");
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
        assert_eq!(start, DAY_NS + (15 * 60 + 53) * MINUTE_NS);
        assert_eq!(end, DAY_NS + (16 * 60 + 5) * MINUTE_NS);
        (12, SUBWINDOW_BARS)
    };
    assert_eq!(validation["bar_count"], expected.0);
    assert_eq!(validation["bars_sha256"], expected.1);
}

/// The original files stay in the paired test store. Only the independently opened
/// test view loses A's configuration. The Postgres receipts and ClickHouse rows are shared.
pub(super) async fn assert_original_rule_recovery(
    binary: &std::path::Path,
    actor: &str,
    a_request: &Value,
    b_request: &Value,
    a_receipt: &Value,
    a_release: &Value,
    b_release: &Value,
    collection_eligible_segment: &Value,
) {
    use super::{research_dataset::fault::copy_tree, research_operator::Operator, unique_command};
    use std::{env, fs, os::unix::fs::DirBuilderExt, path::PathBuf, process::Command};

    struct IsolatedRoot(PathBuf);
    impl Drop for IsolatedRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let original = PathBuf::from(env::var_os("ONLYALPHA_SEMANTIC_STORE_ROOT").unwrap());
    let root = env::temp_dir().canonicalize().unwrap().join(format!(
        "onlyalpha-backtest-rule-{}",
        unique_command().as_str()
    ));
    fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
    let copy = IsolatedRoot(root);
    copy_tree(&original.join("runtime"), &copy.0.join("runtime"));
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
