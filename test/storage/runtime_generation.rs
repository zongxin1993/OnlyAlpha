use std::{
    fs::{self, DirBuilder, OpenOptions},
    io::Write,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Command,
};

use onlyalpha_json::{Value, json, parse_record};
use sha2::{Digest, Sha256};

use super::{
    required, research_novelty::ResearchFixture, research_operator::Operator, unique_command,
};

const OPERATOR: &str = "onlyalpha-storage-operator";
const DOCUMENT_LIMIT: usize = 8 * 1024 * 1024;
const WITNESS_MEMBERS: &[&str] = &[
    "handoff-A.json",
    "handoff-A.closure",
    "source-snapshot.json",
    "cargo-lock.txt",
    "cargo-closure.txt",
    "rustc-version.txt",
];

struct BuildFixture(PathBuf);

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
    assert_eq!(
        descriptor["loaded_image"]["target"],
        "aarch64-unknown-linux-musl"
    );
    descriptor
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
    let mut draining = fixture_a.operator();
    let decision = draining
        .call("issue_research_novelty", &request_a)
        .await
        .expect("工件 A 应能为原工作签发 Novelty");
    assert_eq!(decision["outcome"], "ADMIT");
    let receipt = draining
        .call("admit_research", &request_a)
        .await
        .expect("工件 A 应能完成已绑定原工作");
    draining.close().await;
    let mut observer = Operator::open(&b, OPERATOR);
    let observed = observer
        .call(
            "observe_run",
            &json!({"kind":"RESEARCH","command_id":request_a["command_id"]}),
        )
        .await
        .expect("应独立查回原工件 A 的回执");
    observer.close().await;
    let restored = selection
        .restore()
        .expect("验收后由同一 operator 恢复 A 的后续工作选择");
    assert_eq!(restored["generation_fingerprint"], gen_a);
    assert_eq!(wrong_image["code"], "CONFLICT");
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
    let wrong_build = Command::new(&a)
        .args(["runtime-generation", "install"])
        .env("ONLYALPHA_OPERATOR_SUBJECT_ID", OPERATOR)
        .env(
            "ONLYALPHA_NATIVE_BUILD_PROOF",
            required("ONLYALPHA_NATIVE_BUILD_PROOF_B"),
        )
        .output()
        .expect("实际工件 A 安装入口无法启动");
    assert_eq!(wrong_build.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&wrong_build.stderr).trim(),
        "RESEARCH_RUNTIME_BUILD_PROOF_UNAVAILABLE",
    );
    rejects_changed_build_graph(&a);
    let fixture = ResearchFixture::new().await;
    let request = fixture.request();
    let mut operator = fixture.operator();
    let frozen = operator.call("prepare_research", &request).await.unwrap();
    let original = &frozen["runtime_work_binding"];
    let work = &original["work_id"];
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

fn rejects_changed_build_graph(binary: &Path) {
    let actual = PathBuf::from(required("ONLYALPHA_NATIVE_BUILD_PROOF_A"));
    let source = actual.parent().expect("原工件 A 缺构建证据路径");
    let path = std::env::temp_dir().join(format!("onlyalpha-build-{}", unique_command().as_str()));
    DirBuilder::new().mode(0o700).create(&path).unwrap();
    let fixture = BuildFixture(path);
    for name in WITNESS_MEMBERS {
        fs::copy(source.join(name), fixture.0.join(name)).unwrap();
    }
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
