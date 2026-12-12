use std::{fs, io::Write, os::unix::fs::OpenOptionsExt, path::PathBuf, time::Duration};

use onlyalpha_json::{Value, encode_record, json, parse_record};
use sha2::{Digest, Sha256};
use tokio::time::{interval, timeout};
use tokio_postgres::NoTls;

use super::{
    WAIT, factor_confirmation::publish_test_factor, isolated_config, required,
    research_dataset::import_research_sample, research_operator::Operator, subject, unique_command,
};

const OPERATOR: &str = "onlyalpha-storage-operator";
const SOURCE_START: i64 = 1_796_140_380_000_000_000; // 15:53 UTC
const SOURCE_END: i64 = 1_796_141_100_000_000_000; // 16:05 UTC
const OBSERVATION_START: i64 = 1_796_140_560_000_000_000; // 15:56 UTC
const OBSERVATION_END: i64 = 1_796_141_160_000_000_000; // 16:06 UTC

pub(super) struct ResearchFixture {
    binary: PathBuf,
    request: Value,
}

impl ResearchFixture {
    pub(super) async fn new() -> Self {
        Self::for_artifact(
            PathBuf::from(required("ONLYALPHA_LINUX_RESEARCH_BIN_A")),
            required("ONLYALPHA_STORAGE_TEST_RUNTIME_GENERATION"),
        )
        .await
    }

    pub(super) async fn for_artifact(binary: PathBuf, generation: String) -> Self {
        let source = import_research_sample().await;
        assert_eq!(source["scope"]["start_ns"], SOURCE_START);
        assert_eq!(source["scope"]["end_ns"], SOURCE_END);
        let asset_name = format!("novelty_{}", unique_command().as_str().replace('-', ""));
        let asset = json!({
            "factor_set":"onlyalpha.private",
            "factor_set_version":"1",
            "name":asset_name,
            "expression":"Mean($close, 3)",
        });
        let factor = publish_test_factor(&subject(), &asset_name, &asset.to_string()).await;
        let factor_request = json!({
            "factor_confirmation_command_id":factor.confirmation_command_id().as_str(),
            "factor_publication_command_id":factor.publication_command_id().as_str(),
            "parameters":{},
        });
        let mut operator = Operator::open(&binary, OPERATOR);
        let ready = operator
            .call("build_factor", &factor_request)
            .await
            .expect("实际 Linux ELF 因子构建失败");
        assert_eq!(
            ready["factor_revision_fingerprint"],
            factor.revision_fingerprint()
        );
        assert_eq!(
            operator
                .call("observe_factor_ready", &factor_request)
                .await
                .expect("正式 READY 查证失败"),
            ready,
        );
        operator.close().await;
        let mut request = factor_request;
        request["observations_start_ns"] = json!(OBSERVATION_START);
        request["observations_end_ns"] = json!(OBSERVATION_END);
        request["forecast_bars"] = json!(1);
        request["source_revision_fingerprint"] = source["revision_fingerprint"].clone();
        request["source_scope"] = source["scope"].clone();
        request["runtime_generation_fingerprint"] = json!(generation);
        Self { binary, request }
    }

    pub(super) fn operator(&self) -> Operator {
        Operator::open(&self.binary, OPERATOR)
    }

    pub(super) fn operator_through(&self, settings: [(&str, String); 3]) -> Operator {
        let mut process = std::process::Command::new(&self.binary);
        process.envs(settings);
        Operator::spawn(&mut process, OPERATOR)
    }

    pub(super) fn request(&self) -> Value {
        let mut request = self.request.clone();
        request["command_id"] = json!(unique_command().as_str());
        request["preparation_command_id"] = json!(unique_command().as_str());
        request
    }

    pub(super) async fn prepare(&self, operator: &mut Operator) -> Value {
        let request = self.request();
        operator
            .call("prepare_research", &request)
            .await
            .expect("正式 Research 准备失败");
        request
    }
}

pub(super) async fn rechecks_original_decision() {
    let fixture = ResearchFixture::new().await;
    let mut writer = fixture.operator();
    let request = fixture.prepare(&mut writer).await;
    rejects_missing_or_legacy_qualification(&mut writer, &request).await;
    let original = writer
        .call("issue_research_novelty", &request)
        .await
        .expect("正式 Novelty 签发失败");
    assert_eq!(original["outcome"], "ADMIT");
    assert_eq!(
        original["decision_group_fingerprint"]
            .as_str()
            .map(str::len),
        Some(64)
    );
    assert_eq!(
        original["decision_fingerprint"].as_str().map(str::len),
        Some(64)
    );
    assert_eq!(
        writer
            .call("issue_research_novelty", &request)
            .await
            .expect("查回原签发失败"),
        original,
    );
    writer
        .call("admit_research", &request)
        .await
        .expect("正式原命令受理失败");
    writer.close().await;

    let mut reader = fixture.operator();
    assert_eq!(
        reader
            .call("observe_research_novelty", &request)
            .await
            .expect("独立读取原 Novelty 失败"),
        original,
    );
    let observed = reader
        .call(
            "observe_run",
            &json!({"kind":"RESEARCH","command_id":request["command_id"]}),
        )
        .await
        .expect("无法查回本次原 Run");
    assert_eq!(observed["state"], "ACCEPTED");
    let mut wrong_scope = request.clone();
    wrong_scope["source_scope"]["start_ns"] = json!(SOURCE_START + 60_000_000_000);
    let mismatch = reader
        .call("observe_research_novelty", &wrong_scope)
        .await
        .expect_err("原 Novelty 不得由改变后的行情范围查回");
    assert_eq!(mismatch["code"], "CONFLICT");
    reader.close().await;
}

