//! Real preparations, proofs and reservation consumption on the admission
//! namespace. The separate first-execution case owns all Worker calls.

use super::{
    ACTOR, Operator, Value, deployment_read, fixture, json, new_id, private_strategy, request,
    required,
};
use crate::{
    admission_recovery::interrupt_backtest_operation,
    isolated_config,
    runtime_generation::{GenerationRestore, binary},
};
use onlyalpha_json::{encode_record, parse_record};
use sha2::{Digest, Sha256};
use tokio_postgres::NoTls;

const ADVANCE: &str = "advance_backtest_preparation";
const READ: &str = "read_backtest_preparation";
const CONFIRM: &str = "admit_backtest";
const CANCEL: &str = "cancel_backtest_preparation";
const BOUND_SQL: &[u8] = b"/* BACKTEST_WORK_BOUND */ UPDATE public.research_preparation";

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|n| format!("{n:02x}"))
        .collect()
}

fn operator() -> Operator {
    Operator::open(&binary("A"), ACTOR)
}

fn command(req: &Value) -> &Value {
    &req["input"]["backtest_command_id"]
}

fn confirmation(req: &Value, ready: &Value) -> Value {
    json!({"preparation_command_id":req["preparation_command_id"],
        "command_id":command(req),"preparation_fingerprint":ready["preparation_fingerprint"]})
}

fn cancellation(req: &Value) -> Value {
    json!({"preparation_command_id":req["preparation_command_id"],
        "command_id":command(req),"cancellation_command_id":new_id()})
}

async fn observe(writer: &mut Operator, req: &Value) -> Value {
    writer
        .call(
            "observe_run",
            &json!({"kind":"BACKTEST","command_id":command(req)}),
        )
        .await
        .unwrap()
}

async fn accepted(origin: &Value, source: &str) -> (Value, Value, Value) {
    accept_window(origin, fixture(), source, 1440, None).await
}

async fn accept_window(
    origin: &Value,
    config: Value,
    source: &str,
    bars: usize,
    diagnostic: Option<(&crate::attempt::Queue, &Value, &Value)>,
) -> (Value, Value, Value) {
    let generation = required("ONLYALPHA_STORAGE_TEST_RUNTIME_GENERATION");
    let release = deployment_read(&binary("A"), &config["release_a"]);
    assert_eq!(release["schema_version"], 3, "需要实际签发的 V3 发布清单");
    assert_eq!(release["runtime_generation_fingerprint"], generation);
    assert_eq!(release["release_manifest_fingerprint"], config["release_a"]);
    let selected = &config["sources"][source];
    assert!(selected.is_object(), "缺少已授权来源 {source}");
    let mut original = request(origin, selected, &generation, &config["release_a"]);
    if let Some((queue, job, other)) = diagnostic {
        original["preparation_command_id"] = job["preparation_command_id"].clone();
        original["input"]["backtest_command_id"] = job["command_id"].clone();
        queue
            .reject_outside_scope("prepare_backtest", &original, other)
            .await;
    }
    let mut writer = operator();
    let receipt = writer.call("prepare_backtest", &original).await.unwrap();
    assert_eq!(receipt["command_id"], original["preparation_command_id"]);
    assert_eq!(
        observe(&mut writer, &original).await["state"],
        "NOT_ACCEPTED"
    );
    let mut advance = original.clone();
    if original["input"]["schema_version"] == 2 {
        for field in [
            "market_data_revision_fingerprint",
            "bar_semantic",
            "start_ns",
            "end_ns",
        ] {
            let bound = &config["cuts"][source][field];
            assert!(!bound.is_null(), "缺少原验柱参数 {source}.{field}");
            advance[field] = bound.clone();
        }
    }
    let checked = writer
        .call("validate_backtest_input", &advance)
        .await
        .unwrap();
    assert_eq!(checked["release_manifest_fingerprint"], config["release_a"]);
    assert_eq!(checked["bar_count"], bars);
    assert_eq!(checked["bar_fact_ids"].as_array().unwrap().len(), bars);
    assert_eq!(checked["rule_validation"]["bar_count"], bars);
    crate::market_rule_fixture::assert_validated(&checked["rule_validation"], &release);
    writer.close().await;
    (original, advance, receipt)
}

pub(crate) async fn accepted_manual() -> Value {
    let origin = private_strategy(&binary("A"), ACTOR).await;
    let (request, advance, _) = accepted(&origin, "recorded_a").await;
    assert_eq!(advance, request);
    request
}

fn assert_ready(req: &Value, ready: &Value) {
    assert_eq!(ready["state"], "READY");
    assert_eq!(
        ready["preparation_command_id"],
        req["preparation_command_id"]
    );
    let outputs = &ready["outputs"];
    for pin in [
        &ready["preparation_fingerprint"],
        &outputs["strategy_fingerprint"],
        &outputs["validation_fingerprint"],
        &outputs["freeze_record_fingerprint"],
        &outputs["qualification_decision_fingerprint"],
        &outputs["promotion_fingerprint"],
    ] {
        let pin = pin.as_str().expect("READY 缺少原件身份");
        assert_eq!(pin.len(), 64);
        assert!(
            pin.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        );
    }
    assert!(outputs["runtime_work_binding"].is_object());
    for id in [
        &outputs["qualification_command_id"],
        &outputs["grant_preparation_command_id"],
    ] {
        onlyalpha::admission::CommandId::parse(id.as_str().unwrap()).unwrap();
    }
}

async fn advance(req: &Value, selection: &Value) -> Value {
    let mut writer = operator();
    let ready = writer
        .call(ADVANCE, selection)
        .await
        .expect("原准备执行验证失败");
    assert_ready(req, &ready);
    assert_eq!(observe(&mut writer, req).await["state"], "NOT_ACCEPTED");
    writer.close().await;
    let mut reader = operator();
    assert_eq!(reader.call(READ, req).await.unwrap(), ready);
    assert_eq!(reader.call(ADVANCE, selection).await.unwrap(), ready);
    reader.close().await;
    ready
}

pub(crate) async fn ready_manual() -> (Value, Value) {
    let req = accepted_manual().await;
    let ready = advance(&req, &req).await;
    (req, ready)
}

