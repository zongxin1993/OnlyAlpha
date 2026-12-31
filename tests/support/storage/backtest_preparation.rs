//! The Linux operator owns all authoring and preparation writes. The fixture identifies
//! previously issued releases and authorized sources from the paired deployment process.

mod manual;
mod sync_fault;
pub(super) use manual::{
    accepted_manual, cancel_manual, confirm_manual, consumes_only_original_reservation,
    queued_once, ready_below_notional, ready_completion, ready_manual, reopens_evidence,
    verified_source,
};

use super::{
    admission_recovery::interrupt_backtest_prepare, factor_confirmation::publish_test_factor,
    preparation_fixture as fixture, required, research_operator::Operator, unique_command,
};
use onlyalpha::admission::AuthenticatedSubject;
use onlyalpha_domain::{
    base::OnlyDomainModel, calendar::OnlyTradingCalendar, market::OnlyBarSemantic,
};
use onlyalpha_json::{Value, json, parse_record};
use onlyalpha_runtime::trading::backtest::single_instrument_input_binding;
use onlyalpha_strategy::callback::{StrategyParameter, StrategySchedule};
use onlyalpha_strategy::definition::{CALLBACK_WIT_VERSION, FactorBinding, StrategyDefinition};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

const ACTOR: &str = "onlyalpha-storage-operator";
fn new_id() -> String {
    unique_command().as_str().to_owned()
}

pub(super) fn request(origin: &Value, source: &Value, generation: &str, release: &Value) -> Value {
    json!({"preparation_command_id":new_id(),"input":{
        "schema_version":if source["kind"] == "RECORDED_REVISION" {3} else {2},
        "profile":"BTC_SPOT_NEXT_OPEN_BACKTEST_V1","origin":origin,"source":source,
        "release_manifest_fingerprint":release,"expected_active_generation":generation,
        "initialize_fresh_runtime":false,"backtest_command_id":new_id()
    }})
}

pub(super) async fn assert_reserved(req: &Value, receipt: &Value) {
    let (client, connection) = super::isolated_config()
        .connect(tokio_postgres::NoTls)
        .await
        .unwrap();
    let driver = tokio::spawn(connection);
    let row = client.query_one(
        "SELECT p.command_id::text, p.accepted_fingerprint, p.accepted_payload
           FROM public.research_preparation p
           JOIN public.product_command_receipt r USING(command_id)
           JOIN public.product_command_admission a USING(command_id,command_kind,command_fingerprint)
          WHERE p.preparation_kind='BACKTEST_PREPARATION' AND p.owner=$1
            AND a.command_kind='PREPARE_BACKTEST' AND r.outcome_kind='RESEARCH_PREPARATION_OPERATION'
            AND r.outcome_id=p.accepted_fingerprint
            AND p.accepted_fingerprint=encode(sha256(convert_to(p.accepted_payload,'UTF8')),'hex')
            AND p.accepted_payload::jsonb->'input'->>'backtest_command_id'=$2
            AND NOT EXISTS (SELECT FROM public.strategy_validation_publication v
                            WHERE v.preparation_command_id=p.command_id)
            AND NOT EXISTS (SELECT FROM public.product_command_admission WHERE command_id=$2::text::uuid)",
        &[&ACTOR, &req["input"]["backtest_command_id"].as_str().unwrap()],
    ).await.unwrap();
    assert_eq!(req["preparation_command_id"], row.get::<_, &str>(0));
    assert_eq!(receipt["command_id"], req["preparation_command_id"]);
    assert_eq!(receipt["accepted_fingerprint"], row.get::<_, &str>(1));
    let accepted = parse_record(row.get::<_, &str>(2).as_bytes(), 8 * 1024 * 1024).unwrap();
    assert_eq!(accepted["input"], req["input"]);
    assert_eq!(accepted["runtime_work_id"], receipt["runtime_work_id"]);
    assert_eq!(accepted["accepted_at"], receipt["accepted_at"]);
    drop(client);
    driver.await.unwrap().unwrap();
}

pub(super) async fn private_strategy(binary: &Path, actor: &str) -> Value {
    private_strategy_with_quantity(binary, actor, "0.01").await
}

