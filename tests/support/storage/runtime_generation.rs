use std::{
    fs::{self, DirBuilder, OpenOptions},
    io::Write,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Command,
};

use onlyalpha::{admission::RunCommandKind, runtime_generation::execution_advertised};
use onlyalpha_json::{Value, encode_record, json, parse_record};
use sha2::{Digest, Sha256};

use super::{
    required, research_dataset::fault::copy_tree, research_novelty::ResearchFixture,
    research_operator::Operator, unique_command,
};

const OPERATOR: &str = "onlyalpha-storage-operator";
const DOCUMENT_LIMIT: usize = 8 * 1024 * 1024;
const WITNESS_MEMBERS: &[&str] = &[
    "handoff-A.json",
    "handoff-A.closure",
    "handoff-B.json",
    "handoff-B.closure",
    "source-snapshot.json",
    "cargo-lock.txt",
    "cargo-closure.txt",
    "rustc-version.txt",
];

struct BuildFixture(PathBuf);

impl BuildFixture {
    fn copy() -> Self {
        let source = PathBuf::from(required("ONLYALPHA_NATIVE_BUILD_PROOF_A"));
        let source = source.parent().expect("原工件 A 缺构建证据路径");
        for slot in ["A", "B"] {
            assert_eq!(
                source.join(format!("handoff-{slot}.json")),
                PathBuf::from(required(&format!("ONLYALPHA_NATIVE_BUILD_PROOF_{slot}")))
            );
        }
        // 逐件挂载的父目录归容器所有。让两个反例都通过私有目录检查后再验证证明。
        let path =
            std::env::temp_dir().join(format!("onlyalpha-build-{}", unique_command().as_str()));
        DirBuilder::new().mode(0o700).create(&path).unwrap();
        let fixture = Self(path);
        for name in WITNESS_MEMBERS {
            fs::copy(source.join(name), fixture.0.join(name)).unwrap();
        }
        fixture
    }
}

impl Drop for BuildFixture {
    fn drop(&mut self) {
        for member in WITNESS_MEMBERS {
            let _ = fs::remove_file(self.0.join(member));
        }
        let _ = fs::remove_dir(&self.0);
    }
}

pub(super) fn binary(name: &str) -> PathBuf {
    PathBuf::from(required(&format!("ONLYALPHA_LINUX_RESEARCH_BIN_{name}")))
}

/// The driver can inspect the installed binary but never supplies its permissions.
pub(super) fn diagnostic_jobs(purpose: &str) -> Vec<Value> {
    let closure = fs::read_to_string("/artifacts/handoff-A.closure").unwrap();
    let desc = descriptor(&binary("A"));
    assert_eq!(
        desc["runtime_generation_fingerprint"],
        required("ONLYALPHA_STORAGE_TEST_RUNTIME_GENERATION")
    );
    let source = &desc["build_handoff"]["source"];
    assert_eq!(source["closure_sha256"], crate::sha256(closure.as_bytes()));
    let mut scopes = closure
        .lines()
        .filter_map(|line| line.strip_prefix("diagnostic_scope="));
    if purpose == "spot" {
        assert_eq!(source["build_profile"], "release-strip-none");
        assert!(scopes.next().is_none());
        return Vec::new();
    }
    let raw = scopes.next().expect("缺少编译时诊断范围");
    assert!(scopes.next().is_none());
    let scope = parse_record(raw.as_bytes(), 4096).unwrap();
    assert_eq!(encode_record(&scope, 4096).unwrap(), raw.as_bytes());
    assert_eq!(
        source["build_profile"],
        format!(
            "diag-{purpose}-v1-{}-strip-none",
            crate::sha256(raw.as_bytes())
        )
    );
    assert_eq!(
        scope["semantic_store_id"],
        required("ONLYALPHA_POSTGRES_SEMANTIC_STORE_ID")
    );
    assert_eq!(scope["actor"], OPERATOR);
    assert_eq!(scope["version"], 1);
    assert_eq!(scope["purpose"], purpose);
    assert_eq!(scope["feature"], format!("worker-{purpose}-diagnostic"));
    let (kind, roles): (_, &[&str]) = match purpose {
        "launch" => ("RESEARCH", &["D", "A", "B", "C"]),
        "completion" => ("BACKTEST", &["limit", "mismatch"]),
        _ => panic!("未知诊断用途"),
    };
    assert_eq!(scope["kind"], kind);
    let jobs = scope["jobs"].as_array().unwrap();
    assert_eq!(jobs.len(), roles.len());
    for (job, role) in jobs.iter().zip(roles) {
        assert_eq!(job["role"], *role);
    }
    jobs.to_vec()
}