/// Uses the original 2/3 strategy and the 15:53–16:05 UTC reference window.
/// The first open of 60844.09 with 2 bps slippage gives 0.60856258818 USDT, below NOTIONAL 5.
/// This quantity is valid at preparation and only the mandatory performance
/// benchmark at finish can turn the missing quote into a Run rejection.
pub(crate) async fn ready_below_notional() -> (Value, Value) {
    ready_window("0.00001", None).await
}

pub(crate) async fn ready_completion(
    diagnostic: Option<(&crate::attempt::Queue, &Value, &Value)>,
) -> (Value, Value) {
    ready_window("0.01", diagnostic).await
}

async fn ready_window(
    quantity: &str,
    diagnostic: Option<(&crate::attempt::Queue, &Value, &Value)>,
) -> (Value, Value) {
    let origin = super::private_strategy_with_quantity(&binary("A"), ACTOR, quantity).await;
    let mut config = fixture();
    crate::market_rule_fixture::select_subwindow(&mut config["sources"]["recorded_a"]);
    let (req, selection, _) = accept_window(&origin, config, "recorded_a", 12, diagnostic).await;
    assert_eq!(selection, req);
    let ready = advance(&req, &selection).await;
    (req, ready)
}

pub(crate) async fn confirm_manual(req: &Value, ready: &Value) -> Value {
    assert_ready(req, ready);
    let mut writer = operator();
    let body = confirmation(req, ready);
    let receipt = writer.call(CONFIRM, &body).await.expect("原预约确认失败");
    assert_eq!(receipt["command_id"], command(req).clone());
    onlyalpha::admission::CommandId::parse(receipt["run_id"].as_str().unwrap()).unwrap();
    writer.close().await;
    let mut reader = operator();
    let observed = observe(&mut reader, req).await;
    assert_eq!(observed["state"], "ACCEPTED");
    assert_eq!(observed["receipt"], receipt);
    assert_eq!(reader.call(CONFIRM, &body).await.unwrap(), receipt);
    reader.close().await;
    receipt
}

pub(crate) async fn cancel_manual(receipt: &Value) {
    let mut writer = operator();
    let body = json!({"command_id":receipt["command_id"]});
    assert_eq!(
        writer.call("cancel_backtest", &body).await.unwrap(),
        json!({"command_id":receipt["command_id"],"cancellation_recorded":true})
    );
    writer.close().await;
}

/// Check both the original grant and the new preparation-specific Freeze.
/// Neither a stored fingerprint nor a READY reply alone proves the relation.
async fn verify_chain(req: &Value, ready: &Value) {
    let (mut client, driver) = isolated_config().connect(NoTls).await.unwrap();
    let driver = tokio::spawn(driver);
    let outputs = &ready["outputs"];
    let row=client.query_one(
        "SELECT v.validation_fingerprint,f.freeze_record_fingerprint,f.strategy_fingerprint,
                p.promotion_record_fingerprint,q.command_id::text,q.decision_fingerprint,
                q.preparation_command_id::text,q.policy_payload,q.decision_payload,
                (SELECT count(*) FROM public.strategy_promotion_record x WHERE x.strategy_fingerprint=f.strategy_fingerprint),
                v.validation_payload,v.producer_payload,s.definition_payload,g.strategy_validation_fingerprint,s.source_payload
           FROM public.strategy_validation_publication v
           JOIN public.strategy_freeze_record f ON f.preparation_command_id=v.preparation_command_id
                AND f.strategy_validation_fingerprint=v.validation_fingerprint
           JOIN public.strategy_catalog s ON s.strategy_fingerprint=f.strategy_fingerprint
           JOIN public.strategy_promotion_record p ON p.strategy_fingerprint=f.strategy_fingerprint
           JOIN public.qualification_command_admission q ON q.decision_fingerprint=p.qualification_decision_fingerprint
                AND q.subject_strategy_fingerprint=p.strategy_fingerprint
           JOIN public.strategy_freeze_record g ON g.preparation_command_id=q.preparation_command_id
                AND g.freeze_record_fingerprint=q.freeze_record_fingerprint AND g.strategy_fingerprint=f.strategy_fingerprint
          WHERE v.preparation_command_id=$1::text::uuid AND f.actor=$2 AND p.actor=$2
            AND f.schema_version=5 AND f.origin_kind='MANUAL_BACKTEST'
            AND f.research_result_fingerprint IS NULL AND f.candidate_fingerprint IS NULL
            AND f.admission_evidence_fingerprint IS NULL AND f.equivalence_evidence_fingerprints IS NULL
            AND f.research_execution_evidence_fingerprints IS NULL
            AND p.schema_version=3 AND p.from_stage='FROZEN' AND p.to_stage='BACKTEST'
            AND p.decision='APPROVED' AND p.origin->>'kind'='MANUAL_BACKTEST'
            AND p.origin->>'strategy_validation_fingerprint'=g.strategy_validation_fingerprint
            AND g.strategy_validation_fingerprint=ANY(p.evidence_fingerprints)
            AND q.decision_fingerprint=ANY(p.evidence_fingerprints)
            AND q.state='COMPLETED' AND q.schema_version=2 AND q.policy_id='manual-backtest' AND q.policy_version='1'",
        &[&req["preparation_command_id"].as_str().unwrap(),&ACTOR],
    ).await.unwrap();
    for (index, key) in [
        "validation_fingerprint",
        "freeze_record_fingerprint",
        "strategy_fingerprint",
        "promotion_fingerprint",
        "qualification_command_id",
        "qualification_decision_fingerprint",
        "grant_preparation_command_id",
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(outputs[key], row.get::<_, &str>(index), "{key}");
    }
    let policy = parse_record(row.get::<_, &str>(7).as_bytes(), 262144).unwrap();
    let deployed = std::path::PathBuf::from(required("ONLYALPHA_SEMANTIC_STORE_ROOT"))
        .join("research/strategy/qualification-policies/manual-backtest/1/manifest.json");
    assert_eq!(
        policy,
        parse_record(&std::fs::read(deployed).unwrap(), 262144).unwrap()
    );
    let bytes = row.get::<_, &str>(8).as_bytes();
    let decision = parse_record(bytes, 262144).unwrap();
    assert_eq!(encode_record(&decision, 262144).unwrap(), bytes);
    assert_eq!(decision["result"], "APPROVED");
    assert_eq!(
        decision["criteria"],
        json!([{"criterion_id":"execution-validation-passed",
        "evidence_kind":"STRATEGY_VALIDATION","metric":"strategy.execution_validation_passed",
        "comparison":"EQ","threshold":"1","value":"1","result":"PASS"}])
    );
    assert_eq!(decision["policy_fingerprint"], policy["policy_fingerprint"]);
    assert_eq!(
        decision["strategy_fingerprint"],
        outputs["strategy_fingerprint"]
    );
    assert_eq!(decision["evidence"][0]["kind"], "STRATEGY_VALIDATION");
    assert_eq!(
        decision["evidence"][0]["preparation_command_id"],
        outputs["grant_preparation_command_id"]
    );
    assert_eq!(
        sha256(bytes),
        outputs["qualification_decision_fingerprint"]
            .as_str()
            .unwrap()
    );
    assert_eq!(row.get::<_, i64>(9), 1);
    let original = |column: usize| {
        let bytes = row.get::<_, &str>(column).as_bytes();
        let record = parse_record(bytes, 262144).unwrap();
        assert_eq!(encode_record(&record, 262144).unwrap(), bytes);
        record
    };
    let validation = original(10);
    let producer = original(11);
    let definition = original(12);
    let granted_validation = row.get::<_, &str>(13);
    let source = original(14);
    assert_eq!(
        sha256(row.get::<_, &str>(10).as_bytes()),
        row.get::<_, &str>(0)
    );
    assert_eq!(
        sha256(row.get::<_, &str>(12).as_bytes()),
        row.get::<_, &str>(2)
    );
    assert_eq!(
        validation["preparation_command_id"],
        req["preparation_command_id"]
    );
    assert_eq!(
        validation["runtime_work_binding"],
        outputs["runtime_work_binding"]
    );
    assert_eq!(validation["result"]["observations"], 1440);
    assert_eq!(validation["result"]["complete_rows"], 1438);
    assert_eq!(validation["result"]["minimum_observations"], json!([2, 3]));
    let material = &validation["material"];
    assert_eq!(material["dataset"]["selection"], outputs["source"]);
    assert_eq!(
        material["dataset"]["bars_fingerprint"],
        material["rule_validation"]["bars_sha256"]
    );
    let manifest = material["strategy"]["artifact_manifest"]
        .as_str()
        .unwrap()
        .as_bytes();
    assert_eq!(definition["artifact_sha256"], sha256(manifest));
    assert_eq!(producer["scope"], outputs["producer"]);
    assert_eq!(
        producer["validation_fingerprint"],
        outputs["validation_fingerprint"]
    );
    assert_eq!(producer["reaped"], true);
    assert_eq!(producer["exit_code"], 0);
    assert_eq!(
        producer["content_sha256"],
        sha256(&encode_record(&validation["result"], 262144).unwrap())
    );
    assert_eq!(
        decision["evidence"][0]["validation_fingerprint"],
        granted_validation
    );
    assert_eq!(source["validation_fingerprint"], granted_validation);
    assert_eq!(
        outputs["validation_fingerprint"] == granted_validation,
        req["preparation_command_id"] == outputs["grant_preparation_command_id"]
    );
    // Existing control UPDATE rights for legacy PREPARED decisions must not
    // admit even a no-op write to the actual completed manual decision.
    let tx = client.transaction().await.unwrap();
    let rejected = tx
        .execute(
            "UPDATE public.qualification_command_admission SET state=state
        WHERE command_id=$1::text::uuid",
            &[&row.get::<_, &str>(4)],
        )
        .await
        .unwrap_err();
    assert_eq!(
        rejected.as_db_error().unwrap().message(),
        "MANUAL_DECISION_IMMUTABLE"
    );
    tx.rollback().await.unwrap();
    drop(client);
    driver.await.unwrap().unwrap();
}