async fn private_strategy_with_quantity(binary: &Path, actor: &str, quantity: &str) -> Value {
    let subject = AuthenticatedSubject::from_authenticated_identity(actor).unwrap();
    let mut bindings = BTreeMap::new();
    let mut publications = json!({});
    for (alias, formula) in [("fast", "Mean($close, 2)"), ("slow", "Mean($close, 3)")] {
        let name = format!("backtest_{}", new_id().replace('-', ""));
        let asset = json!({"factor_set":"onlyalpha.private","factor_set_version":"1","name":name,"expression":formula});
        let factor = publish_test_factor(&subject, &name, &asset.to_string()).await;
        let mut operator = Operator::open(binary, actor);
        let build = json!({"factor_confirmation_command_id":factor.confirmation_command_id().as_str(),
            "factor_publication_command_id":factor.publication_command_id().as_str(),"parameters":{}});
        let ready = operator.call("build_factor", &build).await.unwrap();
        assert_eq!(
            ready["factor_revision_fingerprint"],
            factor.revision_fingerprint()
        );
        operator.close().await;
        bindings.insert(
            alias.to_string(),
            FactorBinding {
                revision: factor.revision_fingerprint().to_string(),
                expression_sha256: Sha256::digest(formula.as_bytes())
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect(),
            },
        );
        publications[alias] = json!({"factor_id":factor.factor_id(),
            "confirmation_command_id":factor.confirmation_command_id().as_str(),
            "publication_command_id":factor.publication_command_id().as_str(),"parameters":{}});
    }
    let mut operator = Operator::open(binary, actor);
    let host = operator
        .call("describe_private_strategy_callback", &json!({}))
        .await
        .unwrap();
    assert_eq!(host["interface_version"], CALLBACK_WIT_VERSION);
    let calendar = OnlyTradingCalendar::from_record(&json!({
        "schema_version":1,"calendar_id":{"schema_version":1,"value":"CRYPTO_UTC"},
        "venue_id":{"schema_version":1,"value":"BINANCE"},"timezone":{"schema_version":1,"name":"UTC"},
        "sessions":[{"schema_version":1,"name":"continuous","opens_at":"00:00:00","closes_at":"00:00:00",
          "session_type":"CONTINUOUS","belongs_to_trading_day_offset":0,"allows_orders":true,"allows_market_data":true}],
        "holidays":[],"weekend_days":[],"session_profile_id":null,"special_schedules":[],
        "calendar_version":1,"effective_from":null,"effective_to":null
    })).unwrap();
    let scope = single_instrument_input_binding(
        &"BTCUSDT.BINANCE".parse().unwrap(),
        &OnlyBarSemantic::fixed_duration(1.into(), None).unwrap(),
        &calendar,
    )
    .unwrap();
    let def = StrategyDefinition::new(
        StrategySchedule::InstrumentBarClose,
        host["artifact_sha256"].as_str().unwrap().to_string(),
        bindings,
        [(
            "target_quantity".into(),
            StrategyParameter::Decimal(quantity.parse().unwrap()),
        )]
        .into(),
        scope,
    )
    .unwrap();
    let mut callback = host;
    callback.as_object_mut().unwrap().remove("artifact_sha256");
    callback["definition"] = def.to_record();
    callback["factor_publications"] = publications;
    let id = format!("private.strategy.backtest-{}", new_id().replace('-', ""));
    let save = json!({"command_id":new_id(),"strategy_id":id,"expected_revision_fingerprint":null,
        "expected_draft_fingerprint":null,"callback":callback});
    let draft = operator
        .call("save_private_strategy_draft", &save)
        .await
        .unwrap();
    let query = json!({"strategy_id":id,"command_id":save["command_id"]});
    let mut saved = operator
        .call("observe_private_strategy_draft", &query)
        .await
        .unwrap();
    assert_eq!(saved["draft_fingerprint"], draft["draft_fingerprint"]);
    assert_eq!(saved["draft"]["callback"], save["callback"]);
    assert_eq!(saved["current_revision_fingerprint"], Value::Null);
    assert_eq!(
        saved["current_draft_fingerprint"],
        draft["draft_fingerprint"]
    );
    assert_eq!(saved["is_current_draft"], true);
    assert_eq!(saved["is_unpublished_current_draft"], true);
    assert_eq!(
        operator
            .call("save_private_strategy_draft", &save)
            .await
            .unwrap(),
        draft
    );
    for field in ["executable_sha256", "catalog_generation_fingerprint"] {
        let mut wrong = save.clone();
        wrong["command_id"] = json!(new_id());
        wrong["strategy_id"] = json!(format!("private.strategy.negative-{}", new_id()));
        wrong["callback"][field] = json!("0".repeat(64));
        assert!(
            operator
                .call("save_private_strategy_draft", &wrong)
                .await
                .is_err()
        );
    }
    let mut wrong = save.clone();
    wrong["command_id"] = json!(new_id());
    wrong["strategy_id"] = json!(format!("private.strategy.negative-{}", new_id()));
    wrong["callback"]["factor_publications"]["fast"] =
        save["callback"]["factor_publications"]["slow"].clone();
    assert!(
        operator
            .call("save_private_strategy_draft", &wrong)
            .await
            .is_err()
    );
    // Keep the first factor valid. A shared snapshot must still rejoin the
    // second publication to its own confirmation, even for the same owner.
    let mut crossed = save.clone();
    crossed["command_id"] = json!(new_id());
    crossed["strategy_id"] = json!(format!("private.strategy.negative-{}", new_id()));
    crossed["callback"]["factor_publications"]["slow"]["confirmation_command_id"] =
        save["callback"]["factor_publications"]["fast"]["confirmation_command_id"].clone();
    assert_eq!(
        operator
            .call("save_private_strategy_draft", &crossed)
            .await
            .unwrap_err()["code"],
        "CONFLICT"
    );
    wrong["callback"] = save["callback"].clone();
    wrong["callback"]["definition"]["params"]["target_quantity"] = json!({"decimal":"-0.01"});
    assert!(
        operator
            .call("save_private_strategy_draft", &wrong)
            .await
            .is_err()
    );

    let publish = json!({"command_id":new_id(),"strategy_id":id,"save_command_id":save["command_id"],
        "draft_fingerprint":draft["draft_fingerprint"]});
    let revision = operator
        .call("publish_private_strategy_revision", &publish)
        .await
        .unwrap();
    assert_eq!(revision["revision"]["callback"], save["callback"]);
    assert_eq!(
        revision["revision"]["draft_fingerprint"],
        draft["draft_fingerprint"]
    );
    assert_eq!(revision["revision"]["save_command_id"], save["command_id"]);
    operator.close().await;
    let mut reader = Operator::open(binary, actor);
    saved["current_revision_fingerprint"] = revision["revision_fingerprint"].clone();
    saved["is_unpublished_current_draft"] = json!(false);
    assert_eq!(
        reader
            .call("observe_private_strategy_draft", &query)
            .await
            .unwrap(),
        saved
    );
    assert_eq!(
        reader
            .call("observe_private_strategy_revision", &publish)
            .await
            .unwrap(),
        revision
    );
    reader.close().await;
    let mut foreign = Operator::open(binary, "another-strategy-owner");
    assert_eq!(
        foreign
            .call("observe_private_strategy_draft", &query)
            .await
            .unwrap_err()["code"],
        "DENIED"
    );
    assert_eq!(
        foreign
            .call("observe_private_strategy_revision", &publish)
            .await
            .unwrap_err()["code"],
        "DENIED"
    );
    foreign.close().await;
    json!({"kind":"MANUAL_STRATEGY","strategy_id":id,"strategy_revision_fingerprint":revision["revision_fingerprint"]})
}