pub(super) fn deployment(binary: &Path, args: &[&str]) -> Result<Value, String> {
    let output = Command::new(binary)
        .args(args)
        .env("ONLYALPHA_OPERATOR_SUBJECT_ID", OPERATOR)
        .output()
        .map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_owned());
    }
    let record = output.stdout.strip_suffix(b"\n").ok_or("正式输出未闭合")?;
    parse_record(record, DOCUMENT_LIMIT).map_err(|error| error.to_string())
}

pub(super) fn descriptor(binary: &Path) -> Value {
    let descriptor = deployment(binary, &["--describe-native-runtime"]).unwrap();
    let bytes = std::fs::read(binary).expect("不能独立读取实际验收工件");
    assert_eq!(&bytes[..4], b"\x7fELF");
    let sha: String = Sha256::digest(&bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    assert_eq!(descriptor["loaded_image"]["artifact_sha256"], sha);
    assert_eq!(descriptor["loaded_image"]["artifact_size"], bytes.len());
    let (target, machine) = match std::env::consts::ARCH {
        "aarch64" => ("aarch64-unknown-linux-musl", 183),
        "x86_64" => ("x86_64-unknown-linux-musl", 62),
        arch => panic!("没有对应的 Worker 工件核验适配 {arch}"),
    };
    assert_eq!(descriptor["loaded_image"]["target"], target);
    assert_eq!(
        u16::from_le_bytes(bytes[18..20].try_into().unwrap()),
        machine
    );
    assert_eq!(
        descriptor["loaded_image"]["execution_capabilities"][0],
        json!({"kind":"RESEARCH","contract":"onlyalpha.research.input-admission/1"}),
    );
    let probe = &descriptor["catalog"]["installed_probe"];
    assert_eq!(probe, &descriptor["tested_core"]["probe"]);
    let input = if probe["contract"] == "ONLYALPHA_NATIVE_RUST_RESEARCH_PROBE_V1" {
        probe
    } else {
        &probe["input_admission"]
    };
    assert_eq!(input["values"], json!([null, null, "6", "10"]));
    descriptor
}

/// Input admission and the four independent execution adapters must belong to
/// this same retained image. Merely accepting a Research input is insufficient.
fn assert_worker_capabilities(descriptor: &Value) {
    let expected = json!([
        {"kind":"RESEARCH","contract":"onlyalpha.research.input-admission/1"},
        {"kind":"RESEARCH","contract":"onlyalpha.research.time-series-execution/1"},
        {"kind":"BACKTEST","contract":"onlyalpha.backtest.spot-next-open-execution/2"},
        {"kind":"BACKTEST","contract":"onlyalpha.backtest.minute-spot-execution/1"},
        {"kind":"BACKTEST","contract":"onlyalpha.backtest.minute-usdm-execution/1"}
    ]);
    assert_eq!(
        descriptor["loaded_image"]["execution_capabilities"],
        expected
    );
    for kind in [RunCommandKind::Research, RunCommandKind::Backtest] {
        assert_eq!(execution_advertised(kind, descriptor), Ok(true));
    }
    let probe = &descriptor["catalog"]["installed_probe"];
    assert_eq!(probe["contract"], "ONLYALPHA_NATIVE_RUST_WORKER_PROBE_V1");
    let executions = probe["executions"].as_array().expect("缺少原工件执行探针");
    assert_eq!(executions.len(), 4);
    for (index, run) in executions.iter().enumerate() {
        assert_eq!(run["capability"], expected[index + 1]);
        let evidence = &run["evidence"];
        assert_eq!(evidence["altered_body_rejected"], true);
        assert_eq!(evidence["altered_binding_rejected"], true);
        let content = evidence["content_sha256"].as_str().unwrap();
        assert_eq!(content.len(), 64);
        assert!(
            content
                .bytes()
                .all(|ch| ch.is_ascii_digit() || (b'a'..=b'f').contains(&ch))
        );
    }
    assert_eq!(executions[0]["evidence"]["complete_pairs"], json!([4, 4]));
    let spot = &executions[1]["evidence"];
    assert_eq!(spot["contract"], "ONLYALPHA_SPOT_EXECUTION_PROBE_V2");
    assert_eq!(spot["execution_config_version"], 5);
    assert_eq!(spot["account_checkpoint_version"], 6);
    assert_eq!(spot["bars"], 6);
    assert_eq!(spot["trades"], 2);
    assert_eq!(spot["fill_sequences"], json!([4, 6]));
    assert_eq!(spot["fees"], "0.00200000");
    assert_eq!(spot["final_cash"], "9999.99760000");
    assert_eq!(spot["final_quantity"], "0");
    for (index, profile, market, config, fees, funding, cash) in [
        (
            2,
            "BTC_SPOT_MINUTE_BACKTEST_V1",
            "BINANCE_SPOT",
            4,
            "0.00000000",
            "NOT_APPLICABLE",
            "1000.02000000",
        ),
        (
            3,
            "BTC_USDM_MINUTE_BACKTEST_V1",
            "BINANCE_USDM",
            3,
            "0.12211000",
            "-0.01090040",
            "999.88698960",
        ),
    ] {
        assert_eq!(
            onlyalpha::runtime_generation::backtest_execution_advertised(profile, descriptor),
            Ok(true)
        );
        let e = &executions[index]["evidence"];
        assert_eq!(e["profile"], profile);
        assert_eq!(e["market"], market);
        assert_eq!(e["execution_config_version"], config);
        assert_eq!(
            e["strategy_entries"],
            if index == 2 {
                json!([
                    "official_minute_spot_round_trip",
                    "moving_average_strategy",
                    "weighted_spot_strategy",
                    "threshold_spot_strategy",
                    "dual_spot_strategy",
                    "conditional_spot_strategy"
                ])
            } else {
                json!([
                    "official_minute_usdm_day_long",
                    "weighted_usdm_strategy",
                    "threshold_usdm_strategy",
                    "moving_average_usdm_strategy",
                    "dual_usdm_strategy",
                    "conditional_usdm_strategy"
                ])
            }
        );
        assert_eq!(e["account_checkpoint_version"], 5);
        assert_eq!(e["bars"], 12);
        assert_eq!(e["trades"], 2);
        assert_eq!(e["fill_sequences"], json!([2, 12]));
        assert_eq!(e["fees"], fees);
        assert_eq!(e["funding"], funding);
        assert_eq!(e["final_cash"], cash);
        assert_eq!(e["artifact_sha256"], spot["artifact_sha256"]);
        assert_eq!(e["artifact_size"], spot["artifact_size"]);
        for field in [
            "rule_binding_sha256",
            "model_sha256",
            "execution_market_sha256",
            "content_sha256",
        ] {
            assert_eq!(e[field].as_str().unwrap().len(), 64);
            assert_ne!(
                executions[2]["evidence"][field],
                executions[3]["evidence"][field]
            );
        }
    }
}

include!("../../release/test_storage_runtime_generation.rs");

fn retained(path: &Path, signature: &str) -> Value {
    let bytes = fs::read(path).expect("缺少已安装的 Generation 原件");
    let record = parse_record(bytes.strip_suffix(b"\n").unwrap(), DOCUMENT_LIMIT).unwrap();
    let mut body = record.clone();
    let actual = body.as_object_mut().unwrap().remove(signature).unwrap();
    let encoded = encode_record(&body, DOCUMENT_LIMIT).unwrap();
    let expected: String = Sha256::digest(&encoded)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    assert_eq!(actual, expected);
    record
}

fn activate(binary: &Path, command: &str, target: &str, expected: &str) -> Result<Value, String> {
    deployment(
        binary,
        &["runtime-generation", "activate", command, target, expected],
    )
}

fn observed_activation(binary: &Path, command: &str) -> Result<Value, String> {
    deployment(
        binary,
        &["runtime-generation", "observe-activation", command],
    )
}

/// The original activation receipt owns the test's switch. Cleanup may only replace
/// that target, even when the test body unwinds or an activation loses its reply.
pub(super) struct GenerationRestore<'a> {
    original_binary: &'a Path,
    original: &'a str,
    temporary: &'a str,
    switch: String,
    restore_command: String,
    armed: bool,
}