async fn effects() -> Vec<i64> {
    let (client, driver) = isolated_config().connect(NoTls).await.unwrap();
    let driver = tokio::spawn(driver);
    let row = client
        .query_one(
            "SELECT (SELECT count(*) FROM public.strategy_validation_publication),
                (SELECT count(*) FROM public.strategy_freeze_record),
                (SELECT count(*) FROM public.qualification_command_admission),
                (SELECT count(*) FROM public.strategy_promotion_record),
                (SELECT count(*) FROM public.backtest_run),
                (SELECT count(*) FROM public.backtest_run_attempt),
                (SELECT count(*) FROM public.research_run)",
            &[],
        )
        .await
        .unwrap();
    drop(client);
    driver.await.unwrap().unwrap();
    (0..row.len()).map(|n| row.get(n)).collect()
}

async fn reject_without_effects(writer: &mut Operator, operation: &str, body: &Value) {
    let before = effects().await;
    writer
        .call(operation, body)
        .await
        .expect_err("不得接受不匹配的原件或主体");
    assert_eq!(effects().await, before);
}

async fn unavailable_proofs(req: &Value, ready: &Value) {
    for statement in [
        &b"SELECT validation_payload,producer_payload FROM public.strategy_validation_publication"
            [..],
        b"SELECT s.source_payload FROM public.strategy_freeze_record f",
        b"FROM public.qualification_command_admission WHERE command_id=",
        b"SELECT 1 FROM public.strategy_promotion_record WHERE promotion_record_fingerprint=",
    ] {
        let (settings, missing, proxy) = crate::admission_recovery::missing_read(statement).await;
        let mut process = std::process::Command::new(binary("A"));
        process.envs(settings);
        let mut reader = Operator::spawn(&mut process, ACTOR);
        reject_without_effects(&mut reader, READ, req).await;
        tokio::time::timeout(crate::WAIT, missing)
            .await
            .unwrap()
            .expect("未命中指定的原件缺行故障");
        reader.close().await;
        proxy.abort();
        assert!(proxy.await.unwrap_err().is_cancelled());
    }
    let mut reader = operator();
    let checked = reader.call("validate_backtest_input", req).await.unwrap();
    reader.close().await;
    let (endpoint, removed, relay) = crate::research_dataset::fault::hide_physical_row(
        checked["segment_ids"][0].as_str().unwrap().into(),
        1440,
    )
    .await;
    let mut process = std::process::Command::new(binary("A"));
    process.env("ONLYALPHA_CLICKHOUSE_URL", endpoint);
    let mut writer = Operator::spawn(&mut process, ACTOR);
    reject_without_effects(&mut writer, CONFIRM, &confirmation(req, ready)).await;
    assert_eq!(removed.load(std::sync::atomic::Ordering::Acquire), 1);
    writer.close().await;
    relay.abort();
    let hidden = crate::research_novelty::hide_manual_policy();
    let mut reader = operator();
    reject_without_effects(&mut reader, READ, req).await;
    reject_without_effects(&mut reader, CONFIRM, &confirmation(req, ready)).await;
    reader.close().await;
    drop(hidden);
    let mut reader = operator();
    assert_eq!(reader.call(READ, req).await.unwrap(), *ready);
    assert_eq!(observe(&mut reader, req).await["state"], "NOT_ACCEPTED");
    reader.close().await;
}

