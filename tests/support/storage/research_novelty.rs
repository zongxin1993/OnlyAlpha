use std::{
    fs,
    io::Write,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::Duration,
};

use onlyalpha_json::{Value, encode_record, json, parse_record};
use tokio::time::{interval, timeout};
use tokio_postgres::NoTls;

use super::{
    WAIT, factor_confirmation::publish_test_factor, isolated_config, required,
    research_dataset::import_research_sample, research_day, research_operator::Operator,
    runtime_generation::deployment, subject, unique_command,
};

const OPERATOR: &str = "onlyalpha-storage-operator";
const SOURCE_START: i64 = 1_796_140_380_000_000_000; // 15:53 UTC
const SOURCE_END: i64 = 1_796_141_100_000_000_000; // 16:05 UTC
const OBSERVATION_START: i64 = 1_796_140_560_000_000_000; // 15:56 UTC
const OBSERVATION_END: i64 = 1_796_141_160_000_000_000; // 16:06 UTC
const MANUAL_MARKER: &str = ".onlyalpha-strategy-research-owner-extension-v2.json";
const MANUAL_POLICY: &str = "strategy/qualification-policies/manual-backtest/1/manifest.json";
const MANUAL_EXTENSION: &[&str] = &["runtime-generation", "extend-manual-backtest"];

pub(super) struct ResearchFixture {
    binary: PathBuf,
    request: Value,
    pub(super) ready: Value,
    pub(super) day: Option<research_day::SealedDay>,
}

// 单日和短样本用例的独立预期只有一个原修订，不能静默忽略清单后续段。
pub(super) fn single_source(request: &Value) -> &Value {
    let [source] = request["sources"].as_array().unwrap().as_slice() else {
        panic!("本例要求研究清单恰有一份行情修订");
    };
    source
}