pub(super) async fn rejects_incomplete_or_superseded_cut() {
    let fixture = ResearchFixture::new().await;
    let mut operator = fixture.operator();
    let first = fixture.prepare(&mut operator).await;
    let second = fixture.prepare(&mut operator).await;
    let missing = operator
        .call("admit_research", &first)
        .await
        .expect_err("缺原决定的受理必须拒绝");
    assert_eq!(missing["code"], "MISSING_EVIDENCE");
    let original = operator
        .call("issue_research_novelty", &first)
        .await
        .expect("第一条原决定签发失败");
    let other = operator
        .call("issue_research_novelty", &second)
        .await
        .expect("第二条原决定签发失败");
    assert_ne!(
        original["decision_fingerprint"],
        other["decision_fingerprint"]
    );
    operator
        .call("admit_research", &first)
        .await
        .expect("第一条原命令受理失败");
    let stale = operator
        .call("admit_research", &second)
        .await
        .expect_err("同主题切点已过期时不得受理");
    assert_eq!(stale["code"], "CONFLICT");
    let third = fixture.prepare(&mut operator).await;
    let duplicate = operator
        .call("issue_research_novelty", &third)
        .await
        .expect_err("已受理同主题后不得再次签发 ADMIT");
    assert_eq!(duplicate["code"], "CONFLICT");
    assert_eq!(
        operator
            .call("observe_research_novelty", &second)
            .await
            .expect("历史决定必须按原切点查回"),
        other,
    );
    operator.close().await;
}

async fn rejects_missing_or_legacy_qualification(operator: &mut Operator, request: &Value) {
    let root = PathBuf::from(required("ONLYALPHA_SEMANTIC_STORE_ROOT"));
    let marker = root.join("research/.onlyalpha-strategy-research-owner-extension-v1.json");
    let original = fs::read(&marker).unwrap();
    let mut legacy = parse_record(original.trim_ascii_end(), 16_384).unwrap();
    assert_eq!(
        legacy["semantic_store_id"],
        required("ONLYALPHA_POSTGRES_SEMANTIC_STORE_ID")
    );
    assert_eq!(
        legacy["file_source_extensions"][0]["enumeration_contract_version"],
        2
    );
    assert_eq!(
        legacy["file_source_extensions"][0]["family"],
        "QUALIFICATION_DECISION"
    );

    // Preserve the exact protected owner marker while exercising invalid
    // proof inputs in this isolated, serial fixture.
    let backup = root.join(format!(
        ".qualification-fixture-{}",
        unique_command().as_str()
    ));
    assert!(!backup.exists());
    fs::rename(&marker, &backup).unwrap();
    let mut restore = QualificationRestore {
        marker,
        backup,
        pending: true,
    };
    let missing = operator
        .call("issue_research_novelty", request)
        .await
        .expect_err("同语义库的 V1 profile 不具备当前 Qualification 枚举权威");
    assert_eq!(missing["code"], "NOVELTY_EXTENSION_MISSING");
    let original = json!({"kind":"RESEARCH","command_id":request["command_id"]});
    assert_eq!(
        operator.call("observe_run", &original).await.unwrap()["state"],
        "NOT_ACCEPTED",
    );
    legacy
        .as_object_mut()
        .unwrap()
        .remove("extension_fingerprint")
        .unwrap();
    legacy["file_source_extensions"][0]["enumeration_contract_version"] = json!(1);
    let hash: String = Sha256::digest(encode_record(&legacy, 16_384).unwrap())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    legacy["extension_fingerprint"] = json!(hash);
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&restore.marker)
        .unwrap();
    let mut bytes = encode_record(&legacy, 16_384).unwrap();
    bytes.push(b'\n');
    file.write_all(&bytes).unwrap();
    file.sync_all().unwrap();
    drop(file);
    assert_eq!(
        operator
            .call("issue_research_novelty", request)
            .await
            .unwrap_err()["code"],
        "CORRUPT"
    );
    assert_eq!(
        operator.call("observe_run", &original).await.unwrap()["state"],
        "NOT_ACCEPTED"
    );
    fs::rename(&restore.backup, &restore.marker).unwrap();
    restore.pending = false;
}

struct QualificationRestore {
    marker: PathBuf,
    backup: PathBuf,
    pending: bool,
}