pub(crate) async fn reopens_evidence() {
    let origin = private_strategy(&binary("A"), ACTOR).await;
    let (first, selection, receipt) = accepted(&origin, "recorded_a").await;
    super::assert_reserved(&first, &receipt).await;
    let mut early = operator();
    let unverified = json!({"preparation_fingerprint":receipt["accepted_fingerprint"]});
    reject_without_effects(&mut early, CONFIRM, &confirmation(&first, &unverified)).await;
    assert_eq!(observe(&mut early, &first).await["state"], "NOT_ACCEPTED");
    early.close().await;
    super::assert_reserved(&first, &receipt).await;
    let ready = advance(&first, &selection).await;
    verify_chain(&first, &ready).await;
    unavailable_proofs(&first, &ready).await;
    reject_missing_grant(&first["input"]["origin"]).await;
    let (other, bound, _) = accepted(&first["input"]["origin"], "recorded_b").await;
    let prior = effects().await;
    let next = advance(&other, &bound).await;
    verify_chain(&other, &next).await;
    let mut expected = prior;
    expected[0] += 1;
    expected[1] += 1;
    assert_eq!(
        effects().await,
        expected,
        "重新验证与冻结必须独立，原批准只用一次"
    );
    for field in ["validation_fingerprint", "freeze_record_fingerprint"] {
        assert_ne!(ready["outputs"][field], next["outputs"][field]);
    }
    for field in [
        "strategy_fingerprint",
        "qualification_command_id",
        "qualification_decision_fingerprint",
        "promotion_fingerprint",
        "grant_preparation_command_id",
    ] {
        assert_eq!(ready["outputs"][field], next["outputs"][field]);
    }
    let mut writer = operator();
    let mut mixed = other.clone();
    mixed["input"] = first["input"].clone();
    reject_without_effects(&mut writer, READ, &mixed).await;
    reject_without_effects(&mut writer, ADVANCE, &mixed).await;
    reject_without_effects(&mut writer, CONFIRM, &confirmation(&first, &next)).await;
    for purpose in ["SIM", "LIVE"] {
        let mut bad = confirmation(&first, &ready);
        bad["stage"] = json!(purpose);
        reject_without_effects(&mut writer, CONFIRM, &bad).await;
    }
    let mut swap = confirmation(&other, &next);
    swap["validation_fingerprint"] = ready["outputs"]["validation_fingerprint"].clone();
    reject_without_effects(&mut writer, CONFIRM, &swap).await;
    writer.close().await;
    let mut stranger = Operator::open(&binary("A"), "another-strategy-owner");
    for (op, body) in [
        (READ, &first),
        (ADVANCE, &first),
        (CONFIRM, &confirmation(&first, &ready)),
    ] {
        reject_without_effects(&mut stranger, op, body).await;
    }
    stranger.close().await;
}

async fn reject_missing_grant(origin: &Value) {
    let (req, selection, _) = accepted(origin, "recorded_b").await;
    let prior = effects().await;
    let (settings, missing, proxy) = crate::admission_recovery::missing_read(
        b"SELECT validation_payload,producer_payload FROM public.strategy_validation_publication",
    )
    .await;
    let mut process = std::process::Command::new(binary("A"));
    process.envs(settings);
    let mut writer = Operator::spawn(&mut process, ACTOR);
    let blocked = writer.call(ADVANCE, &selection).await.unwrap();
    tokio::time::timeout(crate::WAIT, missing)
        .await
        .unwrap()
        .unwrap();
    writer.close().await;
    proxy.abort();
    assert!(proxy.await.unwrap_err().is_cancelled());
    assert_eq!(blocked["state"], "BLOCKED");
    let failure = &blocked["outputs"]["validation_failure"];
    assert_eq!(failure["reason"], "MissingEvidence");
    assert_eq!(failure["process"]["reaped"], true);
    assert_eq!(failure["process"]["exit_code"], 0);
    assert!(blocked["outputs"].get("validation_fingerprint").is_none());
    let mut reader = operator();
    assert_eq!(reader.call(READ, &req).await.unwrap(), blocked);
    let cancel = cancellation(&req);
    let terminal = reader.call(CANCEL, &cancel).await.unwrap();
    assert_eq!(
        terminal["outputs"]["cancellation"]["exit"],
        failure["process"]
    );
    reader.close().await;
    cancelled(&req, None, &cancel).await;
    assert_eq!(effects().await, prior);
}