pub(super) fn research_pins(request: &Value) -> impl Iterator<Item = &str> {
    let sources = request["sources"].as_array().unwrap();
    assert!(!sources.is_empty());
    sources
        .iter()
        .map(|source| source["source_revision_fingerprint"].as_str().unwrap())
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
        let stage = super::Stage::start("import");
        let source = import_research_sample().await;
        drop(stage);
        assert_eq!(source["scope"]["start_ns"], SOURCE_START);
        assert_eq!(source["scope"]["end_ns"], SOURCE_END);
        Self::for_source(
            binary,
            generation,
            "Mean($close, 3)",
            &source["scope"],
            &source["revision_fingerprint"],
            OBSERVATION_START..OBSERVATION_END,
        )
        .await
    }

    pub(super) async fn for_days(
        binary: PathBuf,
        generation: String,
        sources: &Value,
    ) -> [Self; 2] {
        let mut operator = Operator::open(&binary, OPERATOR);
        let [spot, usdm] = research_day::recorded_days(&mut operator, sources).await;
        operator.close().await;
        // 只发布并构建一次。两个市场各自分配研究准备和创建命令，不能换成同名的另一修订。
        let mut first = Self::for_source(
            binary,
            generation,
            "$close",
            spot.scope(),
            spot.revision(),
            research_day::OBSERVATIONS,
        )
        .await;
        first.day = Some(spot);
        let mut request = first.request.clone();
        request["sources"] = json!([{"source_revision_fingerprint":usdm.revision(),
            "source_scope":usdm.scope()}]);
        let second = Self {
            binary: first.binary.clone(),
            request,
            ready: first.ready.clone(),
            day: Some(usdm),
        };
        [first, second]
    }

    async fn for_source(
        binary: PathBuf,
        generation: String,
        expression: &str,
        scope: &Value,
        revision: &Value,
        observations: std::ops::Range<i64>,
    ) -> Self {
        let asset_name = format!("novelty_{}", unique_command().as_str().replace('-', ""));
        let asset = json!({
            "factor_set":"onlyalpha.private",
            "factor_set_version":"1",
            "name":asset_name,
            "expression":expression,
        });
        let stage = super::Stage::start("publish");
        let factor = publish_test_factor(&subject(), &asset_name, &asset.to_string()).await;
        drop(stage);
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
        assert_eq!(ready["factor_id"], factor.factor_id());
        assert_eq!(ready["source_sha256"], factor.source_sha256());
        for key in ["parameters_fingerprint", "requested_parameters_fingerprint"] {
            assert_eq!(ready[key], super::sha256(b"{}"));
        }
        assert_eq!(
            operator
                .call("observe_factor_ready", &factor_request)
                .await
                .expect("正式 READY 查证失败"),
            ready,
        );
        operator.close().await;
        let mut request = factor_request;
        request["observations_start_ns"] = json!(observations.start);
        request["observations_end_ns"] = json!(observations.end);
        request["forecast_bars"] = json!(1);
        request["sampling"] = json!({
            "expected_block_length":5, "replicates":4096, "confidence_bps":9500,
            "seed":"a4".repeat(32)
        });
        request["sources"] = json!([{"source_revision_fingerprint":revision,"source_scope":scope}]);
        request["runtime_generation_fingerprint"] = json!(generation);
        Self {
            binary,
            request,
            ready,
            day: None,
        }
    }

    pub(super) fn source_revisions(&self) -> impl Iterator<Item = &str> {
        research_pins(&self.request)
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
        self.request_for(&json!({"command_id":unique_command().as_str(),"preparation_command_id":unique_command().as_str()}))
    }

    pub(super) fn request_for(&self, job: &Value) -> Value {
        let mut request = self.request.clone();
        request["command_id"] = job["command_id"].clone();
        request["preparation_command_id"] = job["preparation_command_id"].clone();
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

fn record(path: &Path) -> Value {
    parse_record(&fs::read(path).unwrap(), 8 * 1024 * 1024).unwrap()
}

fn fingerprint(value: &Value) -> String {
    super::sha256(&encode_record(value, 8 * 1024 * 1024).unwrap())
}

/// 从后续决定的原切点独立核对成功记录，避免错误地把空投影当作防重成功。
pub(super) fn completed_record(receipt: &Value, previous_run: &str) -> Value {
    let root = PathBuf::from(required("ONLYALPHA_SEMANTIC_STORE_ROOT")).join("research");
    let group = record(
        &root
            .join("novelty-decision-groups")
            .join(receipt["command_id"].as_str().unwrap())
            .join("group.json"),
    );
    let witness = &group["members"][0]["witness"];
    let revision = witness["projection_revision_fingerprint"].as_str().unwrap();
    let projection = record(
        &root
            .join("experiment-memory/revisions/sha256")
            .join(&revision[..2])
            .join(revision)
            .join("projection.json"),
    );
    assert_eq!(projection["revision_fingerprint"], revision);
    assert_eq!(projection["source_manifest"], witness["source_manifest"]);
    let mut matches = projection["records"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["run_id"] == previous_run);
    let result = matches.next().expect("缺少原 Run 的已完成研究引用");
    assert!(matches.next().is_none());
    result.clone()
}

async fn qualification_cut(
    client: &tokio_postgres::Client,
    root: &Path,
    request: &Value,
    decision: &Value,
) -> (i64, Vec<i64>) {
    let group = record(
        &root
            .join("novelty-decision-groups")
            .join(request["command_id"].as_str().unwrap())
            .join("group.json"),
    );
    assert_eq!(
        group["group_fingerprint"],
        decision["decision_group_fingerprint"]
    );
    assert_eq!(group["product_command_id"], request["command_id"]);
    let mut recomputed = group.clone();
    reseal(
        &mut recomputed,
        "group_fingerprint",
        Some("onlyalpha.research.novelty-decision-group-v1"),
    );
    assert_eq!(recomputed, group);
    let cuts = group["members"][0]["witness"]["source_manifest"]["cuts"]
        .as_array()
        .unwrap();
    let cut = cuts
        .iter()
        .find(|c| c["source_family"] == "QUALIFICATION_DECISION")
        .unwrap();
    assert_eq!(cut["enumeration_contract_version"], 3);
    assert_eq!(cut["source_schema_version"], 2);
    let retained = client
        .query_one(
            "SELECT frontier,canonical_document FROM public.research_source_closed_cut
         WHERE source_family='QUALIFICATION_DECISION' AND cut_fingerprint=$1 AND schema_version=1",
            &[&cut["cut_fingerprint"].as_str().unwrap()],
        )
        .await
        .unwrap();
    let frontier: i64 = retained.get(0);
    let mut doc = parse_record(retained.get::<_, &str>(1).as_bytes(), 8 * 1024 * 1024).unwrap();
    assert_eq!(
        doc.as_object_mut()
            .unwrap()
            .remove("cut_fingerprint")
            .unwrap(),
        cut["cut_fingerprint"]
    );
    assert_eq!(fingerprint(&doc), cut["cut_fingerprint"]);
    assert_eq!(doc["cut_boundary"], format!("JOURNAL_INDEX:{frontier}"));
    for family in [
        "QUALIFICATION_DECISION",
        "PRODUCT_COMMAND_ADMISSION",
        "PRODUCT_COMMAND_RECEIPT",
        "RESEARCH_RUN",
        "RESEARCH_ATTEMPT",
    ] {
        assert_eq!(
            cuts.iter().find(|c| c["source_family"] == family).unwrap()["cut_boundary"],
            doc["cut_boundary"]
        );
    }
    let rows = client.query(
        "SELECT h.event_index,h.native_locator,h.operation,h.source_row::text,q.decision_fingerprint,
                q.policy_fingerprint,q.preparation_command_id::text,q.freeze_record_fingerprint
           FROM public.research_source_history h
           LEFT JOIN public.qualification_command_admission q ON q.command_id::text=h.native_locator
          WHERE h.source_family='QUALIFICATION_DECISION' AND h.event_index <= $1 ORDER BY h.event_index",
        &[&frontier],
    ).await.unwrap();
    let entries = doc["entries"].as_array().unwrap();
    assert_eq!(entries.len(), rows.len());
    let mut indices = Vec::new();
    for (entry, row) in entries.iter().zip(rows) {
        let index: i64 = row.get(0);
        let id: &str = row.get(1);
        assert_eq!(row.get::<_, &str>(2), "INSERT");
        let source = parse_record(row.get::<_, &str>(3).as_bytes(), 16_384).unwrap();
        assert_eq!(
            source,
            json!({"schema_version":2,"command_id":id,
            "decision_fingerprint":row.get::<_,&str>(4),"policy_fingerprint":row.get::<_,&str>(5),
            "preparation_command_id":row.get::<_,&str>(6),"freeze_record_fingerprint":row.get::<_,&str>(7)})
        );
        let digest = fingerprint(&json!({"schema_version":1,"event_index":index,
            "source_family":"QUALIFICATION_DECISION","native_locator":id,"source_row":source,"operation":"INSERT"}));
        assert_eq!(
            *entry,
            json!({"locator":format!("{index:020}"),"identity":digest,"content_fingerprint":digest})
        );
        indices.push(index);
    }
    (frontier, indices)
}

fn reseal(record: &mut Value, key: &str, domain: Option<&str>) {
    record.as_object_mut().unwrap().remove(key).unwrap();
    let mut identity = record.clone();
    if let Some(domain) = domain {
        identity["domain"] = json!(domain);
    }
    record[key] = json!(fingerprint(&identity));
}

async fn rejects_changed_group(
    root: &Path,
    fixture: &ResearchFixture,
    request: &Value,
    other: &Value,
) {
    let path = |body: &Value| {
        root.join("novelty-decision-groups")
            .join(body["command_id"].as_str().unwrap())
            .join("group.json")
    };
    let marker = path(request);
    let original = record(&marker);
    let index = original["members"][0]["witness"]["source_manifest"]["cuts"]
        .as_array()
        .unwrap()
        .iter()
        .position(|cut| cut["source_family"] == "QUALIFICATION_DECISION")
        .unwrap();
    let alternate =
        record(&path(other))["members"][0]["witness"]["source_manifest"]["cuts"][index].clone();
    assert_ne!(
        original["members"][0]["witness"]["source_manifest"]["cuts"][index],
        alternate
    );
    let backup = root
        .parent()
        .unwrap()
        .join(format!(".group-{}", unique_command().as_str()));
    fs::rename(&marker, &backup).unwrap();
    let restore = QualificationRestore {
        marker,
        backup,
        pending: true,
    };
    for change in ["enum1", "enum2", "crossed", "truncated", "subject"] {
        let mut changed = original.clone();
        let member = &mut changed["members"][0];
        let witness = &mut member["witness"];
        let manifest = &mut witness["source_manifest"];
        match change {
            "enum1" => manifest["cuts"][index]["enumeration_contract_version"] = json!(1),
            "enum2" => manifest["cuts"][index]["enumeration_contract_version"] = json!(2),
            "crossed" => manifest["cuts"][index] = alternate.clone(),
            "truncated" => {
                manifest["cuts"].as_array_mut().unwrap().remove(index);
            }
            "subject" => {}
            _ => unreachable!(),
        }
        reseal(manifest, "manifest_fingerprint", None);
        if change == "subject" {
            witness["subject"]["product_command_id"] = other["command_id"].clone();
        }
        reseal(
            witness,
            "witness_fingerprint",
            Some("onlyalpha.research.novelty-decision-witness-v2"),
        );
        member["decision"]["witness_fingerprint"] =
            member["witness"]["witness_fingerprint"].clone();
        reseal(
            &mut member["decision"],
            "decision_fingerprint",
            Some("onlyalpha.research.novelty-decision-v2"),
        );
        reseal(
            &mut changed,
            "group_fingerprint",
            Some("onlyalpha.research.novelty-decision-group-v1"),
        );
        let mut file = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o400)
            .open(&restore.marker)
            .unwrap();
        file.write_all(&encode_record(&changed, 8 * 1024 * 1024).unwrap())
            .unwrap();
        file.sync_all().unwrap();
        drop(file);
        let mut reader = fixture.operator();
        let expected = if change == "subject" {
            "CONFLICT"
        } else {
            "CORRUPT"
        };
        for operation in ["observe_research_novelty", "issue_research_novelty"] {
            assert_eq!(
                reader.call(operation, request).await.unwrap_err()["code"],
                expected,
                "{change}"
            );
        }
        let run = json!({"kind":"RESEARCH","command_id":request["command_id"]});
        assert_eq!(
            reader.call("observe_run", &run).await.unwrap()["state"],
            "NOT_ACCEPTED"
        );
        reader.close().await;
        assert_eq!(record(&restore.marker), changed);
        fs::remove_file(&restore.marker).unwrap();
    }
    drop(restore);
    assert_eq!(record(&path(request)), original);
}