impl<'a> GenerationRestore<'a> {
    pub(super) fn new(
        original_binary: &'a Path,
        original: &'a str,
        temporary: &'a str,
        switch: &str,
    ) -> Self {
        Self {
            original_binary,
            original,
            temporary,
            switch: switch.to_owned(),
            restore_command: unique_command().as_str().to_owned(),
            armed: true,
        }
    }

    pub(super) fn switch_to(&self, target_binary: &Path) -> Value {
        let receipt = activate(target_binary, &self.switch, self.temporary, self.original)
            .or_else(|_| observed_activation(self.original_binary, &self.switch))
            .expect("应按原 A 激活 B");
        assert_eq!(receipt["expected_current"], self.original);
        assert_eq!(receipt["generation_fingerprint"], self.temporary);
        assert_eq!(
            observed_activation(self.original_binary, &self.switch).unwrap(),
            receipt
        );
        receipt
    }

    pub(super) fn restore(&mut self) -> Result<Value, String> {
        self.armed = false;
        let switched = observed_activation(self.original_binary, &self.switch)?;
        if switched["expected_current"] != self.original
            || switched["generation_fingerprint"] != self.temporary
        {
            return Err("原切换回执与测试选择不符".to_owned());
        }
        let result = activate(
            self.original_binary,
            &self.restore_command,
            self.original,
            self.temporary,
        );
        let observed = observed_activation(self.original_binary, &self.restore_command);
        let receipt = match (result, observed) {
            (Ok(returned), Ok(observed)) if returned == observed => observed,
            (Err(_), Ok(observed)) => observed,
            (Err(error), Err(_)) => return Err(error),
            _ => return Err("无法核对恢复命令的独立回执".to_owned()),
        };
        if receipt["expected_current"] != self.temporary
            || receipt["generation_fingerprint"] != self.original
        {
            return Err("恢复回执与原 Generation 不符".to_owned());
        }
        Ok(receipt)
    }
}