fn deployment_read(binary: &Path, release: &Value) -> Value {
    let result = Command::new(binary)
        .args([
            "runtime-generation",
            "observe-backtest-release",
            release.as_str().unwrap(),
        ])
        .env("ONLYALPHA_OPERATOR_SUBJECT_ID", ACTOR)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    parse_record(result.stdout.trim_ascii_end(), 262_144).unwrap()
}

fn listing_request(source: &Value) -> Value {
    let mut original = json!({});
    for field in [
        "integration_id",
        "integration_revision_fingerprint",
        "expected_type_id",
        "source_id",
        "environment",
        "instrument_id",
    ] {
        original[field] = source[field].clone();
    }
    json!({"source":original,"after":null,"limit":32})
}

async fn assert_command_barriers(operator: &mut Operator, request: &Value) {
    let (mut client, driver) = super::isolated_config()
        .connect(tokio_postgres::NoTls)
        .await
        .unwrap();
    let driver = tokio::spawn(driver);
    for id in [
        &request["preparation_command_id"],
        &request["input"]["backtest_command_id"],
    ] {
        let tx = client.transaction().await.unwrap();
        tx.query_one(
            "SELECT pg_advisory_xact_lock(hashtextextended(jsonb_build_array(
                'onlyalpha.backtest-preparation-observation', $1::text, $2::text, $3::text)::text, 0))",
            &[&required("ONLYALPHA_POSTGRES_SEMANTIC_STORE_ID"), &ACTOR, &id.as_str().unwrap()],
        ).await.unwrap();
        assert_eq!(
            operator
                .call("observe_backtest_preparation", request)
                .await
                .unwrap()["state"],
            "UNRESOLVED"
        );
        tx.rollback().await.unwrap();
        assert_eq!(
            operator
                .call("observe_backtest_preparation", request)
                .await
                .unwrap()["state"],
            "NO_PREPARATION_FOR_SUBJECT"
        );
    }
    drop(client);
    driver.await.unwrap().unwrap();
}