const DECISION_DIRS: [&str; 4] = [
    "qualification-decisions",
    "strategy/qualification-decisions",
    "novelty-decision-groups",
    "novelty-decisions",
];

include!("../../issue/test_storage_research_novelty.rs");

async fn install_manual(root: &Path, binary: &Path) {
    let _stage = super::Stage::start("install");
    use super::admission_recovery::interrupt_manual_extension;
    assert!(
        !root.join(MANUAL_MARKER).try_exists().unwrap(),
        "首次安装需要已停写的 V1 配对环境"
    );
    let policy = root.join(MANUAL_POLICY);
    assert!(!policy.try_exists().unwrap(), "首次安装前不应存在手工政策");
    let v1 = root.join(".onlyalpha-strategy-research-owner-extension-v1.json");
    let backup = root
        .parent()
        .unwrap()
        .join(format!(".uncommitted-{}", unique_command().as_str()));
    fs::rename(&v1, &backup).unwrap();
    let restore = QualificationRestore {
        marker: v1,
        backup,
        pending: true,
    };
    assert!(deployment(binary, MANUAL_EXTENSION).is_err());
    drop(restore);
    assert!(!policy.exists());
    for directory in DECISION_DIRS {
        let unsupported = root.join(directory).join(unique_command().as_str());
        fs::create_dir(&unsupported).unwrap();
        let refused = deployment(binary, MANUAL_EXTENSION);
        fs::remove_dir(unsupported).unwrap();
        assert!(refused.is_err());
        assert!(!policy.exists());
    }
    interrupt_manual_extension(binary, false).await;
    let original = fs::read(&policy).expect("断线后应保留已同步的原政策");
    assert!(!root.join(MANUAL_MARKER).exists());
    deployment(binary, &["runtime-generation", "extend-strategy-research"]).unwrap();
    assert!(!root.join(MANUAL_MARKER).exists());
    interrupt_manual_extension(binary, true).await;
    assert!(root.join(MANUAL_MARKER).is_file());
    assert_eq!(fs::read(policy).unwrap(), original);
    verify_extension_reentry(root, binary);
}