impl Drop for GenerationRestore<'_> {
    fn drop(&mut self) {
        if self.armed
            && let Err(error) = self.restore()
        {
            let _ = writeln!(
                std::io::stderr(),
                "无法确认 Generation 恢复，切换 {}，恢复 {}，原因 {error}",
                self.switch,
                self.restore_command
            );
        }
    }
}

fn observe(binary: &Path, work: &Value, generation: &str) -> Result<Value, String> {
    deployment(
        binary,
        &[
            "runtime-generation",
            "observe",
            work.as_str().unwrap(),
            generation,
        ],
    )
}

async fn prepare_bound_work(fixture: &ResearchFixture, request: &Value) -> (Operator, Value) {
    let mut operator = fixture.operator();
    let preparation = match operator.call("prepare_research", request).await {
        Ok(preparation) => preparation,
        Err(error) if error["code"] == "OUTCOME_UNKNOWN" => {
            eprintln!(
                "按原准备命令 {} 查回未知提交结果",
                request["preparation_command_id"]
            );
            operator.close().await;
            operator = fixture.operator();
            operator
                .call("prepare_research", request)
                .await
                .expect("独立会话未能查回原 Research 准备")
        }
        Err(error) => panic!("Research 准备失败: {error}"),
    };
    (operator, preparation)
}

