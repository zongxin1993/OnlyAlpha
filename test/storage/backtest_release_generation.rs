//! The Backtest preparation contract across the two installed Linux ELF generations.

use std::path::Path;

use onlyalpha_json::{Value, encode_record, json};
use sha2::{Digest, Sha256};

use super::{
    backtest_preparation::{assert_reserved, private_strategy, request},
    required,
    research_operator::Operator,
    runtime_generation::{GenerationRestore, binary, deployment, descriptor},
    unique_command,
};

const ACTOR: &str = "onlyalpha-storage-operator";
const RELEASE_PIN: &str = "release_manifest_fingerprint";

fn observed_manifest(observer: &Path, pin: &Value) -> Value {
    let original = deployment(
        observer,
        &[
            "runtime-generation",
            "observe-backtest-release",
            pin.as_str().expect("缺对应 Linux ELF 的原签发清单"),
        ],
    )
    .expect("独立部署读取必须查证清单正文、原安装及 PostgreSQL 签发凭证");

    assert_eq!(&original[RELEASE_PIN], pin);
    let mut body = original.clone();
    body.as_object_mut().unwrap().remove(RELEASE_PIN).unwrap();
    let bytes = encode_record(&body, 262_144).unwrap();
    let digest: String = Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    assert_eq!(pin.as_str().unwrap(), digest);
    assert_eq!(original["purpose"], "BACKTEST_PREPARATION");
    assert_eq!(original["profile"], "BTC_SPOT_NEXT_OPEN_BACKTEST_V1");
    assert_eq!(
        original["semantic_store_id"],
        required("ONLYALPHA_POSTGRES_SEMANTIC_STORE_ID")
    );
    original
}

fn observe_release(observer: &Path, pin: &Value, installed: &Value) -> Value {
    let original = observed_manifest(observer, pin);
    super::market_rule_fixture::assert_execution_market(&original);
    for field in [
        "runtime_generation_fingerprint",
        "artifact_manifest_fingerprint",
        "installed_proof_fingerprint",
        "validation_evidence_fingerprint",
    ] {
        assert_eq!(original[field], installed[field], "原清单的 {field} 不符");
    }
    for field in ["artifact_sha256", "artifact_size", "target", "version"] {
        assert_eq!(
            original[field], installed["loaded_image"][field],
            "原清单的 {field} 与实际 Linux ELF 不符"
        );
    }
    original
}

async fn replay(binary: &Path, body: &Value, receipt: &Value, release: &Value) -> Value {
    let mut operator = Operator::open(binary, ACTOR);
    let observed = operator
        .call("observe_backtest_preparation", body)
        .await
        .unwrap();
    assert_eq!(observed["state"], "ACCEPTED");
    assert_eq!(&observed["receipt"], receipt);
    assert_eq!(receipt["command_id"], body["preparation_command_id"]);
    assert_eq!(
        operator.call("prepare_backtest", body).await.unwrap(),
        *receipt
    );
    let proof = operator
        .call("validate_backtest_input", body)
        .await
        .unwrap();
    super::market_rule_fixture::assert_validated(&proof["rule_validation"], release);
    assert_eq!(
        proof["market_data_revision_fingerprint"],
        body["input"]["source"]["market_data_revision_fingerprint"]
    );
    assert_eq!(proof["bar_fact_ids"].as_array().unwrap().len(), 1440);
    let future = json!({"command_id":body["input"]["backtest_command_id"],"kind":"BACKTEST"});
    assert_eq!(
        operator.call("observe_run", &future).await.unwrap()["state"],
        "NOT_ACCEPTED"
    );
    operator.close().await;
    assert_reserved(body, receipt).await;
    proof
}

fn same_bars(a: &Value, b: &Value) {
    for field in [
        "acquisition_id",
        "seal_id",
        "segment_ids",
        "bar_fact_ids",
        "market_data_revision_fingerprint",
    ] {
        assert_eq!(a[field], b[field], "{field}");
    }
}