pub(super) async fn rechecks_manual_decision_history() {
    let root = PathBuf::from(required("ONLYALPHA_SEMANTIC_STORE_ROOT")).join("research");
    let binary = PathBuf::from(required("ONLYALPHA_LINUX_RESEARCH_BIN_A"));
    install_manual(&root, &binary).await;
    let fixture = ResearchFixture::new().await;
    let mut writer = fixture.operator();
    let before = fixture.prepare(&mut writer).await;
    let during = fixture.prepare(&mut writer).await;
    let after = fixture.prepare(&mut writer).await;
    let first = writer
        .call("issue_research_novelty", &before)
        .await
        .unwrap();
    writer.close().await;
    // There are no manual qualifications yet. This read can only be for the
    // research command's own published factor on its admission connection.
    rejects_missing_admission_input(
        &fixture,
        &before,
        b"FROM public.private_factor_revision WHERE revision_fingerprint=$1",
    )
    .await;
    let marker = root.join(MANUAL_MARKER);
    let backup = root
        .parent()
        .unwrap()
        .join(format!(".empty-cut-{}", unique_command().as_str()));
    fs::rename(&marker, &backup).unwrap();
    let restore = QualificationRestore {
        marker,
        backup,
        pending: true,
    };
    assert!(deployment(&binary, MANUAL_EXTENSION).is_err());
    assert!(!restore.marker.exists());
    drop(restore);
    let manual = super::backtest_preparation::accepted_manual().await;
    let mut writer = fixture.operator();
    let advance = writer.send("advance_backtest_preparation", &manual).await;
    let capture = writer.send("issue_research_novelty", &during).await;
    let mut replies = std::collections::BTreeMap::new();
    for _ in 0..2 {
        let (id, result) = writer.receive().await;
        assert!(replies.insert(id, result.unwrap()).is_none());
    }
    let ready = &replies[&advance];
    assert_eq!(ready["state"], "READY");
    assert_eq!(
        ready["preparation_command_id"],
        manual["preparation_command_id"]
    );
    let last = writer.call("issue_research_novelty", &after).await.unwrap();
    writer.close().await;
    let (client, connection) = isolated_config().connect(NoTls).await.unwrap();
    let driver = tokio::spawn(connection);
    let event: i64 = client
        .query_one(
            "SELECT event_index FROM public.research_source_history
         WHERE source_family='QUALIFICATION_DECISION' AND native_locator=$1
           AND source_row->>'decision_fingerprint'=$2 AND source_row->>'preparation_command_id'=$3",
            &[
                &ready["outputs"]["qualification_command_id"]
                    .as_str()
                    .unwrap(),
                &ready["outputs"]["qualification_decision_fingerprint"]
                    .as_str()
                    .unwrap(),
                &manual["preparation_command_id"].as_str().unwrap(),
            ],
        )
        .await
        .unwrap()
        .get(0);
    let (left, earlier) = qualification_cut(&client, &root, &before, &first).await;
    let (boundary, concurrent) =
        qualification_cut(&client, &root, &during, &replies[&capture]).await;
    let (right, later) = qualification_cut(&client, &root, &after, &last).await;
    assert!(left < event && event <= right && left <= boundary && boundary <= right);
    assert!(earlier.is_empty());
    assert!(!earlier.contains(&event));
    assert_eq!(later.iter().filter(|&&e| e == event).count(), 1);
    assert_eq!(concurrent, if boundary < event { earlier } else { later });
    drop(client);
    driver.await.unwrap().unwrap();
    rejects_changed_group(&root, &fixture, &after, &before).await;
    rejects_manual_replacement(&root, &fixture, &before, &after).await;
    // The grant is new to the first cut and already in the last cut's prefix.
    // Both admissions must reopen its validation in their own transaction.
    for request in [&before, &after] {
        rejects_missing_admission_input(
            &fixture,
            request,
            b"SELECT validation_payload,producer_payload FROM public.strategy_validation_publication",
        )
        .await;
    }
    for (request, expected) in [
        (&before, &first),
        (&during, &replies[&capture]),
        (&after, &last),
    ] {
        let mut reader = fixture.operator();
        assert_eq!(
            reader
                .call("observe_research_novelty", request)
                .await
                .unwrap(),
            *expected
        );
        reader.close().await;
    }
    for read in [
        &b"FROM public.research_source_history WHERE event_index <= $1 ORDER BY event_index"[..],
        b"FROM public.qualification_command_admission WHERE command_id=",
    ] {
        let (settings, missing, proxy) = super::admission_recovery::missing_read(read).await;
        let program = binary.clone();
        let result = tokio::task::spawn_blocking(move || {
            std::process::Command::new(program)
                .args(MANUAL_EXTENSION)
                .env("ONLYALPHA_OPERATOR_SUBJECT_ID", OPERATOR)
                .envs(settings)
                .output()
                .unwrap()
        })
        .await
        .unwrap();
        timeout(WAIT, missing)
            .await
            .unwrap()
            .expect("原件读取必须命中缺证故障");
        assert_eq!(result.status.code(), Some(1));
        proxy.abort();
        assert!(proxy.await.unwrap_err().is_cancelled());
        deployment(&binary, MANUAL_EXTENSION).unwrap();
    }
}