pub(crate) async fn queued_once(req: &Value, accepted: &Value, receipt: &Value) {
    assert_eq!(receipt["run_id"], accepted["runtime_work_id"]);
    let run = receipt["run_id"].as_str().unwrap();
    let (mut client, driver) = isolated_config().connect(NoTls).await.unwrap();
    let driver = tokio::spawn(driver);
    let tx = client.transaction().await.unwrap();
    let row=tx.query_one(
        "SELECT r.specification_fingerprint,r.admission_resolution_fingerprint,
                (r.specification_payload#>>'{source,start_ns}')::bigint,
                (r.specification_payload#>>'{source,end_ns}')::bigint
           FROM public.backtest_run r
           JOIN public.product_command_receipt p ON p.outcome_id=r.run_id::text
           JOIN public.product_command_admission a USING(command_id,command_kind,command_fingerprint)
          WHERE r.run_id=$1::text::uuid AND p.command_id=$2::text::uuid
            AND p.command_kind='CREATE_BACKTEST_RUN' AND p.outcome_kind='BACKTEST_RUN'
            AND r.specification_schema_version=4 AND r.revision=0 AND r.state='QUEUED'
            AND NOT EXISTS (SELECT FROM public.backtest_run_attempt t WHERE t.run_id=r.run_id)",
        &[&run,&command(req).as_str().unwrap()]).await.unwrap();
    tx.batch_execute("SET LOCAL ROLE onlyalpha_job_reader")
        .await
        .unwrap();
    let binding=tx.query_one(
        "SELECT specification_fingerprint,admission_fingerprint,binding_fingerprint,payload
         FROM public.job_frozen_binding b WHERE job_kind='BACKTEST' AND run_id=$1::text::uuid
           AND NOT EXISTS (SELECT FROM public.job_publication p WHERE p.job_kind=b.job_kind AND p.run_id=b.run_id)
           AND NOT EXISTS (SELECT FROM public.job_result_member m WHERE m.job_kind=b.job_kind AND m.run_id=b.run_id)",
        &[&run]).await.unwrap();
    for index in [0, 1] {
        assert_eq!(row.get::<_, &str>(index), binding.get::<_, &str>(index));
    }
    assert_eq!(receipt["binding_fingerprint"], binding.get::<_, &str>(2));
    let payload = binding.get::<_, &str>(3).as_bytes();
    assert_eq!(sha256(payload), binding.get::<_, &str>(2));
    let frozen = parse_record(payload, 262144).unwrap();
    let plan = &frozen["result_plan"];
    assert_eq!(plan["kind"], "BACKTEST");
    let members = plan["members"].as_array().unwrap();
    assert_eq!(members.len(), 4);
    let start = row.get::<_, i64>(2);
    let end = row.get::<_, i64>(3);
    let minute = 60_000_000_000_i64;
    let count = (end - start) / minute;
    assert!((1..=1440).contains(&count));
    assert_eq!(start + count * minute, end);
    let points = (0..count)
        .map(|n| {
            json!([
                (start + n * minute).to_string(),
                (start + (n + 1) * minute).to_string()
            ])
        })
        .collect();
    let axis = sha256(&encode_record(&Value::Array(points), 262144).unwrap());
    let find = |role| members.iter().find(|m| m["kind"] == role).unwrap();
    let curve = find("CLOSE_CURVE");
    assert_eq!(curve["rows"], count);
    assert_eq!(curve["axis"], axis);
    let facts = find("EXECUTION_FACTS");
    assert_eq!(facts.get("rows"), Some(&Value::Null));
    assert_eq!(facts.get("axis"), Some(&Value::Null));
    assert_eq!(facts["axis_rule"].as_str().unwrap().len(), 64);
    assert_eq!(find("ECONOMIC_RESULT")["rows"], 1);
    assert_eq!(find("CAUSAL_EVIDENCE")["rows"], 1);
    assert_eq!(frozen["scope"]["owner"], ACTOR);
    assert_eq!(frozen["scope"]["run_id"], run);
    assert_eq!(
        frozen["scope"]["namespace"],
        required("ONLYALPHA_POSTGRES_SEMANTIC_STORE_ID")
    );
    tx.rollback().await.unwrap();
    drop(client);
    driver.await.unwrap().unwrap();
}

async fn confirmation_faults(req: &Value, ready: &Value) -> Value {
    let body = confirmation(req, ready);
    let mut writer = operator();
    for field in [
        "command_id",
        "preparation_command_id",
        "preparation_fingerprint",
    ] {
        let mut wrong = body.clone();
        wrong[field] = if field == "preparation_fingerprint" {
            json!("0".repeat(64))
        } else {
            json!(new_id())
        };
        reject_without_effects(&mut writer, CONFIRM, &wrong).await;
    }
    assert_eq!(observe(&mut writer, req).await["state"], "NOT_ACCEPTED");
    writer.close().await;
    for committed in [false, true] {
        let prior = effects().await;
        interrupt_backtest_operation(
            &binary("A"),
            CONFIRM,
            &body,
            b"INSERT INTO public.backtest_run",
            committed,
        )
        .await;
        let mut reader = operator();
        let observed = observe(&mut reader, req).await;
        reader.close().await;
        if committed {
            assert_eq!(observed["state"], "ACCEPTED");
            assert_eq!(confirm_manual(req, ready).await, observed["receipt"]);
            let mut expected = prior;
            expected[4] += 1;
            assert_eq!(effects().await, expected);
            return observed["receipt"].clone();
        }
        assert_eq!(observed["state"], "NOT_ACCEPTED");
        assert_eq!(effects().await, prior);
    }
    unreachable!()
}

async fn interrupted_preparation(origin: &Value) {
    for (sql, committed) in [
        (BOUND_SQL, false),
        (BOUND_SQL, true),
        (b"INSERT INTO public.strategy_validation_publication", false),
        (b"INSERT INTO public.strategy_validation_publication", true),
    ] {
        let (req, selection, _) = accepted(origin, "recorded_a").await;
        let prior = effects().await;
        interrupt_backtest_operation(&binary("A"), ADVANCE, &selection, sql, committed).await;
        let mut reader = operator();
        assert_eq!(observe(&mut reader, &req).await["state"], "NOT_ACCEPTED");
        let state = reader.call(READ, &req).await.unwrap();
        if committed && sql.starts_with(b"INSERT") {
            assert_ready(&req, &state);
            verify_chain(&req, &state).await;
            assert_eq!(reader.call(ADVANCE, &selection).await.unwrap(), state);
        } else {
            assert_ne!(state["state"], "READY");
            assert_eq!(effects().await, prior);
            reject_without_effects(&mut reader, CONFIRM, &confirmation(&req, &state)).await;
            if sql.starts_with(b"INSERT") {
                // A new process cannot reconstruct the old child's exit or
                // issue another validation from this incomplete registration.
                let cancel = cancellation(&req);
                let pending = reader.call(CANCEL, &cancel).await.unwrap();
                assert_eq!(pending["state"], "CANCEL_REQUESTED");
                assert_eq!(pending["outputs"]["producer"], state["outputs"]["producer"]);
                assert!(pending["outputs"].get("cancellation").is_none());
                assert_eq!(reader.call(ADVANCE, &selection).await.unwrap(), pending);
                assert_eq!(reader.call(CANCEL, &cancel).await.unwrap(), pending);
                let held = crate::runtime_generation::deployment(
                    &binary("A"),
                    &[
                        "runtime-generation",
                        "observe",
                        pending["outputs"]["runtime_work_binding"]["work_id"]
                            .as_str()
                            .unwrap(),
                        req["input"]["expected_active_generation"].as_str().unwrap(),
                    ],
                )
                .unwrap();
                assert!(held["release"].is_null());
                assert_eq!(effects().await, prior);
            }
        }
        reader.close().await;
    }
}

async fn cancelled(req: &Value, ready: Option<&Value>, cancel: &Value) {
    let mut reader = operator();
    let status = reader.call(CANCEL, cancel).await.unwrap();
    assert_eq!(status["state"], "CANCELLED");
    assert!(status["outputs"]["cancel_request"].is_object());
    assert!(status["outputs"]["cancellation"].is_object());
    assert_eq!(
        status["outputs"]["cancel_request"]["cancellation_command_id"],
        cancel["cancellation_command_id"]
    );
    assert_eq!(
        status["outputs"]["cancel_request"]["command_id"],
        *command(req)
    );
    assert_eq!(reader.call(READ, req).await.unwrap(), status);
    assert_eq!(reader.call(CANCEL, cancel).await.unwrap(), status);
    if let Some(ready) = ready {
        reject_without_effects(&mut reader, CONFIRM, &confirmation(req, ready)).await;
        verify_chain(req, ready).await;
    }
    assert_eq!(observe(&mut reader, req).await["state"], "NOT_ACCEPTED");
    reader.close().await;
    let observed = crate::runtime_generation::deployment(
        &binary("A"),
        &[
            "runtime-generation",
            "observe",
            status["outputs"]["cancel_request"]["run_id"]
                .as_str()
                .unwrap(),
            req["input"]["expected_active_generation"].as_str().unwrap(),
        ],
    );
    if let Some(bound) = status["outputs"].get("runtime_work_binding") {
        let observed = observed.unwrap();
        assert_eq!(observed["binding"], *bound);
        assert!(observed["release"].is_object());
    } else {
        assert!(observed.is_err(), "未绑定的取消不得补造绑定");
    }
}

async fn validation_child(host: u32) -> u32 {
    tokio::time::timeout(crate::WAIT, async {
        loop {
            for task in std::fs::read_dir(format!("/proc/{host}/task")).unwrap() {
                let children = match std::fs::read_to_string(task.unwrap().path().join("children"))
                {
                    Ok(list) => list,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(error) => panic!("无法核实验证子进程 {error}"),
                };
                for pid in children.split_whitespace() {
                    let pid = pid.parse::<u32>().unwrap();
                    if std::fs::read(format!("/proc/{pid}/cmdline"))
                        .is_ok_and(|args| args == b"onlyalpha-backtest-validation\0")
                    {
                        return pid;
                    }
                }
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("未在原控制进程下观察到验证子进程")
}

async fn cancel_registered_producer(origin: &Value, after_start: bool) {
    let (req, selection, _) = accepted(origin, "recorded_a").await;
    let prior = effects().await;
    let (db, connection) = isolated_config().connect(NoTls).await.unwrap();
    let driver = tokio::spawn(connection);
    let mut writer = operator();
    let original = writer.send(ADVANCE, &selection).await;
    let producer = tokio::time::timeout(crate::WAIT, async {
        loop {
            let stored = db
                .query_one(
                    "SELECT state,phase,outputs_payload::jsonb->'producer'->>'validation_id'
                 FROM public.research_preparation WHERE command_id=$1::text::uuid",
                    &[&req["preparation_command_id"].as_str().unwrap()],
                )
                .await
                .unwrap();
            assert!(
                matches!(stored.get::<_, &str>(0), "ACCEPTED" | "RUNNING"),
                "未在验证期间观察到生产者"
            );
            if stored.get::<_, &str>(1) == "VALIDATING" {
                break stored.get::<_, String>(2);
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("未观察到实际验证登记");
    let observed = if after_start {
        Some(validation_child(writer.pid()).await)
    } else {
        None
    };
    let duplicate = writer.send(ADVANCE, &selection).await;
    let cancel = cancellation(&req);
    let retract = writer.send(CANCEL, &cancel).await;
    let mut results = std::collections::BTreeMap::new();
    for _ in 0..3 {
        let (id, result) = writer.receive().await;
        assert!(results.insert(id, result.unwrap()).is_none());
    }
    for id in [&duplicate, &retract, &original] {
        assert_eq!(
            results[id]["outputs"]["producer"]["validation_id"],
            producer
        );
    }
    assert_eq!(results[&retract]["state"], "CANCEL_REQUESTED");
    let terminal = &results[&original];
    assert_eq!(terminal["state"], "CANCELLED");
    let exit = terminal["outputs"]["cancellation"].get("exit").unwrap();
    if exit.is_null() {
        assert!(observed.is_none(), "已观察到子进程，不能以启动失败收尾");
        assert_eq!(
            terminal["outputs"]["validation_failure"],
            json!({"process":null,"reason":"Start"})
        );
    } else {
        assert_eq!(exit["reaped"], true);
        assert!(exit["pid"].as_u64().unwrap() > 1);
        assert_ne!(exit["signal"].is_null(), exit["exit_code"].is_null());
        if let Some(pid) = observed {
            assert_eq!(exit["pid"], pid);
        }
    }
    assert_eq!(
        terminal["outputs"]["cancellation"]["producer"],
        terminal["outputs"]["producer"]
    );
    assert!(terminal["outputs"].get("validation_fingerprint").is_none());
    writer.close().await;
    drop(db);
    driver.await.unwrap().unwrap();
    cancelled(&req, None, &cancel).await;
    assert_eq!(effects().await, prior);
}

async fn cancel_with_full_output(origin: &Value) {
    let (req, selection, _) = accepted(origin, "recorded_a").await;
    let prior = effects().await;
    let cancel = cancellation(&req);
    let mut writer = operator();
    writer.send(ADVANCE, &selection).await;
    let pid = validation_child(writer.pid()).await;
    let padding = writer.saturate_output();
    // The original call holds one response permit. Fill the ordinary
    // positions and queue at least two rejections behind a blocked write.
    for _ in 0..10 {
        writer.send(READ, &req).await;
    }
    writer.send(CANCEL, &cancel).await;
    writer.expect_delivery_failure(padding).await;
    // Observe the original transaction before retrying any command.
    let mut reader = operator();
    let stored = reader.call(READ, &req).await.unwrap();
    assert_eq!(stored["state"], "CANCELLED");
    let out = &stored["outputs"];
    assert_eq!(
        out["cancel_request"]["cancellation_command_id"],
        cancel["cancellation_command_id"]
    );
    assert_eq!(out["cancellation"]["producer"], out["producer"]);
    assert_eq!(out["cancellation"]["exit"]["pid"], pid);
    assert_eq!(out["cancellation"]["exit"]["reaped"], true);
    assert!(out.get("validation_fingerprint").is_none());
    reader.close().await;
    cancelled(&req, None, &cancel).await;
    assert_eq!(effects().await, prior);
}

async fn policy_lost_before_publication(origin: &Value) {
    let (req, selection, _) = accepted(origin, "recorded_a").await;
    let prior = effects().await;
    let mut writer = operator();
    let sent = writer.send(ADVANCE, &selection).await;
    let pid = validation_child(writer.pid()).await;
    let hidden = crate::research_novelty::hide_manual_policy();
    let (received, result) = writer.receive().await;
    drop(hidden);
    assert_eq!(received, sent);
    let blocked = result.unwrap();
    assert_eq!(blocked["state"], "BLOCKED");
    let failure = &blocked["outputs"]["validation_failure"];
    assert_eq!(failure["reason"], "Corrupt");
    assert_eq!(failure["process"]["pid"], pid);
    assert_eq!(failure["process"]["exit_code"], 0);
    assert_eq!(failure["process"]["reaped"], true);
    assert!(blocked["outputs"].get("validation_fingerprint").is_none());
    writer.close().await;
    let mut reader = operator();
    assert_eq!(reader.call(READ, &req).await.unwrap(), blocked);
    assert_eq!(reader.call(ADVANCE, &selection).await.unwrap(), blocked);
    let cancel = cancellation(&req);
    let terminal = reader.call(CANCEL, &cancel).await.unwrap();
    assert_eq!(terminal["state"], "CANCELLED");
    assert_eq!(
        terminal["outputs"]["cancellation"]["exit"],
        failure["process"]
    );
    reader.close().await;
    cancelled(&req, None, &cancel).await;
    assert_eq!(effects().await, prior);
}

async fn cancel_when_busy(origin: &Value) {
    let (req, selection, _) = accepted(origin, "recorded_a").await;
    let ready = advance(&req, &selection).await;
    let prior = effects().await;
    let mut writer = operator();
    assert_eq!(writer.call(READ, &req).await.unwrap(), ready);
    let (mut db, connection) = isolated_config().connect(NoTls).await.unwrap();
    let driver = tokio::spawn(connection);
    let barrier = db.transaction().await.unwrap();
    barrier.query_one(
        "SELECT pg_advisory_xact_lock(hashtextextended('onlyalpha.product-command:' || $1::text,0))",
        &[&req["preparation_command_id"].as_str().unwrap()],
    ).await.unwrap();
    let mut pending = std::collections::BTreeSet::new();
    for _ in 0..8 {
        pending.insert(writer.send(ADVANCE, &selection).await);
    }
    let cancel = cancellation(&req);
    let original = writer.send(CANCEL, &cancel).await;
    let excess = writer.send(CANCEL, &cancellation(&req)).await;
    let (id, result) = writer.receive().await;
    assert_eq!(id, excess);
    assert_eq!(result.unwrap_err()["code"], "UNAVAILABLE");
    barrier.rollback().await.unwrap();
    drop(db);
    driver.await.unwrap().unwrap();
    let mut received = false;
    for _ in 0..9 {
        let (id, reply) = writer.receive().await;
        let status = reply.unwrap();
        if id == original {
            assert!(!received);
            assert_eq!(status["state"], "CANCELLED");
            assert_eq!(
                status["outputs"]["cancel_request"]["cancellation_command_id"],
                cancel["cancellation_command_id"]
            );
            received = true;
        } else {
            assert!(pending.remove(&id));
            assert!(matches!(
                status["state"].as_str(),
                Some("READY" | "CANCELLED")
            ));
        }
    }
    assert!(pending.is_empty() && received);
    writer.close().await;
    cancelled(&req, Some(&ready), &cancel).await;
    assert_eq!(effects().await, prior);
}

async fn cancellation_faults(origin: &Value) {
    cancel_when_busy(origin).await;
    policy_lost_before_publication(origin).await;
    cancel_registered_producer(origin, true).await;
    cancel_registered_producer(origin, false).await;
    cancel_with_full_output(origin).await;
    let (req, _, _) = accepted(origin, "recorded_a").await;
    cancelled(&req, None, &cancellation(&req)).await;
    for sql in [
        &b"/* BACKTEST_CANCEL */ UPDATE public.research_preparation"[..],
        b"/* BACKTEST_DRAINED */ UPDATE public.research_preparation",
    ] {
        let (req, selection, _) = accepted(origin, "recorded_a").await;
        let ready = if sql.starts_with(b"/* BACKTEST_DRAINED") {
            interrupt_backtest_operation(&binary("A"), ADVANCE, &selection, BOUND_SQL, true).await;
            let mut reader = operator();
            let stored = reader.call(READ, &req).await.unwrap();
            assert_eq!(stored["state"], "RUNNING");
            assert!(stored["outputs"]["runtime_work_binding"].is_object());
            assert!(stored["outputs"].get("producer").is_none());
            reader.close().await;
            None
        } else {
            Some(advance(&req, &selection).await)
        };
        let cancel = cancellation(&req);
        interrupt_backtest_operation(&binary("A"), CANCEL, &cancel, sql, true).await;
        cancelled(&req, ready.as_ref(), &cancel).await;
    }
    let (req, selection, accepted) = accepted(origin, "recorded_a").await;
    let ready = advance(&req, &selection).await;
    let mut writer = operator();
    let cancel = cancellation(&req);
    let confirm = writer.send(CONFIRM, &confirmation(&req, &ready)).await;
    let retract = writer.send(CANCEL, &cancel).await;
    let mut results = std::collections::BTreeMap::new();
    for _ in 0..2 {
        let (id, result) = writer.receive().await;
        assert!(results.insert(id, result).is_none());
    }
    writer.close().await;
    match &results[&confirm] {
        Ok(receipt) => {
            assert_eq!(results[&retract].as_ref().unwrap(), receipt);
            assert_eq!(confirm_manual(&req, &ready).await, *receipt);
            queued_once(&req, &accepted, receipt).await;
        }
        Err(_) => {
            assert_eq!(results[&retract].as_ref().unwrap()["state"], "CANCELLED");
            cancelled(&req, Some(&ready), &cancel).await;
        }
    }
}

/// 按真实 Integration 修订辨认文件格式，防止同一来源被换名后重复执行。
pub(crate) async fn verified_source(origin: &Value, key: &str) -> (Value, Value, Value) {
    let (req, selection, accepted) = accepted(origin, key).await;
    super::assert_reserved(&req, &accepted).await;
    let source = &req["input"]["source"];
    let mut reader = operator();
    let observed = reader
        .call(
            "observe_data_source",
            &json!({
                "integration_id":source["integration_id"],
                "integration_revision_fingerprint":source["integration_revision_fingerprint"],
            }),
        )
        .await
        .unwrap();
    reader.close().await;
    let publication = &observed["publication"];
    assert_eq!(observed["integration_id"], source["integration_id"]);
    assert_eq!(
        observed["integration_revision_fingerprint"],
        source["integration_revision_fingerprint"]
    );
    let mut expected = source.clone();
    let kind = match key {
        "query" => "binance.spot.history",
        "recorded_a" => {
            assert_eq!(req["input"]["schema_version"], 3);
            assert_eq!(selection, req);
            assert_eq!(source["kind"], "RECORDED_REVISION");
            assert_ne!(
                source["market_data_revision_fingerprint"],
                fixture()["sources"]["recorded_b"]["market_data_revision_fingerprint"]
            );
            "binance.spot.market_data"
        }
        "csv" | "jsonl" | "parquet" => {
            assert_eq!(
                publication["installation"]["configuration"]["format"],
                key.to_ascii_uppercase()
            );
            "local.market_data"
        }
        _ => panic!("未知来源"),
    };
    assert_eq!(publication["type_id"], kind);
    assert_eq!(source["expected_type_id"], kind);
    if key != "recorded_a" {
        assert_eq!(req["input"]["schema_version"], 2);
        expected["kind"] = "RECORDED_REVISION".into();
        for field in [
            "market_data_revision_fingerprint",
            "bar_semantic",
            "start_ns",
            "end_ns",
        ] {
            expected[field] = selection[field].clone();
        }
    }
    let ready = advance(&req, &selection).await;
    assert_eq!(ready["outputs"]["source"], expected);
    verify_chain(&req, &ready).await;
    (req, accepted, ready)
}

pub(crate) async fn consumes_only_original_reservation() {
    let program = binary("A");
    let origin = private_strategy(&program, ACTOR).await;
    let mut baseline = None;
    let mut replay = None;
    for key in ["query", "csv", "jsonl", "parquet", "recorded_a"] {
        let (req, selection, accepted) = accepted(&origin, key).await;
        let ready = advance(&req, &selection).await;
        verify_chain(&req, &ready).await;
        if key == "query" {
            // The sealed selection remains accessible. V2 still depends on
            // the original active installation for a new authorization.
            let mut without_installation = std::process::Command::new(&program);
            without_installation.env_remove("ONLYALPHA_SOURCE_INSTALLATIONS");
            let mut reader = Operator::spawn(&mut without_installation, ACTOR);
            assert_eq!(reader.call(READ, &req).await.unwrap(), ready);
            reject_without_effects(&mut reader, CONFIRM, &confirmation(&req, &ready)).await;
            reader.close().await;
            let mut changed = selection.clone();
            for (field, value) in fixture()["query_history"]["cut"].as_object().unwrap() {
                changed[field] = value.clone();
            }
            assert_ne!(
                changed["market_data_revision_fingerprint"],
                selection["market_data_revision_fingerprint"]
            );
            let mut writer = operator();
            reject_without_effects(&mut writer, ADVANCE, &changed).await;
            assert_eq!(writer.call(READ, &req).await.unwrap(), ready);
            writer.close().await;
        }
        let grant = &ready["outputs"]["promotion_fingerprint"];
        assert_eq!(baseline.get_or_insert_with(|| grant.clone()), grant);
        let receipt = if key == "query" {
            confirmation_faults(&req, &ready).await
        } else if key == "recorded_a" {
            assert_eq!(req["input"]["schema_version"], 3);
            let mut offline = std::process::Command::new(&program);
            offline.env_remove("ONLYALPHA_SOURCE_INSTALLATIONS");
            let mut writer = Operator::spawn(&mut offline, ACTOR);
            let receipt = writer
                .call(CONFIRM, &confirmation(&req, &ready))
                .await
                .unwrap();
            writer.close().await;
            assert_eq!(confirm_manual(&req, &ready).await, receipt);
            receipt
        } else {
            confirm_manual(&req, &ready).await
        };
        queued_once(&req, &accepted, &receipt).await;
        replay = Some((req, ready, receipt));
    }
    let (req, ready, receipt) = replay.unwrap();
    let original = required("ONLYALPHA_STORAGE_TEST_RUNTIME_GENERATION");
    let temporary = required("ONLYALPHA_STORAGE_TEST_RUNTIME_GENERATION_B");
    let mut switched = GenerationRestore::new(&program, &original, &temporary, &new_id());
    switched.switch_to(&binary("B"));
    let prior = effects().await;
    let mut observer = Operator::open(&binary("B"), ACTOR);
    let historical = observer.call(READ, &req).await.unwrap();
    assert_eq!(
        historical["preparation_fingerprint"],
        ready["preparation_fingerprint"]
    );
    assert!(historical["outputs"]["confirmation"].is_object());
    for field in [
        "validation_fingerprint",
        "freeze_record_fingerprint",
        "qualification_decision_fingerprint",
        "promotion_fingerprint",
    ] {
        assert_eq!(historical["outputs"][field], ready["outputs"][field]);
    }
    observer.close().await;
    let hidden = crate::research_novelty::hide_manual_policy();
    assert_eq!(confirm_manual(&req, &ready).await, receipt);
    drop(hidden);
    assert_eq!(effects().await, prior);
    switched.restore().unwrap();
    interrupted_preparation(&origin).await;
    cancellation_faults(&origin).await;
}