async fn assert_research_reservation_is_read_only(
    operator: &mut Operator,
    research: &super::research_novelty::ResearchFixture,
    collision_source: &Value,
    backtest: &Value,
    receipt: &Value,
) {
    let mut request = research.request();
    request["preparation_command_id"] = backtest["input"]["backtest_command_id"].clone();
    request["sources"] = json!([{"source_revision_fingerprint":collision_source["revision_fingerprint"],
        "source_scope":collision_source["scope"]}]);
    assert_eq!(
        operator
            .call("prepare_research", &request)
            .await
            .unwrap_err()["code"],
        "CONFLICT"
    );
    assert_eq!(
        operator
            .call(
                "observe_run",
                &json!({"kind":"RESEARCH","command_id":request["command_id"]})
            )
            .await
            .unwrap_err()["code"],
        "DENIED"
    );
    assert_eq!(
        operator
            .call("observe_backtest_preparation", backtest)
            .await
            .unwrap(),
        json!({"state":"ACCEPTED","receipt":receipt})
    );

    // Publish one unrelated binding between the rejected request and the
    // legitimate first use. The journal sequence exposes even a retained
    // binding that an idempotent preparation on the same Generation would reuse.
    let witness = research.request();
    let earlier = operator.call("prepare_research", &witness).await.unwrap();
    let mut reverse = backtest.clone();
    reverse["preparation_command_id"] = json!(new_id());
    reverse["input"]["backtest_command_id"] = witness["preparation_command_id"].clone();
    assert!(operator.call("prepare_backtest", &reverse).await.is_err());

    request["preparation_command_id"] = json!(new_id());
    let first = operator.call("prepare_research", &request).await.unwrap();
    let binding = &first["runtime_work_binding"];
    assert!(
        binding["sequence"].as_u64().unwrap()
            > earlier["runtime_work_binding"]["sequence"]
                .as_u64()
                .unwrap(),
        "拒绝的 Research 准备先于独立观察用的合法命令持久化了工作绑定"
    );
    assert_ne!(first["materialization_id"], earlier["materialization_id"]);
    assert_eq!(
        first["dataset_lineage"]["created_at"], binding["occurred_at"],
        "新来源修订的原物化须在合法首次准备时创建"
    );
    assert_eq!(
        first["dataset_manifest"]["created_at"], binding["occurred_at"],
        "新来源修订的 Dataset 快照须在合法首次准备时创建"
    );
    assert_eq!(
        operator.call("prepare_research", &request).await.unwrap(),
        first
    );
}