pub(super) async fn binds_loaded_linux_artifact_and_exact_work() {
    let a = binary("A");
    let b = binary("B");
    let actual_a = descriptor(&a);
    let actual_b = descriptor(&b);
    let gen_a = required("ONLYALPHA_STORAGE_TEST_RUNTIME_GENERATION");
    let gen_b = required("ONLYALPHA_STORAGE_TEST_RUNTIME_GENERATION_B");
    assert_eq!(actual_a["runtime_generation_fingerprint"], gen_a);
    assert_eq!(actual_b["runtime_generation_fingerprint"], gen_b);
    assert_ne!(gen_a, gen_b);
    assert_ne!(
        actual_a["tested_core"]["core_execution_fingerprint"],
        actual_b["tested_core"]["core_execution_fingerprint"]
    );
    assert_ne!(
        actual_a["tested_core"]["closure_fingerprint"],
        actual_b["tested_core"]["closure_fingerprint"]
    );
    assert_eq!(
        actual_a["build_handoff"]["source"]["source_sha256"],
        actual_b["build_handoff"]["source"]["source_sha256"]
    );
    assert_ne!(
        actual_a["build_handoff"]["source"]["build_profile"],
        actual_b["build_handoff"]["source"]["build_profile"]
    );

    let fixture_a = ResearchFixture::new().await;
    let request_a = fixture_a.request();
    let (operator_a, frozen_a) = prepare_bound_work(&fixture_a, &request_a).await;
    operator_a.close().await;
    let original = &frozen_a["runtime_work_binding"];
    let work_a = &original["work_id"];
    assert_eq!(original["reason"], "research");
    assert_eq!(original["actor"], OPERATOR);
    assert_eq!(original["generation_fingerprint"], gen_a);
    assert_eq!(observe(&a, work_a, &gen_a).unwrap()["binding"], *original);

    let switch = unique_command();
    let switch = switch.as_str();
    let mut selection = GenerationRestore::new(&a, &gen_a, &gen_b, switch);
    let activated = selection.switch_to(&b);
    assert_eq!(activate(&b, switch, &gen_b, &gen_a).unwrap(), activated);
    let fixture_b = ResearchFixture::for_artifact(b.clone(), gen_b.clone()).await;
    let request_b = fixture_b.request();
    let (mut operator_b, frozen_b) = prepare_bound_work(&fixture_b, &request_b).await;
    let wrong_image = operator_b
        .call("admit_research", &request_a)
        .await
        .expect_err("工件 B 不得以原 A 准备产生新受理");
    operator_b.close().await;
    let lookup = json!({"kind":"RESEARCH","command_id":request_a["command_id"]});
    let mut draining = fixture_a.operator();
    assert_eq!(
        draining.call("observe_run", &lookup).await.unwrap()["state"],
        "NOT_ACCEPTED"
    );
    let decision = draining
        .call("issue_research_novelty", &request_a)
        .await
        .expect("工件 A 应能为原工作签发 Novelty");
    assert_eq!(decision["outcome"], "ADMIT");
    draining.close().await;
    let mut operator_b = fixture_b.operator();
    let wrong_image_with_decision = operator_b
        .call("admit_research", &request_a)
        .await
        .expect_err("原决定已经签发也不得跨工件受理");
    operator_b.close().await;
    let mut draining = fixture_a.operator();
    assert_eq!(
        draining.call("observe_run", &lookup).await.unwrap()["state"],
        "NOT_ACCEPTED"
    );
    let receipt = draining
        .call("admit_research", &request_a)
        .await
        .expect("工件 A 应能完成已绑定原工作");
    draining.close().await;
    let mut observer = Operator::open(&b, OPERATOR);
    let observed = observer
        .call("observe_run", &lookup)
        .await
        .expect("应独立查回原工件 A 的回执");
    let replay = observer.call("admit_research", &request_a).await;
    observer.close().await;
    let restored = selection
        .restore()
        .expect("验收后由同一 operator 恢复 A 的后续工作选择");
    assert_eq!(restored["generation_fingerprint"], gen_a);
    assert_eq!(wrong_image["code"], "CONFLICT");
    assert_eq!(wrong_image_with_decision["code"], "CONFLICT");
    assert_eq!(replay.unwrap(), receipt);
    assert_eq!(observed["state"], "ACCEPTED");
    assert_eq!(observed["receipt"], receipt);
    assert_eq!(
        deployment(
            &a,
            &[
                "runtime-generation",
                "observe-activation",
                &selection.switch
            ]
        )
        .unwrap(),
        activated,
    );
    assert_eq!(observe(&b, work_a, &gen_a).unwrap()["binding"], *original);
    let next = &frozen_b["runtime_work_binding"];
    assert_ne!(next["work_id"], *work_a);
    assert_eq!(next["generation_fingerprint"], gen_b);
    assert_eq!(
        observe(&a, &next["work_id"], &gen_b).unwrap()["binding"],
        *next
    );

    // A different operator command already selected A. Reconciliation of the
    // earlier switch must fail its CAS and leave that command's receipt intact.
    let mut stale = GenerationRestore::new(&a, &gen_a, &gen_b, switch);
    assert_eq!(
        stale.restore().unwrap_err(),
        "GENERATION_ACTIVATION_CONFLICT"
    );
    assert_eq!(
        observed_activation(&a, &selection.restore_command).unwrap(),
        restored
    );
    assert_eq!(
        observed_activation(&a, &stale.restore_command).unwrap_err(),
        "RESEARCH_RUNTIME_ORIGINAL_MISSING"
    );
}