async fn rejects_missing_admission_input(
    fixture: &ResearchFixture,
    request: &Value,
    query: &'static [u8],
) {
    let (settings, missing, proxy) = super::admission_recovery::missing_read(query).await;
    let mut writer = fixture.operator_through(settings);
    let result = writer.call("admit_research", request).await;
    timeout(WAIT, missing)
        .await
        .unwrap()
        .expect("受理事务未读取指定原件");
    assert_eq!(result.unwrap_err()["code"], "MISSING_EVIDENCE");
    writer.close().await;
    proxy.abort();
    assert!(proxy.await.unwrap_err().is_cancelled());

    let mut reader = fixture.operator();
    let lookup = json!({"kind":"RESEARCH","command_id":request["command_id"]});
    let observed = reader.call("observe_run", &lookup).await.unwrap();
    assert_eq!(observed["state"], "NOT_ACCEPTED");
    reader.close().await;
}

async fn rejects_manual_replacement(
    root: &Path,
    fixture: &ResearchFixture,
    before: &Value,
    after: &Value,
) {
    let mut writer = fixture.operator();
    let fresh = fixture.prepare(&mut writer).await;
    writer.close().await;
    for (file, field, value) in [
        (
            MANUAL_MARKER,
            "semantic_store_id",
            json!(unique_command().as_str()),
        ),
        (MANUAL_POLICY, "gate", json!("RESEARCH_TO_BACKTEST")),
    ] {
        let marker = root.join(file);
        let mut changed = record(&marker);
        let backup = root
            .parent()
            .unwrap()
            .join(format!(".manual-{}", unique_command().as_str()));
        fs::rename(&marker, &backup).unwrap();
        let restore = QualificationRestore {
            marker,
            backup,
            pending: true,
        };
        for replaced in [false, true] {
            if replaced {
                changed[field] = value.clone();
                let key = if file == MANUAL_MARKER {
                    "extension_fingerprint"
                } else {
                    "policy_fingerprint"
                };
                changed.as_object_mut().unwrap().remove(key).unwrap();
                let mut identity = changed.clone();
                if file == MANUAL_POLICY {
                    identity["domain"] = json!("onlyalpha.strategy.qualification-policy");
                }
                changed[key] = json!(fingerprint(&identity));
                let mut output = fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o400)
                    .open(&restore.marker)
                    .unwrap();
                output
                    .write_all(&encode_record(&changed, 16_384).unwrap())
                    .unwrap();
                output.sync_all().unwrap();
            }
            assert!(
                deployment(&fixture.binary, MANUAL_EXTENSION).is_err(),
                "已发布的扩展禁止补造"
            );
            deployment(
                &fixture.binary,
                &["runtime-generation", "extend-strategy-research"],
            )
            .unwrap();
            assert_eq!(restore.marker.exists(), replaced);
            let mut reader = fixture.operator();
            for request in [before, after] {
                assert!(
                    reader
                        .call("observe_research_novelty", request)
                        .await
                        .is_err()
                );
            }
            assert!(reader.call("issue_research_novelty", &fresh).await.is_err());
            assert!(reader.call("admit_research", before).await.is_err());
            assert_eq!(
                reader
                    .call(
                        "observe_run",
                        &json!({"kind":"RESEARCH","command_id":before["command_id"]})
                    )
                    .await
                    .unwrap()["state"],
                "NOT_ACCEPTED"
            );
            reader.close().await;
        }
        drop(restore);
    }
    verify_extension_reentry(root, &fixture.binary);
}