pub(super) async fn verifies_cutover(fixture: &Value, origin_a: &Value, source: &Value) {
    let elf_a = binary("A");
    let elf_b = binary("B");
    let gen_a = required("ONLYALPHA_STORAGE_TEST_RUNTIME_GENERATION");
    let gen_b = required("ONLYALPHA_STORAGE_TEST_RUNTIME_GENERATION_B");
    let installed_a = descriptor(&elf_a);
    let installed_b = descriptor(&elf_b);
    assert_eq!(installed_a["runtime_generation_fingerprint"], gen_a);
    assert_eq!(installed_b["runtime_generation_fingerprint"], gen_b);
    assert_ne!(gen_a, gen_b);
    assert_ne!(
        installed_a["loaded_image"]["artifact_sha256"],
        installed_b["loaded_image"]["artifact_sha256"]
    );

    let pin_a = &fixture["release_a"];
    let pin_b = &fixture["release_generation_b"];
    assert_ne!(pin_a, pin_b);
    let release_a = observe_release(&elf_b, pin_a, &installed_a);
    let release_b = observe_release(&elf_a, pin_b, &installed_b);
    assert!(release_a["market_rule"].is_object());
    assert_eq!(release_a["market_rule"], release_b["market_rule"]);
    assert_eq!(release_a["execution_market"], release_b["execution_market"]);
    assert_eq!(release_a["simulation"], release_b["simulation"]);
    let alternate = observe_release(&elf_b, &fixture["release_b"], &installed_a);
    assert_ne!(alternate["market_rule"], release_a["market_rule"]);

    let request_a = request(origin_a, source, &gen_a, pin_a);
    let request_alt = request(origin_a, source, &gen_a, &alternate[RELEASE_PIN]);
    let mut writer_a = Operator::open(&elf_a, ACTOR);
    let receipt_a = writer_a.call("prepare_backtest", &request_a).await.unwrap();
    let receipt_alt = writer_a
        .call("prepare_backtest", &request_alt)
        .await
        .unwrap();
    assert_ne!(receipt_a["runtime_work_id"], receipt_alt["runtime_work_id"]);
    writer_a.close().await;
    let proof_a = replay(&elf_a, &request_a, &receipt_a, &release_a).await;
    let proof_alt = replay(&elf_a, &request_alt, &receipt_alt, &alternate).await;
    same_bars(&proof_a, &proof_alt);

    let switch = unique_command();
    let mut selection = GenerationRestore::new(&elf_a, &gen_a, &gen_b, switch.as_str());
    let activated = selection.switch_to(&elf_b);

    let origin_b = private_strategy(&elf_b, ACTOR).await;
    assert_ne!(origin_a, &origin_b);
    let mut writer_b = Operator::open(&elf_b, ACTOR);
    assert_eq!(
        replay(&elf_b, &request_a, &receipt_a, &release_a).await,
        proof_a
    );
    assert_eq!(
        replay(&elf_b, &request_alt, &receipt_alt, &alternate).await,
        proof_alt
    );

    // The new Generation and B-native strategy are valid in both cases. The
    // old release alone distinguishes the negative from the positive request.
    let stale = request(&origin_b, source, &gen_b, pin_a);
    assert_eq!(
        writer_b.call("prepare_backtest", &stale).await.unwrap_err()["code"],
        "CONFLICT"
    );
    let request_b = request(&origin_b, source, &gen_b, pin_b);
    let receipt_b = writer_b.call("prepare_backtest", &request_b).await.unwrap();
    assert_ne!(receipt_a["runtime_work_id"], receipt_b["runtime_work_id"]);
    writer_b.close().await;

    let mut observer_b = Operator::open(&elf_a, ACTOR);
    assert_eq!(
        observer_b
            .call("observe_backtest_preparation", &stale)
            .await
            .unwrap()["state"],
        "NO_PREPARATION_FOR_SUBJECT"
    );
    observer_b.close().await;
    let proof_b = replay(&elf_b, &request_b, &receipt_b, &release_b).await;
    same_bars(&proof_a, &proof_b);

    let restored = selection.restore().expect("须以独立核验的 CAS 恢复 A");
    assert_eq!(restored["expected_current"], gen_b);
    assert_eq!(restored["generation_fingerprint"], gen_a);
    assert_eq!(
        replay(&elf_a, &request_b, &receipt_b, &release_b).await,
        proof_b
    );
    eprintln!(
        "Backtest 双 ELF 实测原清单 A {pin_a}、B {pin_b}，激活 {activated}，恢复 {restored}，原准备 {receipt_a}，新准备 {receipt_b}"
    );
}