pub(super) async fn rejects_mismatched_or_released_binding() {
    let a = binary("A");
    let b = binary("B");
    let gen_a = required("ONLYALPHA_STORAGE_TEST_RUNTIME_GENERATION");
    let gen_b = required("ONLYALPHA_STORAGE_TEST_RUNTIME_GENERATION_B");
    let proof = BuildFixture::copy();
    let wrong_build = Command::new(&a)
        .args(["runtime-generation", "install"])
        .env("ONLYALPHA_OPERATOR_SUBJECT_ID", OPERATOR)
        .env(
            "ONLYALPHA_NATIVE_BUILD_PROOF",
            proof.0.join("handoff-B.json"),
        )
        .output()
        .expect("实际工件 A 安装入口无法启动");
    assert_eq!(wrong_build.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&wrong_build.stderr).trim(),
        "RESEARCH_RUNTIME_BUILD_PROOF_UNAVAILABLE",
    );
    rejects_changed_build_graph(&a, proof);
    let fixture = ResearchFixture::new().await;
    let request = fixture.request();
    let mut operator = fixture.operator();
    let frozen = operator.call("prepare_research", &request).await.unwrap();
    let original = &frozen["runtime_work_binding"];
    let work = &original["work_id"];
    let denied = Command::new(&b)
        .args([
            "runtime-generation",
            "observe",
            work.as_str().unwrap(),
            &gen_a,
        ])
        .env("ONLYALPHA_OPERATOR_SUBJECT_ID", "unrelated-operator")
        .output()
        .expect("不能启动原工作绑定查证");
    assert_eq!(denied.status.code(), Some(1));
    assert!(denied.stdout.is_empty());
    assert_eq!(
        String::from_utf8_lossy(&denied.stderr).trim(),
        "RESEARCH_RUNTIME_ORIGINAL_MISSING",
    );
    assert_eq!(
        observe(&a, work, &gen_b).unwrap_err(),
        "RUNTIME_WORK_GENERATION_BINDING_CONFLICT",
    );
    assert_eq!(
        observe(&a, &json!(unique_command().as_str()), &gen_a).unwrap_err(),
        "RESEARCH_RUNTIME_ORIGINAL_MISSING",
    );
    let mut mismatched = request.clone();
    mismatched["runtime_generation_fingerprint"] = json!(gen_b);
    assert_eq!(
        operator
            .call("release_research", &mismatched)
            .await
            .unwrap_err()["code"],
        "CONFLICT",
    );
    let release = operator
        .call("release_research", &request)
        .await
        .expect("正式释放必须先提交原准备取消");
    assert_eq!(release["runtime_release"]["work_id"], *work);
    assert_eq!(release["runtime_release"]["kind"], "RuntimeWorkReleased");
    assert_eq!(release["runtime_release"]["actor"], OPERATOR);
    assert_eq!(release["runtime_release"]["reason"], "research");
    assert_eq!(
        operator.call("release_research", &request).await.unwrap(),
        release
    );
    assert_eq!(
        operator.call("admit_research", &request).await.unwrap_err()["code"],
        "MISSING_EVIDENCE",
    );
    operator.close().await;
    let retained = observe(&b, work, &gen_a).unwrap();
    assert_eq!(retained["binding"], *original);
    assert_eq!(retained["release"], release["runtime_release"]);
    rejects_changed_release(&b, work.as_str().unwrap(), &gen_a, &retained);
    let mut substituted = Operator::open(&b, OPERATOR);
    assert_eq!(
        substituted
            .call("admit_research", &request)
            .await
            .unwrap_err()["code"],
        "MISSING_EVIDENCE",
    );
    substituted.close().await;
}