fn verify_extension_reentry(root: &Path, binary: &Path) {
    let original = [
        ".onlyalpha-factor-research-owner-profile.json",
        ".onlyalpha-strategy-research-owner-extension-v1.json",
        ".onlyalpha-semantic-store.json",
        "strategy/qualification-policies/experimental-backtest/1/manifest.json",
        "strategy/qualification-policies/experimental-sim/1/manifest.json",
    ];
    let snapshot = |name: &str| {
        let path = root.join(name);
        (fs::metadata(&path).unwrap().ino(), fs::read(path).unwrap())
    };
    let previous = original.map(snapshot);
    let deployed = deployment(binary, MANUAL_EXTENSION).unwrap();
    assert_eq!(
        deployed["owner_extension"],
        "ONLYALPHA_STRATEGY_RESEARCH_OWNER_EXTENSION_V2"
    );
    let manual = [MANUAL_MARKER, MANUAL_POLICY].map(snapshot);
    let marker = record(&root.join(MANUAL_MARKER));
    let policy = record(&root.join(MANUAL_POLICY));
    assert_eq!(
        marker["semantic_store_id"],
        required("ONLYALPHA_POSTGRES_SEMANTIC_STORE_ID")
    );
    assert_eq!(marker["policy_fingerprint"], policy["policy_fingerprint"]);
    assert_eq!(
        marker["v1_extension_fingerprint"],
        record(&root.join(original[1]))["extension_fingerprint"]
    );
    assert_eq!(policy["policy_id"], "manual-backtest");
    assert_eq!(
        policy["criteria"],
        json!([{"criterion_id":"execution-validation-passed",
        "evidence_kind":"STRATEGY_VALIDATION","metric":"strategy.execution_validation_passed",
        "comparison":"EQ","threshold":"1"}])
    );
    assert_eq!(deployment(binary, MANUAL_EXTENSION).unwrap(), deployed);
    deployment(binary, &["runtime-generation", "extend-strategy-research"]).unwrap();
    assert_eq!(original.map(snapshot), previous);
    assert_eq!([MANUAL_MARKER, MANUAL_POLICY].map(snapshot), manual);
}

