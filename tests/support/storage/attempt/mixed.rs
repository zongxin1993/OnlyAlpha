//! 五次真实受理共用一个取时结果。先受理研究，随后受理回测，核对实际批次的反向优先级。
mod wire;

use super::{
    Barrier, Fault, GenerationRestore, Queue, ResearchFixture, WAIT, admitted, binary, cancel,
    isolated_config, proxied, required, spot, table_for, unique_command,
};
use crate::{
    Stage,
    backtest_preparation::{cancel_manual, ready_manual},
    control::{FrozenChild, Worker},
    research_operator::Operator,
    supervision::research_frame,
};
use onlyalpha::research_dataset::{DatasetInput, observe_dataset};
use onlyalpha_calculation::factor_expr::FactorExpr;
use onlyalpha_domain::base::OnlyDomainModel;
use onlyalpha_json::{Value, encode_record, json, parse_record};
use rustix::process::Signal;
use tokio::{io::AsyncWriteExt, time::timeout};
use tokio_postgres::NoTls;
use wire::Time;
pub(super) use wire::Trace;
pub(crate) use wire::{Admission, Pages};

const BACKTEST: &str = "BACKTEST";
const RESEARCH: &str = "RESEARCH";
const ACTOR: &str = "onlyalpha-storage-operator";

async fn research(fixture: &ResearchFixture) -> Value {
    let mut operator = fixture.operator();
    let request = fixture.prepare(&mut operator).await;
    assert_eq!(
        operator
            .call("issue_research_novelty", &request)
            .await
            .unwrap()["outcome"],
        "ADMIT"
    );
    operator.close().await;
    request
}

async fn backtest() -> Value {
    let (req, ready) = ready_manual().await;
    json!({"preparation_command_id":req["preparation_command_id"],
        "command_id":req["input"]["backtest_command_id"],
        "preparation_fingerprint":ready["preparation_fingerprint"]})
}

struct Job {
    receipt: Value,
    input: Value,
}

impl Job {
    fn run(&self) -> &str {
        self.receipt["run_id"].as_str().unwrap()
    }