/// Re-sign the final event in an isolated copy. A valid hash chain cannot
/// make a different actor or job kind the owner of the original work.
fn rejects_changed_release(binary: &Path, work: &str, generation: &str, original: &Value) {
    struct IsolatedRoot(PathBuf);
    impl Drop for IsolatedRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
        "onlyalpha-generation-{}",
        unique_command().as_str()
    ));
    DirBuilder::new().mode(0o700).create(&root).unwrap();
    let copy = IsolatedRoot(root);
    let source = PathBuf::from(required("ONLYALPHA_SEMANTIC_STORE_ROOT")).join("runtime");
    copy_tree(&source, &copy.0.join("runtime"));
    let read = || {
        Command::new(binary)
            .args(["runtime-generation", "observe", work, generation])
            .env("ONLYALPHA_OPERATOR_SUBJECT_ID", OPERATOR)
            .env("ONLYALPHA_SEMANTIC_STORE_ROOT", &copy.0)
            .output()
            .unwrap()
    };
    let before = read();
    assert!(before.status.success());
    assert_eq!(
        parse_record(before.stdout.strip_suffix(b"\n").unwrap(), DOCUMENT_LIMIT).unwrap(),
        *original
    );
    let ledger = copy.0.join("runtime/generation-events.jsonl");
    let bytes = fs::read(&ledger).unwrap();
    let last = bytes
        .strip_suffix(b"\n")
        .unwrap()
        .rsplit(|b| *b == b'\n')
        .next()
        .unwrap();
    assert_eq!(
        parse_record(last, DOCUMENT_LIMIT).unwrap(),
        original["release"]
    );
    for (field, replacement) in [("actor", "different-owner"), ("reason", "backtest")] {
        let mut event = original["release"].clone();
        event
            .as_object_mut()
            .unwrap()
            .remove("event_fingerprint")
            .unwrap();
        event[field] = json!(replacement);
        let hash: String = Sha256::digest(encode_record(&event, DOCUMENT_LIMIT).unwrap())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        event["event_fingerprint"] = json!(hash);
        let mut changed = bytes[..bytes.len() - last.len() - 1].to_vec();
        changed.extend(encode_record(&event, DOCUMENT_LIMIT).unwrap());
        changed.push(b'\n');
        fs::write(&ledger, changed).unwrap();
        let denied = read();
        assert_eq!(denied.status.code(), Some(1));
        assert!(denied.stdout.is_empty());
        assert_eq!(
            String::from_utf8_lossy(&denied.stderr).trim(),
            "RESEARCH_RUNTIME_HISTORY_CORRUPT"
        );
    }
}

fn rejects_changed_build_graph(binary: &Path, fixture: BuildFixture) {
    let graph = fixture.0.join("cargo-closure.txt");
    fs::set_permissions(&graph, fs::Permissions::from_mode(0o600)).unwrap();
    OpenOptions::new()
        .append(true)
        .open(&graph)
        .unwrap()
        .write_all(b"changed dependency graph\n")
        .unwrap();
    fs::set_permissions(&graph, fs::Permissions::from_mode(0o400)).unwrap();
    let outcome = Command::new(binary)
        .args(["runtime-generation", "install"])
        .env("ONLYALPHA_OPERATOR_SUBJECT_ID", OPERATOR)
        .env(
            "ONLYALPHA_NATIVE_BUILD_PROOF",
            fixture.0.join("handoff-A.json"),
        )
        .output()
        .expect("正式部署入口无法验证声明相同但字节有改动的构建图");
    assert_eq!(outcome.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&outcome.stderr).trim(),
        "RESEARCH_RUNTIME_BUILD_PROOF_UNAVAILABLE",
    );
}
