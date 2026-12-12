use std::{
    collections::BTreeMap,
    env, fs, io,
    os::unix::fs::DirBuilderExt,
    path::PathBuf,
    process::{Child, Command, ExitStatus},
    time::Duration,
};

use tokio::time::{interval, timeout};

use onlyalpha::{
    admission::CommandId,
    factor_build::{BuildError, FactorBuildService, ReadyFactorBinding},
    factor_confirmation::{FactorConfirmationService, PublishedFactor},
};

use super::{subject, unique_command};

const ORIGINAL: &str = "ONLYALPHA_STORAGE_TEST_ORIGINAL_FACTOR_BUILD";
const TEST: &str = "factor_build::storage_factor_build_certifies_exact_parameters_and_reads_ready";
// Nine read scopes (including original publication checks) and one durable
// write. Per session: 5s connect, 15s inspect, 5s BEGIN, 15s transaction,
// 5s rollback + 5s restore for reads, or 20s for xid/COMMIT/status/restore
// on the write. Five more seconds cover process start and artifact hashing.
const SECOND_ARTIFACT_BUDGET: Duration = Duration::from_secs(9 * 50 + 60 + 5);

pub(super) fn original_publication() -> Option<String> {
    env::var(ORIGINAL).ok()
}

pub(super) async fn run(factor: &PublishedFactor, original: &ReadyFactorBinding) {
    let identity = unique_command();
    let directory = env::temp_dir().join(format!("onlyalpha-factor-build-{}", identity.as_str()));
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&directory)
        .expect("无法创建隔离的第二构建工件目录");
    let fixture = TestArtifact(directory);
    let image = fixture.0.join("storage");
    fs::copy(env::current_exe().unwrap(), &image).expect("无法复制 Backend 功能测试工件");

    // Sign a new executable artifact using the native host. Current Calculation,
    // Backend, and DB APIs remain the same in both independently observed images.
    let sign = Command::new("/usr/bin/codesign")
        .args(["--force", "--sign", "-", "--identifier"])
        .arg(format!(
            "onlyalpha.stage3.factor-build.{}",
            identity.as_str()
        ))
        .arg(&image)
        .output()
        .expect("无法签署隔离的第二构建工件");
    assert!(
        sign.status.success(),
        "{}",
        String::from_utf8_lossy(&sign.stderr)
    );
    let input = format!(
        "{} {} {} {} {} {} {}",
        factor.confirmation_command_id().as_str(),
        factor.publication_command_id().as_str(),
        original.builder_artifact(),
        original.program_fingerprint(),
        original.parameters_fingerprint(),
        original.certificate_fingerprint(),
        original.proof_fingerprint()
    );
    let stdout_path = fixture.0.join("stdout.log");
    let stderr_path = fixture.0.join("stderr.log");
    let child = Command::new(image)
        .args(["--exact", TEST, "--nocapture"])
        .env(ORIGINAL, input)
        .stdout(fs::File::create(&stdout_path).expect("无法创建第二工件输出记录"))
        .stderr(fs::File::create(&stderr_path).expect("无法创建第二工件错误记录"))
        .spawn()
        .expect("无法运行第二工件测试");
    let mut child = TestChild(Some(child));
    let outcome = timeout(SECOND_ARTIFACT_BUDGET, child.wait_for_exit()).await;
    if !matches!(outcome, Ok(Ok(_))) {
        child.stop().expect("无法终止或回收第二工件测试进程");
    }
    let result = outcome
        .expect("等待第二工件测试超时")
        .expect("无法确认第二工件退出状态");
    let stdout = fs::read(&stdout_path).expect("无法读取第二工件输出记录");
    let stderr = fs::read(&stderr_path).expect("无法读取第二工件错误记录");
    assert!(
        result.success(),
        "隔离第二工件验证失败\n{}\n{}",
        String::from_utf8_lossy(&stdout),
        String::from_utf8_lossy(&stderr)
    );
    assert!(String::from_utf8_lossy(&stdout).contains("1 passed; 0 failed"));
}

pub(super) async fn certify(input: String) {
    let parts: Vec<_> = input.split_ascii_whitespace().collect();
    let [
        confirmation,
        publication,
        old_artifact,
        old_program,
        old_parameters,
        old_certificate,
        old_proof,
    ] = parts.as_slice()
    else {
        panic!("第二工件测试缺少第一工件的原始标识");
    };
    let owner = subject();
    let service = FactorConfirmationService::from_env().unwrap();
    let confirmed = service
        .observe_confirmation(&owner, &CommandId::parse(confirmation).unwrap())
        .await
        .unwrap();
    let factor = service
        .observe_publication(&owner, &CommandId::parse(publication).unwrap(), &confirmed)
        .await
        .unwrap();
    let service = FactorBuildService::from_env().unwrap();
    let parameters = BTreeMap::new();
    assert_eq!(
        service.ready(&owner, &factor, &parameters).await,
        Err(BuildError::NotReady)
    );
    let fresh = service.build(&owner, &factor, &parameters).await.unwrap();
    assert_ne!(fresh.request_context(), "DEFAULT");
    assert_eq!(fresh.parameters_fingerprint(), *old_parameters);
    assert_ne!(fresh.builder_artifact(), *old_artifact);
    assert_ne!(fresh.program_fingerprint(), *old_program);
    assert_ne!(fresh.certificate_fingerprint(), *old_certificate);
    assert_ne!(fresh.proof_fingerprint(), *old_proof);
    assert_eq!(
        service.ready(&owner, &factor, &parameters).await.unwrap(),
        fresh
    );
}

struct TestArtifact(PathBuf);

impl Drop for TestArtifact {
    fn drop(&mut self) {
        for member in ["storage", "stdout.log", "stderr.log"] {
            let _ = fs::remove_file(self.0.join(member));
        }
        let _ = fs::remove_dir(&self.0);
    }
}

struct TestChild(Option<Child>);

impl TestChild {
    async fn wait_for_exit(&mut self) -> io::Result<ExitStatus> {
        let mut ticks = interval(Duration::from_millis(50));
        let child = self.0.as_mut().expect("第二工件测试进程已回收");
        loop {
            ticks.tick().await;
            if let Some(status) = child.try_wait()? {
                self.0 = None;
                return Ok(status);
            }
        }
    }

    fn stop(&mut self) -> io::Result<()> {
        if let Some(mut child) = self.0.take() {
            if let Err(error) = child.kill() {
                // The child can finish between the watchdog firing and kill.
                if !matches!(child.try_wait(), Ok(Some(_))) {
                    self.0 = Some(child);
                    return Err(error);
                }
            }
            child.wait()?;
        }
        Ok(())
    }
}

impl Drop for TestChild {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}