async fn rejects_unreadable_research_inputs(fixture: &ResearchFixture, request: &Value) {
    use super::research_dataset::fault::frozen::{INPUT_FAILURES, InputCopy};

    let command = request["command_id"].as_str().unwrap();
    let run = super::derived_run("RESEARCH", command);
    let lookup = json!({"kind":"RESEARCH", "command_id":command});
    let preparation = json!({"preparation_command_id":request["preparation_command_id"]});
    let mut reader = fixture.operator();
    let ready = reader
        .call("observe_research_preparation", &preparation)
        .await
        .unwrap();
    assert_eq!(ready["state"], "READY");
    let mut copy = InputCopy::new(ready["outputs"]["materialization_id"].as_str().unwrap());
    let mut writer = Operator::spawn(
        std::process::Command::new(&fixture.binary)
            .env("ONLYALPHA_SEMANTIC_STORE_ROOT", &copy.root),
        OPERATOR,
    );
    let (mut client, connection) = timeout(WAIT, isolated_config().connect(NoTls))
        .await
        .unwrap()
        .unwrap();
    let driver = tokio::spawn(connection);
    for (fault, code, _) in INPUT_FAILURES {
        copy.inject(fault);
        let error = writer.call("admit_research", request).await.unwrap_err();
        assert_eq!(error["code"], code, "{fault:?}");
        assert_eq!(
            reader.call("observe_run", &lookup).await.unwrap()["state"],
            "NOT_ACCEPTED"
        );
        assert_eq!(
            reader
                .call("observe_research_preparation", &preparation)
                .await
                .unwrap(),
            ready
        );
        let tx = client.transaction().await.unwrap();
        tx.batch_execute("SET LOCAL ROLE onlyalpha_job_reader")
            .await
            .unwrap();
        let absent = tx.query_one(
            "SELECT NOT EXISTS(SELECT FROM public.research_run WHERE run_id=$1::text::uuid)
                AND NOT EXISTS(SELECT FROM public.research_run_attempt WHERE run_id=$1::text::uuid)
                AND NOT EXISTS(SELECT FROM public.job_frozen_binding WHERE job_kind='RESEARCH' AND run_id=$1::text::uuid)
                AND NOT EXISTS(SELECT FROM public.job_publication WHERE job_kind='RESEARCH' AND run_id=$1::text::uuid)
                AND NOT EXISTS(SELECT FROM public.job_result_member WHERE job_kind='RESEARCH' AND run_id=$1::text::uuid)",
            &[&run],
        ).await.unwrap();
        assert!(absent.get::<_, bool>(0), "{fault:?}");
        tx.rollback().await.unwrap();
    }
    drop(client);
    timeout(WAIT, driver).await.unwrap().unwrap().unwrap();
    writer.close().await;
    reader.close().await;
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
    writer.close().await;
    rejects_unreadable_research_inputs(&fixture, &request).await;
    let mut writer = fixture.operator();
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
    wrong_scope["sources"][0]["source_scope"]["start_ns"] = json!(SOURCE_START + 60_000_000_000);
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
    let hash = super::sha256(&encode_record(&legacy, 16_384).unwrap());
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

pub(super) fn hide_manual_policy() -> impl Drop {
    let root = PathBuf::from(required("ONLYALPHA_SEMANTIC_STORE_ROOT"));
    let marker = root.join("research").join(MANUAL_POLICY);
    let backup = root.join(format!(".original-policy-{}", unique_command().as_str()));
    assert!(!backup.exists());
    fs::rename(&marker, &backup).unwrap();
    QualificationRestore {
        marker,
        backup,
        pending: true,
    }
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
    wrong_body["sampling"]["seed"] = json!("b3".repeat(32));
    let mismatch = writer
        .call("admit_research", &wrong_body)
        .await
        .unwrap_err();
    assert_eq!(mismatch["code"], "CONFLICT");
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