pub(super) async fn exact_preparation() {
    use std::{
        io::Write,
        os::unix::fs::{OpenOptionsExt, PermissionsExt},
    };
    let directory = PathBuf::from(required("ONLYALPHA_STORAGE_TEST_PREPARATION_CONTEXT"));
    let context_id = super::preparation_context_id(&directory);
    assert!(directory.read_dir().unwrap().next().is_none());
    let fixture = fixture();
    let binary = PathBuf::from(required("ONLYALPHA_LINUX_RESEARCH_BIN_A"));
    let generation = required("ONLYALPHA_STORAGE_TEST_RUNTIME_GENERATION");
    let issue = Command::new(&binary)
        .args(["runtime-generation", "issue-backtest-release", &generation])
        .env("ONLYALPHA_OPERATOR_SUBJECT_ID", ACTOR)
        .output()
        .unwrap();
    assert!(!issue.status.success(), "普通业务进程不能签发部署清单");
    let a = deployment_read(&binary, &fixture["release_a"]);
    let b = deployment_read(&binary, &fixture["release_b"]);
    assert_eq!(a["runtime_generation_fingerprint"], generation);
    assert_eq!(b["runtime_generation_fingerprint"], generation);
    assert_eq!(a["release_manifest_fingerprint"], fixture["release_a"]);
    assert_eq!(b["release_manifest_fingerprint"], fixture["release_b"]);
    let origin = private_strategy(&binary, ACTOR).await;
    let research = super::research_novelty::ResearchFixture::new().await;
    let collision_source = super::research_dataset::import_research_sample().await;
    let mut accepted = Vec::new();
    let mut writer = Operator::open(&binary, ACTOR);
    let listing = listing_request(&fixture["sources"]["recorded_a"]);
    let before = writer
        .call("list_recorded_revisions", &listing)
        .await
        .unwrap();
    for key in ["acquisitions", "attempts", "seals"] {
        assert!(before["activity"][key].as_i64().unwrap() > 0);
    }
    let valid = request(
        &origin,
        &fixture["sources"]["query"],
        &generation,
        &fixture["release_a"],
    );
    sync_fault::rejects_unsynchronized_release(&binary, ACTOR, &valid, &mut writer).await;
    assert_command_barriers(&mut writer, &valid).await;
    for (field, value, code) in [
        (
            "expected_active_generation",
            json!("0".repeat(64)),
            "CONFLICT",
        ),
        ("schema_version", json!(4), "INVALID"),
        ("expected_active_generation", Value::Null, "CONFLICT"),
    ] {
        let mut bad = valid.clone();
        bad["input"][field] = value;
        assert_eq!(
            writer.call("prepare_backtest", &bad).await.unwrap_err()["code"],
            code
        );
    }
    let mut wrong_symbol = valid.clone();
    wrong_symbol["input"]["source"]["instrument_id"] = json!("ETHUSDT.BINANCE");
    assert_eq!(
        writer
            .call("prepare_backtest", &wrong_symbol)
            .await
            .unwrap_err()["code"],
        "INVALID"
    );
    let recorded = request(
        &origin,
        &fixture["sources"]["recorded_a"],
        &generation,
        &fixture["release_a"],
    );
    for (field, value, error) in [
        ("instrument_id", json!("ETHUSDT.BINANCE"), "INVALID"),
        ("instrument_id", json!(" BTCUSDT.BINANCE"), "INVALID"),
        (
            "market_data_revision_fingerprint",
            json!("0".repeat(64)),
            "DENIED",
        ),
        (
            "end_ns",
            json!(recorded["input"]["source"]["end_ns"].as_i64().unwrap() + 60_000_000_000),
            "INVALID",
        ),
    ] {
        let mut wrong = recorded.clone();
        wrong["input"]["source"][field] = value;
        assert_eq!(
            writer.call("prepare_backtest", &wrong).await.unwrap_err()["code"],
            error
        );
    }
    assert_eq!(
        writer
            .call("observe_backtest_preparation", &recorded)
            .await
            .unwrap()["state"],
        "NO_PREPARATION_FOR_SUBJECT"
    );
    let mut frozen = valid.clone();
    frozen["input"]["origin"] = json!({"kind":"FROZEN_STRATEGY",
        "strategy_fingerprint":"0".repeat(64),"freeze_relation_fingerprint":"0".repeat(64),
        "qualification_decision_fingerprint":"0".repeat(64),"promotion_fingerprint":"0".repeat(64)});
    assert_eq!(
        writer.call("prepare_backtest", &frozen).await.unwrap_err()["code"],
        "MISSING_EVIDENCE"
    );
    assert_eq!(
        writer
            .call("observe_backtest_preparation", &valid)
            .await
            .unwrap()["state"],
        "NO_PREPARATION_FOR_SUBJECT"
    );
    for key in [
        "query",
        "csv",
        "jsonl",
        "parquet",
        "recorded_a",
        "recorded_b",
    ] {
        let req = if key == "query" {
            valid.clone()
        } else {
            request(
                &origin,
                &fixture["sources"][key],
                &generation,
                &fixture["release_a"],
            )
        };
        let absent = writer
            .call("observe_backtest_preparation", &req)
            .await
            .unwrap();
        assert_eq!(absent["state"], "NO_PREPARATION_FOR_SUBJECT");
        let first = writer.send("prepare_backtest", &req).await;
        let second = writer.send("prepare_backtest", &req).await;
        let mut responses = BTreeMap::new();
        for _ in 0..2 {
            let (id, result) = writer.receive().await;
            responses.insert(id, result.unwrap());
        }
        let receipt = &responses[&first];
        assert_eq!(receipt, &responses[&second]);
        assert_eq!(receipt["command_id"], req["preparation_command_id"]);
        let original = json!({
            "schema_version":req["input"]["schema_version"],
            "contract":if req["input"]["schema_version"] == 2 {"ONLYALPHA_ACCEPTED_BACKTEST_PREPARATION_V2"}
                       else {"ONLYALPHA_ACCEPTED_BACKTEST_PREPARATION_V3"},
            "semantic_store_id":required("ONLYALPHA_POSTGRES_SEMANTIC_STORE_ID"),
            "command_id":req["preparation_command_id"],"owner":ACTOR,"input":req["input"],
            "runtime_work_id":receipt["runtime_work_id"],"accepted_at":receipt["accepted_at"],
        });
        let exact: String = Sha256::digest(onlyalpha_json::compact_bytes(&original))
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        assert_eq!(receipt["accepted_fingerprint"], exact);
        assert!(
            onlyalpha::admission::CommandId::parse(receipt["runtime_work_id"].as_str().unwrap())
                .is_ok()
        );
        let future = json!({"kind":"BACKTEST","command_id":req["input"]["backtest_command_id"]});
        assert_eq!(
            writer.call("observe_run", &future).await.unwrap()["state"],
            "NOT_ACCEPTED"
        );
        let mut collision = req.clone();
        collision["preparation_command_id"] = req["input"]["backtest_command_id"].clone();
        collision["input"]["backtest_command_id"] = json!(new_id());
        assert!(writer.call("prepare_backtest", &collision).await.is_err());
        if key == "query" {
            assert_research_reservation_is_read_only(
                &mut writer,
                &research,
                &collision_source,
                &req,
                receipt,
            )
            .await;
        }
        accepted.push((key, req, receipt.clone()));
    }
    writer.close().await;
    let mut reader = Operator::open(&binary, ACTOR);
    let mut baseline = None;
    let mut segments = BTreeMap::new();
    let mut local_selections = Vec::new();
    for (key, req, receipt) in &accepted {
        let original = reader
            .call("observe_backtest_preparation", req)
            .await
            .unwrap();
        assert_eq!(original, json!({"state":"ACCEPTED","receipt":receipt}));
        assert_eq!(
            reader.call("prepare_backtest", req).await.unwrap(),
            *receipt
        );
        let mut wrong = req.clone();
        wrong["input"]["release_manifest_fingerprint"] = fixture["release_b"].clone();
        assert_eq!(
            reader.call("prepare_backtest", &wrong).await.unwrap_err()["code"],
            "CONFLICT"
        );
        let mut selection = req.clone();
        let expected = if req["input"]["schema_version"] == 2 {
            let cut = &fixture["cuts"][*key];
            for (k, v) in cut.as_object().unwrap() {
                selection[k] = v.clone();
            }
            &cut["market_data_revision_fingerprint"]
        } else {
            &req["input"]["source"]["market_data_revision_fingerprint"]
        };
        let checked = reader
            .call("validate_backtest_input", &selection)
            .await
            .unwrap();
        assert_eq!(checked["market_data_revision_fingerprint"], *expected);
        assert_eq!(checked["bar_count"], 1440);
        assert_eq!(checked["bar_fact_ids"].as_array().unwrap().len(), 1440);
        super::market_rule_fixture::assert_validated(&checked["rule_validation"], &a);
        assert!(checked["seal_id"].is_string());
        if key.starts_with("recorded") {
            let hash: String =
                Sha256::digest(onlyalpha_json::compact_bytes(&checked["bar_fact_ids"]))
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect();
            assert_eq!(
                hash,
                "3ae25762de3691fe86392300adabdd3fc817a92c030adf87984e44992ac1ea5c"
            );
            segments.insert(*key, checked["segment_ids"].as_array().unwrap().clone());
        }
        assert_eq!(
            checked["rule_validation"]["release_manifest_fingerprint"],
            fixture["release_a"]
        );
        assert_eq!(checked["rule_validation"]["bar_count"], 1440);
        let bars = checked["rule_validation"]["bars_sha256"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(bars.len(), 64);
        if let Some(previous) = &baseline {
            assert_eq!(&bars, previous);
        } else {
            baseline = Some(bars);
        }
        if matches!(*key, "csv" | "jsonl" | "parquet") {
            local_selections.push(selection);
        }
    }

    let r1 = &accepted[4].1;
    let query = &fixture["query_history"];
    let mut query_request = accepted[0].1.clone();
    for (key, value) in query["cut"].as_object().unwrap() {
        query_request[key] = value.clone();
    }
    let history = reader
        .call("validate_backtest_input", &query_request)
        .await
        .unwrap();
    assert_eq!(
        history["market_data_revision_fingerprint"],
        query["cut"]["market_data_revision_fingerprint"]
    );
    assert_ne!(
        history["market_data_revision_fingerprint"],
        fixture["cuts"]["query"]["market_data_revision_fingerprint"]
    );
    assert_eq!(history["acquisition_id"], query["acquisition_id"]);
    assert_eq!(history["seal_id"], query["seal_id"]);
    assert_eq!(history["bar_fact_ids"], query["fact_ids"]);
    assert_eq!(history["bar_count"], 2);
    assert_eq!(history["rule_validation"]["status"], "PASSED");
    assert_eq!(
        history["rule_validation"]["bars_sha256"],
        query["bars_sha256"]
    );
    assert_eq!(history["rule_validation"]["rule_binding"], a["market_rule"]);
    super::market_rule_fixture::assert_validated(&history["rule_validation"], &a);
    let listed = reader
        .call("list_recorded_revisions", &listing)
        .await
        .unwrap();
    let revision = listed["revisions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|record| {
            record["market_data_revision_fingerprint"]
                == r1["input"]["source"]["market_data_revision_fingerprint"]
        })
        .unwrap();
    let r1_proof = reader.call("validate_backtest_input", r1).await.unwrap();
    assert_eq!(revision["acquisition_id"], r1_proof["acquisition_id"]);
    assert_eq!(revision["seal_id"], r1_proof["seal_id"]);
    assert_eq!(revision["start_ns"], r1["input"]["source"]["start_ns"]);
    assert_eq!(revision["end_ns"], r1["input"]["source"]["end_ns"]);
    let mut other = Operator::open(&binary, "another-strategy-owner");
    assert_eq!(
        other
            .call("list_recorded_revisions", &listing)
            .await
            .unwrap_err()["code"],
        "DENIED"
    );
    assert_eq!(
        other
            .call("observe_backtest_preparation", &accepted[0].1)
            .await
            .unwrap_err()["code"],
        "DENIED"
    );
    other.close().await;
    let mut req = r1.clone();
    req["input"]["source"] = fixture["sources"]["recorded_b"].clone();
    assert_eq!(
        reader.call("prepare_backtest", &req).await.unwrap_err()["code"],
        "CONFLICT"
    );
    req["input"]["source"] = r1["input"]["source"].clone();
    req["input"]["source"]["end_ns"] =
        json!(r1["input"]["source"]["end_ns"].as_i64().unwrap() - 60_000_000_000);
    assert_eq!(
        reader
            .call("observe_backtest_preparation", &req)
            .await
            .unwrap_err()["code"],
        "CONFLICT"
    );
    let b_req = request(
        &origin,
        &fixture["sources"]["recorded_a"],
        &generation,
        &fixture["release_b"],
    );
    reader.call("prepare_backtest", &b_req).await.unwrap();
    let checked = reader
        .call("validate_backtest_input", &b_req)
        .await
        .unwrap();
    assert_eq!(checked["rule_validation"]["status"], "PASSED");
    assert_eq!(
        checked["rule_validation"]["release_manifest_fingerprint"],
        fixture["release_b"]
    );
    assert_eq!(checked["rule_validation"]["bars_sha256"], baseline.unwrap());
    super::market_rule_fixture::assert_validated(&checked["rule_validation"], &b);
    let mut subwindow = b_req.clone();
    super::market_rule_fixture::select_subwindow(&mut subwindow["input"]["source"]);
    subwindow["preparation_command_id"] = json!(new_id());
    subwindow["input"]["backtest_command_id"] = json!(new_id());
    reader.call("prepare_backtest", &subwindow).await.unwrap();
    let sub = reader
        .call("validate_backtest_input", &subwindow)
        .await
        .unwrap();
    super::market_rule_fixture::assert_validated(&sub["rule_validation"], &b);
    assert_eq!(sub["segment_ids"], json!(segments["recorded_a"]));
    assert_eq!(sub["bar_fact_ids"].as_array().unwrap().len(), 12);
    let source = &fixture["sources"]["query"];
    let race = request(&origin, source, &generation, &fixture["release_a"]);
    let mut other = research.request();
    other["preparation_command_id"] = race["input"]["backtest_command_id"].clone();
    let prep_req = reader.send("prepare_backtest", &race).await;
    let research_req = reader.send("prepare_research", &other).await;
    let mut race_results = BTreeMap::new();
    for _ in 0..2 {
        let (id, result) = reader.receive().await;
        race_results.insert(id, result);
    }
    assert_ne!(
        race_results[&prep_req].is_ok(),
        race_results[&research_req].is_ok()
    );
    let (operation, original, first) = if race_results[&prep_req].is_ok() {
        ("prepare_backtest", &race, &race_results[&prep_req])
    } else {
        ("prepare_research", &other, &race_results[&research_req])
    };
    assert_eq!(&reader.call(operation, original).await, first);
    reader.close().await;

    super::market_rule_fixture::assert_original_rule_recovery(
        &binary,
        ACTOR,
        r1,
        &b_req,
        &accepted[4].2,
        &a,
        &b,
        &fixture["release_generation_b"],
        &fixture["negative_rule_releases"]["price_tick"],
        &fixture["collection_eligible_segment"],
    )
    .await;

    // Physically remove a row of only R1's segment on the read path.
    let r1_segment = segments["recorded_a"]
        .iter()
        .find(|segment| !segments["recorded_b"].contains(segment))
        .and_then(Value::as_str)
        .expect("两份测试修订须有独立物理分段");
    let (endpoint, removed, relay) =
        super::research_dataset::fault::hide_physical_row(r1_segment.to_string(), 1440).await;
    let mut process = Command::new(&binary);
    process.env("ONLYALPHA_CLICKHOUSE_URL", &endpoint);
    let mut impaired = Operator::spawn(&mut process, ACTOR);
    assert!(impaired.call("validate_backtest_input", r1).await.is_err());
    assert_eq!(
        impaired
            .call("observe_backtest_preparation", r1)
            .await
            .unwrap()["receipt"],
        accepted[4].2
    );
    let r2 = impaired
        .call("validate_backtest_input", &accepted[5].1)
        .await
        .unwrap();
    super::market_rule_fixture::assert_validated(&r2["rule_validation"], &a);
    assert_eq!(removed.load(std::sync::atomic::Ordering::Acquire), 1);
    impaired.close().await;
    relay.abort();
    let mut restored = Operator::open(&binary, ACTOR);
    let proof = restored.call("validate_backtest_input", r1).await.unwrap();
    assert_eq!(proof["segment_ids"], json!(segments["recorded_a"]));
    super::market_rule_fixture::assert_validated(&proof["rule_validation"], &a);
    let after = restored
        .call("list_recorded_revisions", &listing)
        .await
        .unwrap();
    assert_eq!(before, after);
    restored.close().await;

    super::admission_recovery::rejects_partial_backtest_preparation(
        &binary,
        ACTOR,
        &accepted[0].1,
        &accepted[0].2,
    )
    .await;

    for committed in [false, true] {
        let req = request(
            &origin,
            &fixture["sources"]["query"],
            &generation,
            &fixture["release_a"],
        );
        interrupt_backtest_prepare(&binary, &req, committed).await;
        let mut observer = Operator::open(&binary, ACTOR);
        let original = observer
            .call("observe_backtest_preparation", &req)
            .await
            .unwrap();
        if committed {
            assert_eq!(original["state"], "ACCEPTED");
            assert_eq!(
                original["receipt"],
                observer.call("prepare_backtest", &req).await.unwrap()
            );
        } else {
            assert_eq!(original["state"], "NO_PREPARATION_FOR_SUBJECT");
        }
        observer.close().await;
    }
    super::source_negative_evidence::assert_local_ingress(&binary, ACTOR).await;
    super::source_negative_evidence::assert_local_rule_validation(
        &binary,
        ACTOR,
        &local_selections,
        &a,
    )
    .await;
    super::source_negative_evidence::assert_market_rule_negatives(
        &binary,
        ACTOR,
        r1,
        &fixture["negative_rule_releases"],
    )
    .await;
    super::backtest_release_generation::verifies_cutover(
        &fixture,
        &origin,
        &fixture["sources"]["recorded_a"],
    )
    .await;
    // 全部准备断言成功后才交付公开原件。失败时不覆盖或重用旧文件。
    let peer_subject = format!("onlyalpha-storage-observer-{}", new_id());
    let peer = private_strategy(&binary, &peer_subject).await;
    let context = json!({
        "context_id":context_id, "semantic_store_id":required("ONLYALPHA_POSTGRES_SEMANTIC_STORE_ID"),
        "origin":origin,"generation":generation,
        "peer_subject":peer_subject,"peer_origin":peer,"release":fixture["release_a"],
        "query":fixture["sources"]["query"],"local":fixture["sources"]["csv"],
        "accepted_a":accepted[0].1,"receipt_a":accepted[0].2,"a":fixture["sources"]["recorded_a"],
        "b":fixture["sources"]["recorded_b"],"recorded_usdm":fixture["sources"]["recorded_usdm"]
    });
    let bytes = onlyalpha_json::encode_record(&context, 131_072).unwrap();
    let digest = crate::sha256(&bytes);
    assert_eq!(super::preparation_context_id(&directory), context_id);
    assert!(directory.read_dir().unwrap().next().is_none());
    let mut output = fs::File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(directory.join(format!("{digest}.json")))
        .unwrap();
    output.write_all(&bytes).unwrap();
    output
        .set_permissions(fs::Permissions::from_mode(0o400))
        .unwrap();
    output.sync_all().unwrap();
    assert_eq!(
        output.metadata().unwrap().permissions().mode() & 0o7777,
        0o400
    );
    drop(output);
    super::report(format_args!("preparation created {context_id} {digest}"));
}