impl Drop for QualificationRestore {
    fn drop(&mut self) {
        if self.pending
            && let Err(error) = fs::rename(&self.backup, &self.marker)
        {
            eprintln!(
                "未能恢复 Qualification 扩展原件 {}: {error}",
                self.backup.display()
            );
        }
    }
}

pub(super) async fn concurrent_duplicate_replays_original_receipt() {
    let fixture = ResearchFixture::new().await;
    let mut writer = fixture.operator();
    let request = fixture.prepare(&mut writer).await;
    writer
        .call("issue_research_novelty", &request)
        .await
        .unwrap();
    let (mut client, connection) = timeout(WAIT, isolated_config().connect(NoTls))
        .await
        .expect("等待原命令屏障连接超时")
        .expect("无法连接隔离 PostgreSQL 原命令屏障");
    let driver = tokio::spawn(connection);
    let barrier = client.transaction().await.expect("无法启动原命令屏障事务");
    let lock = format!(
        "onlyalpha.product-command:{}",
        request["command_id"].as_str().unwrap()
    );
    barrier
        .query_one(
            "SELECT pg_advisory_xact_lock(hashtextextended($1,0))",
            &[&lock],
        )
        .await
        .expect("无法持有原命令屏障");
    let first = writer.send("admit_research", &request).await;
    let second = writer.send("admit_research", &request).await;
    // Check the actual server barrier before allowing either submitted call to
    // complete. Durable outcomes are read from the public Backend responses.
    timeout(WAIT, async {
        let mut poll = interval(Duration::from_millis(10));
        loop {
            poll.tick().await;
            let waiting: bool = barrier
                .query_one(
                    "SELECT EXISTS (SELECT FROM pg_catalog.pg_locks
                 WHERE locktype='advisory' AND NOT granted
                   AND pg_catalog.pg_backend_pid() = ANY(pg_catalog.pg_blocking_pids(pid)))",
                    &[],
                )
                .await
                .expect("无法观察原命令锁等待")
                .get(0);
            if waiting {
                break;
            }
        }
        barrier.rollback().await.expect("无法释放原命令屏障");
    })
    .await
    .expect("Backend 未经过原命令屏障");
    drop(client);
    timeout(WAIT, driver).await.unwrap().unwrap().unwrap();
    let (observed_first, first_receipt) = writer.receive().await;
    let (observed_second, second_receipt) = writer.receive().await;
    assert!(
        (observed_first == first && observed_second == second)
            || (observed_first == second && observed_second == first)
    );
    let receipt = first_receipt.expect("同原命令的首个受理失败");
    assert_eq!(second_receipt.expect("同原命令的并发查回失败"), receipt);
    assert_eq!(receipt["command_id"], request["command_id"]);
    writer.close().await;

    let mut observer = fixture.operator();
    let lookup = json!({"kind":"RESEARCH","command_id":request["command_id"]});
    let observed = observer.call("observe_run", &lookup).await.unwrap();
    assert_eq!(observed["state"], "ACCEPTED");
    assert_eq!(observed["receipt"], receipt);
    observer.close().await;
}

pub(super) async fn rejects_identity_conflicts() {
    let fixture = ResearchFixture::new().await;
    let mut writer = fixture.operator();
    let request = fixture.prepare(&mut writer).await;
    writer
        .call("issue_research_novelty", &request)
        .await
        .unwrap();
    let receipt = writer.call("admit_research", &request).await.unwrap();

    let mut wrong_body = request.clone();
    wrong_body["forecast_bars"] = json!(2);
    let mismatch = writer
        .call("admit_research", &wrong_body)
        .await
        .unwrap_err();
    assert_eq!(mismatch["code"], "CONFLICT");
    let mut wrong_preparation = request.clone();
    wrong_preparation["preparation_command_id"] = json!(unique_command().as_str());
    let mismatch = writer
        .call("admit_research", &wrong_preparation)
        .await
        .unwrap_err();
    assert_eq!(mismatch["code"], "CONFLICT");
    assert_eq!(
        writer.call("admit_research", &request).await.unwrap(),
        receipt
    );
    writer.close().await;

    let mut observer = fixture.operator();
    let wrong_kind = json!({"kind":"BACKTEST","command_id":request["command_id"]});
    let wrong_kind_result = observer.call("observe_run", &wrong_kind).await.unwrap_err();
    assert_eq!(wrong_kind_result["code"], "DENIED");
    observer.close().await;

    let mut stranger = Operator::open(&fixture.binary, "onlyalpha-storage-unrelated-observer");
    let lookup = json!({"kind":"RESEARCH","command_id":request["command_id"]});
    let denied = stranger.call("observe_run", &lookup).await.unwrap_err();
    let unknown = json!({"kind":"RESEARCH","command_id":unique_command().as_str()});
    assert_eq!(
        stranger.call("observe_run", &unknown).await.unwrap_err(),
        denied
    );
    assert_eq!(denied["code"], "DENIED");
    stranger.close().await;
}