    async fn admit(
        queue: &Queue,
        image: &str,
        kind: &'static str,
        request: &Value,
        at: Time,
    ) -> Self {
        let id = request["command_id"].as_str().unwrap();
        let fault = Fault::Admission(Admission {
            kind,
            at,
            command: id.as_bytes().try_into().unwrap(),
        });
        let (mut command, mut events, proxy) = proxied(image, fault, false).await;
        let mut writer = Operator::spawn(&mut command, ACTOR);
        let operation = match kind {
            BACKTEST => "admit_backtest",
            RESEARCH => "admit_research",
            _ => unreachable!(),
        };
        let receipt = writer.call(operation, request).await.unwrap();
        admitted(kind, &receipt);
        writer.close().await;
        assert!(matches!(events.try_recv(), Ok(Barrier::Stamped)));
        proxy.abort();
        assert!(proxy.await.unwrap_err().is_cancelled());
        assert!(events.try_recv().is_err());

        let _stage = Stage::start("verify");
        assert_eq!(receipt["command_id"], id);
        assert_eq!(receipt["accepted_at"], at.as_str());
        let mut reader = Operator::open(&binary(image), ACTOR);
        let lookup = json!({"kind":kind,"command_id":id});
        assert_eq!(
            reader.call("observe_run", &lookup).await.unwrap(),
            json!({"state":"ACCEPTED","receipt":receipt})
        );
        reader.close().await;

        let run = receipt["run_id"].as_str().unwrap();
        let table = table_for(kind);
        let generation = required(match image {
            "A" => "ONLYALPHA_STORAGE_TEST_RUNTIME_GENERATION",
            "B" => "ONLYALPHA_STORAGE_TEST_RUNTIME_GENERATION_B",
            _ => unreachable!(),
        });
        let row = queue.client.query_one(
            &format!("SELECT c.command_fingerprint,r.specification_fingerprint,r.specification_payload::text
                FROM public.product_command_receipt c
                JOIN public.product_command_admission a USING(command_id,command_kind,command_fingerprint)
                JOIN public.{table} r ON r.run_id::text=c.outcome_id
                WHERE c.command_id=$1::text::uuid AND r.run_id=$2::text::uuid
                  AND c.outcome_kind='{kind}_RUN' AND c.command_kind='CREATE_{kind}_RUN'
                  AND c.accepted_at=r.queued_at AND r.queued_at=$3::text::timestamptz
                  AND floor(extract(epoch FROM c.accepted_at)*1000)::bigint=$4
                  AND r.state='QUEUED' AND r.revision=0"),
            &[&id, &run, &at.as_str(), &at.millis],
        ).await.unwrap();
        assert_eq!(receipt["command_fingerprint"], row.get::<_, &str>(0));
        assert_eq!(receipt["specification_fingerprint"], row.get::<_, &str>(1));
        let spec = parse_record(row.get::<_, &str>(2).as_bytes(), 8 * 1024 * 1024).unwrap();
        assert_eq!(spec["runtime_generation_fingerprint"], generation);
        let input = if kind == BACKTEST {
            // 现货授权保存在原 Run 行上，资格授予时间不能代替本次受理时间。
            let row = queue.client.query_one(
                "SELECT r.admission_resolution_fingerprint
                 FROM public.backtest_run r
                 JOIN public.qualification_command_admission q
                   ON q.command_id::text=r.admission_resolution_payload->>'qualification_command_id'
                  AND q.decision_fingerprint=r.admission_resolution_payload->>'qualification_decision_fingerprint'
                 WHERE r.run_id=$1::text::uuid AND r.admission_resolution_payload->>'command_id'=$2
                   AND r.admission_resolution_payload->>'run_id'=$1 AND q.state='COMPLETED'
                   AND r.queued_at=$3::text::timestamptz",
                &[&run, &id, &at.as_str()],
            ).await.unwrap();
            assert_eq!(receipt["admission_fingerprint"], row.get::<_, &str>(0));
            assert_eq!(
                receipt["preparation_fingerprint"],
                request["preparation_fingerprint"]
            );
            Value::Null
        } else {
            let row = queue
                .client
                .query_one(
                    "SELECT payload FROM public.research_factor_study_authorization
                 WHERE run_id=$1::text::uuid AND command_id=$2::text::uuid",
                    &[&run, &id],
                )
                .await
                .unwrap();
            let auth = parse_record(row.get::<_, &str>(0).as_bytes(), 8 * 1024 * 1024).unwrap();
            assert_eq!(auth["accepted_at"], at.as_str());
            for key in [
                "run_id",
                "command_id",
                "command_fingerprint",
                "specification_fingerprint",
            ] {
                assert_eq!(auth[key], receipt[key]);
            }
            let original = &auth["prepared_inputs"];
            assert_eq!(original["specification"], spec);
            assert_eq!(
                original["frozen_binding"]["market"]["source_revision"],
                crate::research_novelty::single_source(request)["source_revision_fingerprint"]
            );
            expected_input(original, request).await
        };
        Self { receipt, input }
    }

    async fn dispatch(&self, queue: &Queue, worker: &mut Worker) -> FrozenChild {
        let child = worker.dispatch_frozen(queue, self.run()).await;
        let request = research_frame(&child).await;
        let mut frame = parse_record(&request, 1_048_576).unwrap();
        let expression =
            FactorExpr::compile(frame["input"]["expression"].as_str().unwrap()).unwrap();
        assert_eq!(
            expression.fingerprint(),
            self.input["graph"].as_str().unwrap()
        );
        frame["input"]["expression"] = json!(expression.canonical());
        assert_eq!(
            frame,
            json!({
                "protocol":"ONLYALPHA_TIME_SERIES_PIPE_V1",
                "scope":{"run":self.run(),"attempt":child.attempt,"worker":worker.events[0]["worker_id"],
                    "number":1,"generation":worker.events[0]["generation"],
                    "binding":self.receipt["binding_fingerprint"]},
                "input":self.input,
            })
        );
        child
    }

    async fn retire(&self, worker: &mut Worker, child: &FrozenChild) {
        let id = &self.receipt["command_id"];
        let mut request = encode_record(
            &json!({"request_id":self.run(),"op":"cancel_research","body":{"command_id":id}}),
            1023,
        )
        .unwrap();
        request.push(b'\n');
        timeout(WAIT, worker.input.write_all(&request))
            .await
            .unwrap()
            .unwrap();
        loop {
            let reply = worker.frame().await;
            if reply["event"] != "renewed" {
                assert_eq!(
                    reply,
                    json!({"request_id":self.run(),
                    "result":{"command_id":id,"cancellation_recorded":true}})
                );
                break;
            }
        }
        let event = worker.event("cancelled").await;
        child.assert_reaped(&event);
        assert_eq!(event["signal"], Signal::KILL.as_raw());
    }
}

// 在 Worker 启动之前从绑定的物化结果独立重开每一根价格，防止只对上标识却错发内容。
async fn expected_input(frozen: &Value, request: &Value) -> Value {
    let spec = &frozen["specification"];
    let source = crate::research_novelty::single_source(request);
    let input = DatasetInput {
        scope: &source["source_scope"],
        source_revision_fingerprint: source["source_revision_fingerprint"].as_str().unwrap(),
        observations_start_ns: request["observations_start_ns"].as_i64().unwrap(),
        observations_end_ns: request["observations_end_ns"].as_i64().unwrap(),
        warmup_rows: frozen["warmup_rows"].as_u64().unwrap().try_into().unwrap(),
        forecast_bars: request["forecast_bars"]
            .as_u64()
            .unwrap()
            .try_into()
            .unwrap(),
    };
    let dataset = observe_dataset(frozen["materialization_id"].as_str().unwrap(), input)
        .await
        .unwrap();
    assert_eq!(
        dataset.snapshot_fingerprint(),
        spec["dataset_snapshot_fingerprint"].as_str().unwrap()
    );
    assert_eq!(dataset.manifest(), &frozen["dataset_manifest"]);
    assert_eq!(dataset.lineage(), &frozen["dataset_lineage"]);
    let rows = dataset
        .bars()
        .iter()
        .map(|bar| {
            assert_eq!(bar.instrument_id().to_string(), "BTCUSDT.BINANCE");
            let end = i64::try_from(bar.bar_end().timestamp().total_nanoseconds()).unwrap();
            json!([end, bar.to_record()["close"]["value"]])
        })
        .collect::<Vec<_>>();
    assert_eq!(rows.len(), 12);
    json!({
        "instrument":"BTCUSDT.BINANCE","rows":rows,"warmup":frozen["warmup_rows"],
        "snapshot":dataset.snapshot_fingerprint(),"revision":spec["revision"]["revision_fingerprint"],
        "expression":spec["candidate"]["expression"],"graph":spec["candidate"]["graph_fingerprint"],
        "observations_start_ns":request["observations_start_ns"],
        "observations_end_ns":request["observations_end_ns"],
        "forecast_bars":request["forecast_bars"],"sampling":request["sampling"],"study":spec["study"],
    })
}

pub(super) async fn exercise() {
    let mut queue = timeout(WAIT, Queue::open()).await.unwrap();
    let manual = [backtest().await, backtest().await];
    let prepared = [
        research(&ResearchFixture::new().await).await,
        research(&ResearchFixture::new().await).await,
    ];
    let a = binary("A");
    let gen_a = required("ONLYALPHA_STORAGE_TEST_RUNTIME_GENERATION");
    let gen_b = required("ONLYALPHA_STORAGE_TEST_RUNTIME_GENERATION_B");
    assert_ne!(gen_a, gen_b);
    let mut selection = GenerationRestore::new(&a, &gen_a, &gen_b, unique_command().as_str());
    selection.switch_to(&binary("B"));
    let other = ResearchFixture::for_artifact(binary("B"), gen_b.clone()).await;
    let other_request = research(&other).await;
    queue.verify_all(&[]).await;
    let at = Time::current(&queue).await;
    let b = Job::admit(&queue, "B", RESEARCH, &other_request, at).await;
    assert_eq!(
        selection.restore().unwrap()["generation_fingerprint"],
        gen_a
    );
    let mut study = [
        Job::admit(&queue, "A", RESEARCH, &prepared[0], at).await,
        Job::admit(&queue, "A", RESEARCH, &prepared[1], at).await,
    ];
    let mut backtests = [
        Job::admit(&queue, "A", BACKTEST, &manual[0], at).await,
        Job::admit(&queue, "A", BACKTEST, &manual[1], at).await,
    ];
    for jobs in [&mut study, &mut backtests] {
        jobs.sort_unstable_by(|left, right| left.run().cmp(right.run()));
    }
    let mut runs = [
        (BACKTEST, backtests[0].run(), "QUEUED"),
        (BACKTEST, backtests[1].run(), "QUEUED"),
        (RESEARCH, study[0].run(), "QUEUED"),
        (RESEARCH, study[1].run(), "QUEUED"),
        (RESEARCH, b.run(), "QUEUED"),
    ];
    let (mut holder, connection) = isolated_config().connect(NoTls).await.unwrap();
    let driver = tokio::spawn(connection);
    let locked = holder.transaction().await.unwrap();
    let first = locked
        .query(
            "SELECT run_id::text FROM public.backtest_run WHERE state='QUEUED'
         AND run_id IN ($1::text::uuid,$2::text::uuid)
         ORDER BY queued_at,run_id FOR UPDATE NOWAIT",
            &[&runs[0].1, &runs[1].1],
        )
        .await
        .unwrap();
    assert_eq!(
        first
            .iter()
            .map(|r| r.get::<_, &str>(0))
            .collect::<Vec<_>>(),
        [runs[0].1, runs[1].1]
    );
    let pages = Pages {
        runs: std::array::from_fn(|i| runs[i].1.as_bytes().try_into().unwrap()),
        at: at.binary,
    };
    let mut worker = Worker::start(&queue, &runs, Fault::Mixed(pages)).await;
    for page in 0..2 {
        let stage = Stage::start("observe");
        let gate = worker.locked().await;
        gate.send(()).unwrap();
        drop(stage);
        if page == 0 {
            for job in &backtests {
                let skipped = worker.event("candidate_skipped").await;
                assert_eq!(skipped["run_id"], job.run());
                assert_eq!(skipped["reason"], "UNRESOLVED");
            }
        }
    }
    let children = [
        study[0].dispatch(&queue, &mut worker).await,
        study[1].dispatch(&queue, &mut worker).await,
    ];
    for (job, child) in study.iter().zip(&children) {
        job.retire(&mut worker, child).await;
    }
    let events = worker.finish(false).await;
    assert!(!events.iter().any(|e| matches!(
        e["event"].as_str(),
        Some("attempt_failed" | "candidate_verified" | "idle")
    )));
    for name in [
        "candidate_skipped",
        "claimed",
        "child_started",
        "dispatched",
        "stopped",
        "cancelled",
    ] {
        assert_eq!(events.iter().filter(|e| e["event"] == name).count(), 2);
    }
    locked.rollback().await.unwrap();
    drop(holder);
    driver.await.unwrap().unwrap();

    runs[2].2 = "CANCELLED";
    runs[3].2 = "CANCELLED";
    queue.verify_all(&runs).await;
    for (job, child) in study.iter().zip(&children) {
        let attempts = queue.attempts(job.run(), &["CANCELLED"]).await;
        assert_eq!(attempts[0].0, child.attempt);
        assert_eq!(events[0]["worker_id"], attempts[0].1);
        queue.unpublished(&job.receipt).await;
    }
    for job in &backtests {
        spot::attempts(&queue, job.run(), &[]).await;
        queue.unpublished_job(BACKTEST, &job.receipt).await;
    }
    cancel_manual(&backtests[0].receipt).await;
    runs[0].2 = "CANCELLED";
    Worker::cancel_before_claim(&queue, &runs, "cancel_backtest", &backtests[1].receipt).await;
    runs[1].2 = "CANCELLED";
    queue.verify_all(&runs).await;
    spot::attempts(&queue, backtests[1].run(), &[]).await;
    queue.unpublished_job(BACKTEST, &backtests[1].receipt).await;
    cancel_manual(&backtests[1].receipt).await;
    queue.attempts(b.run(), &[]).await;
    cancel(&other, &b.receipt).await;
    runs[4].2 = "CANCELLED";
    queue.verify_all(&runs).await;
    queue.unpublished(&b.receipt).await;
    queue.close().await;
}
