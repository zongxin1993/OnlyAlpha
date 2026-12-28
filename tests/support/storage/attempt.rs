//! 黑盒接管。业务行只经产品入口创建和取消。发布约束反例仅在原作业的回滚事务内执行。

use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    net::{IpAddr, Ipv4Addr},
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use onlyalpha::publication::{self, Observation};
use onlyalpha_json::{Value, json, parse_record};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream, unix::pipe::Receiver},
    sync::{mpsc, oneshot},
    task::JoinSet,
    time::timeout,
};
use tokio_postgres::{Client, Config, NoTls, config::Host, error::SqlState};

use super::{
    NODE_DSN, RunCommandKind, WAIT,
    admission_recovery::write_frame,
    claim_sql::tables,
    confirmation_commit_reply::relay_dsn,
    derived_run, isolated_config, required,
    research_novelty::ResearchFixture,
    research_operator::Operator,
    runtime_generation::{GenerationRestore, binary},
    unique_command, wire,
    worker::diagnostics::{Supervisor, only_idle},
};

type History = BTreeMap<(String, String), (String, i64, String, String)>;

fn admitted(kind: &str, receipt: &Value) {
    let command = receipt["command_id"].as_str().unwrap();
    let run = receipt["run_id"].as_str().unwrap();
    assert_eq!(run, derived_run(kind, command));
    super::report(format_args!("receipt {kind} {run} {command}"));
}

include!("../../issue/test_attempt_queue_boundary.rs");

#[path = "../../../src/storage/postgres/session/limits.rs"]
mod limits;
mod mixed;
mod renewal;
pub(super) mod spot;

include!("../../issue/test_attempt_spot_limit.rs");

include!("../../issue/test_attempt_spot_budget.rs");

include!("../../issue/test_attempt_spot_identity.rs");

include!("../../issue/test_attempt_spot_failure.rs");

include!("../../issue/test_attempt_mixed_queue.rs");

include!("../../issue/test_attempt_renewal_expiry.rs");

include!("../../issue/test_attempt_renewal_timeout.rs");

include!("../../issue/test_storage_takeover_spot_replays_original_run.rs");

pub(super) fn table_for(kind: &str) -> &'static str {
    match kind {
        "RESEARCH" => "research_run",
        "BACKTEST" => "backtest_run",
        _ => panic!("未知作业类型"),
    }
}

pub(super) struct Queue {
    pub(super) client: Client,
    driver: tokio::task::JoinHandle<Result<(), tokio_postgres::Error>>,
    baseline: History,
}

const LEASE_TERM: Duration = Duration::from_secs(120);
// 宿主单调时钟与 PostgreSQL 的 clock_timestamp() 可有偏差。整轮只给一次
// 复查预算，任何一次查询仍受 WAIT 和本轮固定截止双重限制。
const LEASE_OBSERVATION_LIMIT: Duration = LEASE_TERM.saturating_add(WAIT);

// 数据库返回的剩余时间只用于安排下一次观察。等待期间原 Attempt 必须保持不变。
fn lease_wait(
    previous: Option<(&str, i64)>,
    attempt: &str,
    remaining_us: i64,
    elapsed: Duration,
) -> Result<Option<Duration>, &'static str> {
    if let Some((original, last_us)) = previous {
        if attempt != original {
            return Err("等待期间 Attempt 已变更");
        }
        if remaining_us >= last_us {
            return Err("数据库租约时钟未向前推进");
        }
    }
    if remaining_us > LEASE_TERM.as_micros() as i64 {
        return Err("剩余时间超过原租期");
    }
    if elapsed >= LEASE_OBSERVATION_LIMIT {
        return Err("原租约观察超时");
    }
    Ok((remaining_us > 0).then(|| Duration::from_micros(remaining_us as u64)))
}

include!("../../issue/test_attempt_lease_deadline.rs");

impl Queue {
    pub(super) async fn consumed(&self, job: &Value) -> bool {
        let ids = [
            job["preparation_command_id"].as_str().unwrap(),
            job["command_id"].as_str().unwrap(),
        ];
        let runs = ["RESEARCH", "BACKTEST"].map(|kind| derived_run(kind, ids[1]));
        self.client
            .query_one(
                "WITH ids AS (SELECT unnest(ARRAY[$1::text,$2::text])::uuid AS reserved_id),
                 runs AS (SELECT unnest(ARRAY[$3::text,$4::text])::uuid AS reserved_run)
             SELECT EXISTS(SELECT FROM public.product_command_admission a JOIN ids i ON a.command_id=i.reserved_id)
                OR EXISTS(SELECT FROM public.product_command_receipt c JOIN ids i ON c.command_id=i.reserved_id)
                OR EXISTS(SELECT FROM public.research_preparation p JOIN ids i ON p.command_id=i.reserved_id
                   OR COALESCE(p.accepted_payload::jsonb->'input'->>'research_command_id',
                               p.accepted_payload::jsonb->'input'->>'backtest_command_id')::uuid=i.reserved_id)
                OR EXISTS(SELECT FROM public.research_run r JOIN runs d ON r.run_id=d.reserved_run)
                OR EXISTS(SELECT FROM public.backtest_run b JOIN runs d ON b.run_id=d.reserved_run)",
                &[&ids[0], &ids[1], &runs[0], &runs[1]],
            )
            .await
            .unwrap()
            .get(0)
    }

    async fn ledger(&self) -> Vec<(String, String)> {
        // 只保留行的校验值。逐行及重复数一起比较，不把业务正文写入日志。
        let sql=["product_command_admission","product_command_receipt","integration",
            "research_preparation","research_novelty_admission","backtest_source_authorization",
            "research_run","backtest_run","research_run_attempt","backtest_run_attempt"]
            .map(|table|format!("SELECT '{table}'::text, encode(sha256(convert_to(to_jsonb(t)::text,'UTF8')),'hex') FROM public.{table} t"))
            .join(" UNION ALL ");
        let mut rows: Vec<_> = self
            .client
            .query(&format!("{sql} ORDER BY 1,2"), &[])
            .await
            .unwrap()
            .iter()
            .map(|row| (row.get(0), row.get(1)))
            .collect();
        let journal = std::path::PathBuf::from(required("ONLYALPHA_SEMANTIC_STORE_ROOT"))
            .join("runtime/generation-events.jsonl");
        rows.push((
            "generation-events".to_owned(),
            crate::sha256(&std::fs::read(journal).unwrap()),
        ));
        rows
    }

    async fn reject_write(
        &self,
        operator: &mut Operator,
        op: &str,
        request: &Value,
        before: &[(String, String)],
    ) {
        let sent = operator.send(op, request).await;
        let (received, result) = operator.receive().await;
        assert_eq!(sent, received);
        assert_eq!(result.unwrap_err()["code"], "CONFLICT", "{op}");
        assert_eq!(self.ledger().await, before, "{op} 越界请求修改了账本或作业");
    }

    pub(super) async fn reject_outside_scope(&self, op: &str, body: &Value, other: &Value) {
        const ACTOR: &str = "onlyalpha-storage-operator";
        let preparation = &body["preparation_command_id"];
        let future = match op {
            "prepare_research" => &body["command_id"],
            "prepare_backtest" => &body["input"]["backtest_command_id"],
            _ => panic!("未知准备操作"),
        };
        let job = json!({"preparation_command_id":preparation,"command_id":future});
        assert!(!self.consumed(&job).await, "原命令对已使用");
        assert_ne!(binary("A"), binary("B"));
        let before = self.ledger().await;
        // 同一合法准备请求随后由 A 的授权主体提交。来源登记单独覆盖不绑定作业的写入口。
        let source = json!({"command_id":unique_command().as_str(),
            "integration_id":unique_command().as_str(),"type_id":"binance.spot.market_data"});
        for (image, actor) in [("B", ACTOR), ("A", "onlyalpha-other-operator")] {
            let mut operator = Operator::open(&binary(image), actor);
            self.reject_write(&mut operator, "register_data_source", &source, &before)
                .await;
            self.reject_write(&mut operator, op, body, &before).await;
            operator.close().await;
        }

        // 不提交另一笔完整的命令对。另一笔可能尚未受理，也可能已终结。
        let mut operator = Operator::open(&binary("A"), ACTOR);
        let unallocated = json!(unique_command().as_str());
        for (prepare_id, command_id) in [
            (preparation, &unallocated),
            (preparation, &other["command_id"]),
            (&other["preparation_command_id"], future),
            (future, preparation),
        ] {
            let mut request = body.clone();
            request["preparation_command_id"] = prepare_id.clone();
            if op == "prepare_research" {
                request["command_id"] = command_id.clone();
            } else {
                request["input"]["backtest_command_id"] = command_id.clone();
            }
            self.reject_write(&mut operator, op, &request, &before)
                .await;
        }
        operator.close().await;
        assert!(!self.consumed(&job).await, "越界请求消耗了原命令对");
    }

    pub(super) async fn open() -> Self {
        let _stage = super::Stage::start("lock");
        onlyalpha::storage::preflight()
            .await
            .expect("接管组应用预检失败");
        let (client, connection) = isolated_config().connect(NoTls).await.unwrap();
        let driver = tokio::spawn(connection);
        let row = client.query_one(
            "SELECT pg_try_advisory_lock(hashtextextended('onlyalpha.storage-takeover:' || current_database(),0)),
                    (SELECT count(*)=1 FROM public.research_deployment_semantic_store_binding
                     WHERE semantic_store_id=$1::text::uuid)",
            &[&required("ONLYALPHA_POSTGRES_SEMANTIC_STORE_ID")],
        ).await.unwrap();
        assert!(
            row.get::<_, bool>(0) && row.get::<_, bool>(1),
            "隔离环境未独占或语义库错配"
        );
        let baseline = Self::history(&client, &[]).await;
        Self {
            client,
            driver,
            baseline,
        }
    }

    // 同一个快照覆盖两类 Run，包括没有 ACTIVE 的 RUNNING 和 CANCEL_REQUESTED。
    async fn history(client: &Client, expected: &[(&str, &str, &str)]) -> History {
        let rows = client.query(
            "WITH runs AS (
                SELECT 'RESEARCH' kind,run_id,state,revision FROM public.research_run UNION ALL
                SELECT 'BACKTEST',run_id,state,revision FROM public.backtest_run
             ), attempts AS (
                SELECT 'RESEARCH' kind,run_id,attempt_number,attempt_id,worker_instance_id,state,attempt_number::bigint fence,
                       claimed_at,last_heartbeat_at,lease_expires_at,finished_at,failure_phase,failure_code,failure_detail
                  FROM public.research_run_attempt UNION ALL
                SELECT 'BACKTEST',run_id,attempt_number,attempt_id,worker_instance_id,state,fencing_token,
                       claimed_at,last_heartbeat_at,lease_expires_at,finished_at,NULL::text,failure_code,failure_detail
                  FROM public.backtest_run_attempt
             ), receipts AS (
                SELECT c.command_id,c.outcome_id,c.outcome_kind
                FROM public.product_command_receipt c
                JOIN public.product_command_admission d USING (command_id,command_kind,command_fingerprint)
                WHERE c.command_kind='CREATE_'||c.outcome_kind
                  AND c.outcome_kind IN ('RESEARCH_RUN','BACKTEST_RUN')
             )
             SELECT r.kind,r.run_id::text,r.state,r.revision,
                    coalesce(jsonb_agg(to_jsonb(a) ORDER BY a.attempt_number) FILTER (WHERE a.attempt_id IS NOT NULL),'[]')::text,
                    coalesce(bool_or(a.state='ACTIVE'),false), c.command_id::text
             FROM runs r LEFT JOIN attempts a USING (kind,run_id)
             FULL JOIN receipts c ON c.outcome_id=r.run_id::text AND c.outcome_kind=r.kind||'_RUN'
             GROUP BY r.kind,r.run_id,r.state,r.revision,c.command_id", &[],
        ).await.unwrap();
        let mut history = BTreeMap::new();
        let mut runs = BTreeSet::new();
        let mut commands = BTreeSet::new();
        let mut pending = BTreeMap::new();
        for &(kind, id, state) in expected {
            assert!(matches!(kind, "RESEARCH" | "BACKTEST"));
            assert!(
                pending
                    .insert((kind.to_owned(), id.to_owned()), state)
                    .is_none(),
                "本例工作集重复"
            );
        }
        for row in rows {
            let key: (String, String) = (row.get(0), row.get(1));
            let state: String = row.get(2);
            let command: String = row.get(6);
            assert_eq!(key.1, derived_run(&key.0, &command), "作业与原命令错绑");
            assert!(runs.insert(key.1.clone()), "Run 身份重复");
            assert!(commands.insert(command.clone()), "作业命令重复");
            if let Some(expected_state) = pending.remove(&key) {
                assert_eq!(state, expected_state, "本例 Run 状态与预期不符");
            } else {
                assert!(
                    matches!(state.as_str(), "FAILED" | "CANCELLED" | "COMPLETED")
                        && !row.get::<_, bool>(5),
                    "发现本例之外可能进入调度的工作，拒绝启动"
                );
                assert!(
                    history
                        .insert(key, (state, row.get(3), row.get(4), command))
                        .is_none()
                );
            }
        }
        assert!(pending.is_empty(), "本例 Run 状态不完整");
        history
    }

    pub(super) async fn verify_all(&self, expected: &[(&str, &str, &str)]) {
        assert_eq!(Self::history(&self.client, expected).await, self.baseline);
    }

    pub(super) async fn close(self) {
        self.writer(0).await;
        assert!(self.client.query_one(
            "SELECT pg_advisory_unlock(hashtextextended('onlyalpha.storage-takeover:' || current_database(),0))",
            &[],
        ).await.unwrap().get::<_,bool>(0));
        // 等待本例的观察连接结束。下一例仍须独立核对服务端会话和队列。
        drop(self.client);
        timeout(WAIT, self.driver)
            .await
            .expect("队列观察连接未按时退出")
            .expect("队列观察任务异常退出")
            .expect("队列观察连接异常断开");
    }

    pub(super) async fn controls(&self, expected: &[(&str, &str, &str)]) -> Vec<(i64, String)> {
        self.verify_all(expected).await;
        let mut controls = Vec::new();
        for &(kind, run, _) in expected {
            let table = table_for(kind);
            let row = self.client.query_one(
                &format!("SELECT revision,coalesce((SELECT jsonb_agg(to_jsonb(a) ORDER BY attempt_number)
                     FROM public.{table}_attempt a WHERE a.run_id=r.run_id),'[]')::text
                 FROM public.{table} r WHERE run_id=$1::text::uuid"),
                &[&run]
            ).await.unwrap();
            controls.push((row.get(0), row.get(1)));
        }
        controls
    }

    pub(super) async fn verify(&self, id: &str, state: &str) {
        self.verify_all(&[("RESEARCH", id, state)]).await;
    }

    pub(super) async fn writer_sessions(&self) -> Vec<i32> {
        self.client
            .query(
                "SELECT pid FROM pg_catalog.pg_locks
             WHERE locktype='advisory' AND classid=1329199301::oid AND objid=5::oid
               AND objsubid=2 AND granted AND mode='ExclusiveLock'
               AND database=(SELECT oid FROM pg_database WHERE datname=current_database())",
                &[],
            )
            .await
            .unwrap()
            .iter()
            .map(|row| row.get(0))
            .collect()
    }

    pub(super) async fn writer(&self, expected: i64) {
        assert_eq!(
            self.writer_sessions().await.len() as i64,
            expected,
            "单写会话归属不明确"
        );
    }

    pub(super) async fn attempts(&self, run: &str, states: &[&str]) -> Vec<(String, String)> {
        let rows = self.client.query(
            "SELECT attempt_id::text,worker_instance_id::text,attempt_number,state,
                    (attempt_number=1 OR lag(finished_at) OVER (ORDER BY attempt_number)<=claimed_at) AND
                    last_heartbeat_at>=claimed_at AND lease_expires_at=last_heartbeat_at+interval '120 seconds' AND
                    CASE WHEN state='ACTIVE' THEN finished_at IS NULL
                         WHEN state='EXPIRED' THEN finished_at>=lease_expires_at AND failure_code='LEASE_EXPIRED'
                             AND failure_phase='OPERATIONAL' AND failure_detail='租约已过期'
                         WHEN state IN ('CANCELLED','SUCCEEDED') THEN finished_at>=last_heartbeat_at
                              AND finished_at<lease_expires_at AND failure_code IS NULL
                              AND failure_phase IS NULL AND failure_detail IS NULL
                         WHEN state='FAILED' THEN finished_at>=last_heartbeat_at AND finished_at<lease_expires_at AND failure_code IS NOT NULL
                         ELSE false END
             FROM public.research_run_attempt WHERE run_id=$1::text::uuid ORDER BY attempt_number",
            &[&run],
        ).await.unwrap();
        assert_eq!(rows.len(), states.len());
        rows.iter()
            .enumerate()
            .map(|(index, row)| {
                assert_eq!(row.get::<_, i32>(2), index as i32 + 1);
                assert_eq!(row.get::<_, &str>(3), states[index]);
                assert!(row.get::<_, bool>(4));
                (row.get(0), row.get(1))
            })
            .collect()
    }

    // 从不可变来源逐条重开，不能仅凭最后一行或控制帧推断续租次数。
    pub(super) async fn research_heartbeats(
        &self,
        run: &str,
        attempts: &[(String, String)],
        expected: &[(&str, usize)],
    ) {
        let rows = self.client.query(
            "SELECT h.operation,s.state,s.last_heartbeat_at,s.lease_expires_at,
                    h.native_locator=s.attempt_id::text AND s.run_id=a.run_id
                    AND s.worker_instance_id=a.worker_instance_id AND s.attempt_number=a.attempt_number
                    AND s.claimed_at=a.claimed_at AND s.lease_expires_at=s.last_heartbeat_at+interval '120 seconds'
                    AND (s.state<>'ACTIVE' OR (s.finished_at IS NULL AND s.failure_phase IS NULL
                         AND s.failure_code IS NULL AND s.failure_detail IS NULL)),
                    a.attempt_id::text,a.worker_instance_id::text,a.attempt_number,a.claimed_at,
                    to_jsonb(s)=to_jsonb(a)
             FROM public.research_source_history h
             CROSS JOIN LATERAL jsonb_populate_record(NULL::public.research_run_attempt,h.source_row) s
             LEFT JOIN public.research_run_attempt a ON a.attempt_id=s.attempt_id AND a.run_id=$1::text::uuid
             WHERE h.source_family='RESEARCH_ATTEMPT' AND h.source_row->>'run_id'=$1
             ORDER BY h.event_index",
            &[&run],
        ).await.unwrap();
        assert_eq!(attempts.len(), expected.len());
        let mut history = rows.iter();
        for (i, ((attempt, worker), &(state, renewals))) in
            attempts.iter().zip(expected).enumerate()
        {
            let mut heartbeat = None;
            assert!(matches!(
                state,
                "ACTIVE" | "EXPIRED" | "FAILED" | "CANCELLED" | "SUCCEEDED"
            ));
            let last = renewals + usize::from(state != "ACTIVE");
            for index in 0..=last {
                let row = history.next().expect("缺少原认领、心跳或收尾记录");
                assert_eq!(
                    row.get::<_, &str>(0),
                    if index == 0 { "INSERT" } else { "UPDATE" }
                );
                assert_eq!(
                    row.get::<_, &str>(1),
                    if index == last { state } else { "ACTIVE" }
                );
                assert!(row.get::<_, bool>(4), "Attempt 来源与原行不符");
                assert_eq!(row.get::<_, &str>(5), attempt);
                assert_eq!(row.get::<_, &str>(6), worker);
                assert_eq!(row.get::<_, i32>(7), i as i32 + 1);
                let beat = row.get::<_, std::time::SystemTime>(2);
                let expires = row.get::<_, std::time::SystemTime>(3);
                match heartbeat {
                    None => assert_eq!(beat, row.get::<_, std::time::SystemTime>(8)),
                    Some((before, end)) if index <= renewals => {
                        assert!(before < beat && beat < end)
                    }
                    Some(previous) => assert_eq!(previous, (beat, expires)),
                }
                heartbeat = Some((beat, expires));
                if index == last {
                    assert!(row.get::<_, bool>(9), "最后一条来源未还原当前 Attempt");
                }
            }
        }
        assert!(history.next().is_none(), "原 Run 存在额外的 Attempt 写入");
    }

    pub(super) async fn unpublished(&mut self, receipt: &Value) {
        self.unpublished_job("RESEARCH", receipt).await;
    }

    // 只使用当前隔离空间及原命令创建的行，先取单写锁，再锁原 Run。
    // 所有拒绝检查都显式回滚，断言失败时由 Transaction 的 Drop 兜底。
    async fn publication_probe(
        &mut self,
        kind: &str,
        run: &str,
    ) -> tokio_postgres::Transaction<'_> {
        self.writer(0).await;
        let tx = self.client.transaction().await.unwrap();
        limits::apply(&tx).await.unwrap();
        assert!(
            tx.query_one("SELECT pg_try_advisory_xact_lock(1329199301,5)", &[])
                .await
                .unwrap()
                .get::<_, bool>(0)
        );
        let table = table_for(kind);
        tx.query_one(
            &format!(
                "SELECT run_id FROM public.{table} WHERE run_id=$1::text::uuid FOR UPDATE NOWAIT"
            ),
            &[&run],
        )
        .await
        .unwrap();
        tx.batch_execute("SET LOCAL ROLE onlyalpha_job_publisher")
            .await
            .unwrap();
        tx
    }

    async fn reject_orphan_success(&mut self, kind: &str, run: &str, attempt: &str) {
        let expected = [(kind, run, "RUNNING")];
        let before = self.controls(&expected).await;
        let tx = self.publication_probe(kind, run).await;
        let table = table_for(kind);
        let sql = format!(
            "UPDATE public.{table}_attempt SET state='SUCCEEDED',finished_at=clock_timestamp()
             WHERE run_id=$1::text::uuid AND attempt_id=$2::text::uuid AND state='ACTIVE'
               AND lease_expires_at>clock_timestamp()"
        );
        let changed = tx.execute(&sql, &[&run, &attempt]).await.unwrap();
        assert_eq!(
            changed, 1,
            "必须真实命中原 ACTIVE，不能把零更新当作约束拒绝"
        );
        let check = tx.batch_execute("SET CONSTRAINTS ALL IMMEDIATE").await;
        tx.rollback().await.unwrap();
        let error = check.expect_err("无正式发布的成功 Attempt 未被拒绝");
        let error = error.as_db_error().unwrap();
        assert_eq!(error.code(), &SqlState::RAISE_EXCEPTION);
        assert_eq!(
            error.message(),
            "JOB_SUCCESSFUL_ATTEMPT_PUBLICATION_MISMATCH"
        );
        assert_eq!(self.controls(&expected).await, before);
    }

    async fn reject_result_mutation(&mut self, kind: &str, run: &str) {
        for (table, column) in [
            ("job_frozen_binding", "payload"),
            ("job_result_member", "content"),
            ("job_publication", "manifest_payload"),
        ] {
            for op in [
                format!("UPDATE public.{table} SET {column}={column}"),
                format!("DELETE FROM public.{table}"),
            ] {
                let tx = self.publication_probe(kind, run).await;
                let result = tx
                    .execute(
                        &format!("{op} WHERE job_kind=$1 AND run_id=$2::text::uuid"),
                        &[&kind, &run],
                    )
                    .await;
                tx.rollback().await.unwrap();
                let error = result.expect_err("发布角色不应允许修改或删除已发布原件");
                assert_eq!(error.code(), Some(&SqlState::INSUFFICIENT_PRIVILEGE));
            }
        }
        // 发布角色有权更新 Attempt 收尾列。用合法列验证不可变约束本身也能拒绝。
        let tx = self.publication_probe(kind, run).await;
        let table = table_for(kind);
        let sql = format!(
            "UPDATE public.{table}_attempt SET finished_at=finished_at+interval '1 microsecond'
             WHERE run_id=$1::text::uuid AND state='SUCCEEDED'"
        );
        let changed = tx.execute(&sql, &[&run]).await.unwrap();
        assert_eq!(changed, 1);
        let check = tx.batch_execute("SET CONSTRAINTS ALL IMMEDIATE").await;
        tx.rollback().await.unwrap();
        let error = check.expect_err("已完成的 Attempt 不得改写");
        let error = error.as_db_error().unwrap();
        assert_eq!(error.code(), &SqlState::RAISE_EXCEPTION);
        assert_eq!(error.message(), "JOB_TERMINAL_IMMUTABLE");
    }

    pub(super) async fn unpublished_job(&mut self, kind: &str, receipt: &Value) {
        let run = receipt["run_id"].as_str().unwrap();
        let table = table_for(kind);
        let tx = self.client.transaction().await.unwrap();
        tx.query_one(
            &format!(
                "SELECT run_id::text FROM public.{table}
                      WHERE run_id=$1::text::uuid FOR UPDATE NOWAIT"
            ),
            &[&run],
        )
        .await
        .unwrap();
        tx.batch_execute("SET LOCAL ROLE onlyalpha_job_reader")
            .await
            .unwrap();
        let observed = tx.query_one(
            "SELECT b.binding_fingerprint,b.specification_fingerprint,
                NOT EXISTS(SELECT FROM public.job_result_member m WHERE m.job_kind=b.job_kind AND m.run_id=b.run_id)
                AND NOT EXISTS(SELECT FROM public.job_publication p WHERE p.job_kind=b.job_kind AND p.run_id=b.run_id)
             FROM public.job_frozen_binding b WHERE job_kind=$2 AND run_id=$1::text::uuid",
             &[&run,&kind]).await.unwrap();
        assert_eq!(receipt["binding_fingerprint"], observed.get::<_, &str>(0));
        assert_eq!(
            receipt["specification_fingerprint"],
            observed.get::<_, &str>(1)
        );
        assert!(observed.get::<_, bool>(2));
        tx.rollback().await.unwrap();
    }

    // Recheck the actual lease at the deadline returned by PostgreSQL.
    // No test fast-forward or assumption that wall-clock time proves expiry.
    pub(super) async fn wait_for_expiry(&self, id: &str) {
        self.expiry("RESEARCH", id).await;
    }

    async fn expiry(&self, kind: &str, id: &str) {
        let _stage = super::Stage::start("lease");
        self.lease_boundary(kind, id, Duration::ZERO).await;
    }

    async fn lease_boundary(&self, kind: &str, id: &str, lead: Duration) {
        let sql = format!(
            "SELECT to_jsonb(a)::text,
                    ceil(extract(epoch FROM lease_expires_at-clock_timestamp())*1000000)::bigint
             FROM public.{}_attempt a WHERE attempt_id=$1::text::uuid AND state='ACTIVE'
               AND finished_at IS NULL AND lease_expires_at=last_heartbeat_at+interval '120 seconds'",
            table_for(kind)
        );
        let mut previous: Option<(String, i64)> = None;
        let start = tokio::time::Instant::now();
        let limit = start + LEASE_OBSERVATION_LIMIT;
        loop {
            let query_limit = (tokio::time::Instant::now() + WAIT).min(limit);
            let row = tokio::time::timeout_at(query_limit, self.client.query_one(&sql, &[&id]))
                .await
                .expect("读取原租约超时")
                .expect("无法确认唯一的 ACTIVE 租约");
            let attempt = row.get::<_, String>(0);
            let micros = row.get::<_, i64>(1);
            let prior = previous.as_ref().map(|(body, time)| (body.as_str(), *time));
            let now = tokio::time::Instant::now();
            let Some(delay) = lease_wait(prior, &attempt, micros, now - start)
                .unwrap_or_else(|reason| panic!("{reason}，剩余 {micros} 微秒"))
            else {
                return;
            };
            if delay <= lead {
                return;
            }
            let delay = delay - lead;
            previous = Some((attempt, micros));
            tokio::time::sleep_until((now + delay).min(limit)).await;
        }
    }

    pub(super) async fn admit(&self) -> (ResearchFixture, Value) {
        self.admit_next(&[]).await
    }

    pub(super) async fn admit_next(
        &self,
        existing: &[(&str, &str, &str)],
    ) -> (ResearchFixture, Value) {
        self.admit_for(existing, None).await
    }

    pub(super) async fn admit_for(
        &self,
        existing: &[(&str, &str, &str)],
        diagnostic: Option<(&Value, &Value)>,
    ) -> (ResearchFixture, Value) {
        self.verify_all(existing).await;
        let fixture = ResearchFixture::new().await;
        let request = if let Some((job, other)) = diagnostic {
            let request = fixture.request_for(job);
            self.reject_outside_scope("prepare_research", &request, other)
                .await;
            request
        } else {
            fixture.request()
        };
        let mut operator = fixture.operator();
        operator
            .call("prepare_research", &request)
            .await
            .expect("正式 Research 准备失败");
        assert_eq!(
            operator
                .call("issue_research_novelty", &request)
                .await
                .unwrap()["outcome"],
            "ADMIT"
        );
        let receipt = operator.call("admit_research", &request).await.unwrap();
        assert_eq!(receipt["command_id"], request["command_id"]);
        admitted("RESEARCH", &receipt);
        operator.close().await;
        if diagnostic.is_some() {
            let mut reader = fixture.operator();
            let observed = reader
                .call(
                    "observe_run",
                    &json!({"kind":"RESEARCH","command_id":request["command_id"]}),
                )
                .await
                .unwrap();
            assert_eq!(observed["state"], "ACCEPTED");
            assert_eq!(observed["receipt"], receipt);
            reader.close().await;
        }
        let mut all = existing.to_vec();
        all.push(("RESEARCH", receipt["run_id"].as_str().unwrap(), "QUEUED"));
        self.verify_all(&all).await;
        (fixture, receipt)
    }
}

pub(super) async fn cancel(fixture: &ResearchFixture, receipt: &Value) {
    let _stage = super::Stage::start("cancel_session");
    let mut operator = fixture.operator();
    let body = json!({"command_id": receipt["command_id"]});
    assert_eq!(
        operator.call("cancel_research", &body).await.unwrap(),
        json!({"command_id":receipt["command_id"],"cancellation_recorded":true})
    );
    operator.close().await;
}

include!("../../issue/test_attempt_research_history.rs");
include!("../../issue/test_serve_research.rs");

#[path = "../../api/test_http_publication.rs"]
mod http;

include!("../../issue/test_attempt_research_cancel.rs");

use super::research_dataset::fault::frozen::{INPUT_FAILURES, InputCopy, InputFault};

impl InputCopy {
    async fn for_run(queue: &Queue, run: &str) -> Self {
        let row = queue
            .client
            .query_one(
                "SELECT payload::jsonb->'prepared_inputs'->>'materialization_id'
             FROM public.research_factor_study_authorization WHERE run_id=$1::text::uuid",
                &[&run],
            )
            .await
            .unwrap();
        Self::new(row.get(0))
    }
}

async fn rejects_unprepared_run(queue: &mut Queue, receipt: &Value) {
    let run = receipt["run_id"].as_str().unwrap();
    let generation = required("ONLYALPHA_STORAGE_TEST_RUNTIME_GENERATION");
    let expected = [("RESEARCH", run, "QUEUED")];
    let mut copy = InputCopy::for_run(queue, run).await;
    let original = queue.controls(&expected).await;
    assert_eq!(original, [(0, "[]".to_owned())]);
    for (fault, _, reason) in INPUT_FAILURES {
        copy.inject(fault);
        let rejection = match reason {
            Some(reason) => Rejection::Skipped(run, reason),
            None => Rejection::Unavailable,
        };
        let events = worker_all(
            queue,
            &expected,
            "A",
            Fault::None,
            Some(&copy.root),
            Some(rejection),
        )
        .await;
        // 除就绪和预期的跳过帧外，不能有认领、派发或发布等事件。
        assert_eq!(events[0]["generation"], generation);
        assert_eq!(
            events.len(),
            if reason.is_some() { 2 } else { 1 },
            "{fault:?}"
        );
        assert_eq!(queue.controls(&expected).await, original, "{fault:?}");
        queue.attempts(run, &[]).await;
        queue.unpublished(receipt).await;
    }
}

async fn assert_dispatch(queue: &Queue, events: &[Value], run: &str) -> String {
    let identities = queue.attempts(run, &["ACTIVE"]).await;
    let (attempt, owner) = &identities[0];
    for kind in ["claimed", "candidate_verified"] {
        let matches = events
            .iter()
            .filter(|e| e["event"] == kind)
            .collect::<Vec<_>>();
        assert_eq!(matches.len(), 1);
        let event = matches[0];
        assert_eq!(event["run_id"], run);
        assert_eq!(event["attempt_id"], attempt.as_str());
        assert_eq!(event["worker_id"], owner.as_str());
        assert_eq!(event["attempt_number"], 1);
        assert_eq!(event["fencing_token"], event["attempt_number"]);
        assert_eq!(
            event["generation"],
            required("ONLYALPHA_STORAGE_TEST_RUNTIME_GENERATION")
        );
        if kind == "candidate_verified" {
            assert_eq!(event["reaped"], true);
        }
    }
    attempt.clone()
}

pub(super) async fn assert_published(kind: &str, receipt: &Value, attempt: &str, event: &Value) {
    let run = receipt["run_id"].as_str().unwrap();
    assert_eq!(event["event"], "published");
    assert_eq!(event["kind"], kind);
    assert_eq!(event["run_id"], run);
    assert_eq!(event["attempt_id"], attempt);
    let kind = match kind {
        "RESEARCH" => RunCommandKind::Research,
        "BACKTEST" => RunCommandKind::Backtest,
        _ => panic!("未知作业类型"),
    };
    assert_readback(
        kind,
        run,
        attempt,
        event["publication_fingerprint"].as_str().unwrap(),
        receipt["binding_fingerprint"].as_str().unwrap(),
    )
    .await;
}

// 原 Worker 已退出。分别经独立低权限读者和错误主体读取，不复用写端的候选。
async fn assert_readback(
    kind: RunCommandKind,
    run: &str,
    attempt: &str,
    fingerprint: &str,
    binding: &str,
) {
    let id = crate::CommandId::parse(run).unwrap();
    let other =
        crate::AuthenticatedSubject::from_authenticated_identity("unrelated-operator").unwrap();
    assert!(matches!(
        publication::read(&other, kind, &id).await,
        Err(publication::Error::Denied)
    ));
    let published = publication::read(&crate::subject(), kind, &id)
        .await
        .unwrap();
    assert_eq!(published.attempt().as_str(), attempt);
    assert_eq!(published.fingerprint(), fingerprint);
    assert_eq!(
        crate::sha256(&onlyalpha_json::compact_bytes(published.binding())),
        binding
    );
    let keys = match kind {
        RunCommandKind::Research => [
            "calculation_values",
            "causal_evidence",
            "research_report",
            "statistics",
        ],
        RunCommandKind::Backtest => [
            "causal_evidence",
            "close_curve",
            "economic_result",
            "execution_facts",
        ],
    };
    let members = keys.map(|key| {
        let body = published.member(key).unwrap();
        assert!(!body.is_empty());
        let raw = published.descriptor(key).unwrap();
        let descriptor = parse_record(raw.as_bytes(), 8192).unwrap();
        assert_eq!(descriptor["key"], key);
        assert_eq!(descriptor["kind"], key.to_ascii_uppercase());
        json!({"key":key, "descriptor_fingerprint":crate::sha256(raw.as_bytes()),
            "content_fingerprint":crate::sha256(body.as_bytes())})
    });
    let manifest =
        json!({"contract":"PG_JOB_RESULT_V1","binding_fingerprint":binding,"members":members});
    assert_eq!(
        crate::sha256(&onlyalpha_json::compact_bytes(&manifest)),
        fingerprint
    );
    assert!(published.member("missing").is_none());
}

include!("../../issue/test_storage_takeover_isolates_queue_failures.rs");

async fn isolate_jobs_in_batch() {
    const R: &str = "RESEARCH";
    let mut queue = timeout(WAIT, Queue::open()).await.unwrap();
    let (first, a) = queue.admit().await;
    let a_id = a["run_id"].as_str().unwrap();
    let (second, b) = queue.admit_next(&[(R, a_id, "QUEUED")]).await;
    let b_id = b["run_id"].as_str().unwrap();
    let order=queue.client.query(
        "SELECT run_id::text FROM public.research_run WHERE state='QUEUED' ORDER BY queued_at,run_id",
        &[]).await.unwrap();
    assert_eq!(
        order
            .iter()
            .map(|row| row.get::<_, &str>(0))
            .collect::<Vec<_>>(),
        [a_id, b_id]
    );

    let mut copy = InputCopy::for_run(&queue, b_id).await;
    copy.inject(InputFault::Missing);
    let queued = [(R, a_id, "QUEUED"), (R, b_id, "QUEUED")];
    let events = worker_all(
        &queue,
        &queued,
        "A",
        Fault::BeforePublish,
        Some(&copy.root),
        Some(Rejection::Skipped(b_id, "MISSING_EVIDENCE")),
    )
    .await;
    drop(copy);
    let a_attempt = assert_dispatch(&queue, &events, a_id).await;
    queue.attempts(b_id, &[]).await;
    queue.unpublished(&a).await;
    queue.unpublished(&b).await;
    cancel(&first, &a).await;
    queue.wait_for_expiry(&a_attempt).await;

    // A is now eligible for cancellation recovery but busy. A pre-read of A
    // must never consume B's real row lock and then discard B as a mismatch.
    let (mut client, driver) = isolated_config().connect(NoTls).await.unwrap();
    let driver = tokio::spawn(driver);
    let lock = client.transaction().await.unwrap();
    lock.query_one(
        "SELECT run_id::text FROM public.research_run
        WHERE run_id=$1::text::uuid AND state='CANCEL_REQUESTED' FOR UPDATE NOWAIT",
        &[&a_id],
    )
    .await
    .unwrap();
    let pending = [(R, a_id, "CANCEL_REQUESTED"), (R, b_id, "QUEUED")];
    let events = worker_all(
        &queue,
        &pending,
        "A",
        Fault::BeforePublish,
        None,
        Some(Rejection::Skipped(a_id, "UNRESOLVED")),
    )
    .await;
    lock.rollback().await.unwrap();
    drop(client);
    driver.await.unwrap().unwrap();
    let b_attempt = assert_dispatch(&queue, &events, b_id).await;
    assert_eq!(queue.attempts(a_id, &["ACTIVE"]).await[0].0, a_attempt);
    queue
        .verify_all(&[(R, a_id, "CANCEL_REQUESTED"), (R, b_id, "RUNNING")])
        .await;

    // Recovery of A consumes no slot and must allow C to start in the same batch.
    cancel(&second, &b).await;
    let cancelling = [(R, a_id, "CANCEL_REQUESTED"), (R, b_id, "CANCEL_REQUESTED")];
    let (third, c) = queue.admit_next(&cancelling).await;
    let c_id = c["run_id"].as_str().unwrap();
    assert!(
        queue
            .client
            .query_one(
                "SELECT lease_expires_at>clock_timestamp() FROM public.research_run_attempt
        WHERE attempt_id=$1::text::uuid AND state='ACTIVE'",
                &[&b_attempt]
            )
            .await
            .unwrap()
            .get::<_, bool>(0),
        "B 已到恢复时点，不能用来证明 A 和 C 同批"
    );
    let pending = [cancelling[0], cancelling[1], (R, c_id, "QUEUED")];
    let events = worker_all(&queue, &pending, "A", Fault::BeforePublish, None, None).await;
    let c_attempt = assert_dispatch(&queue, &events, c_id).await;
    assert_eq!(queue.attempts(a_id, &["EXPIRED"]).await[0].0, a_attempt);
    cancel(&third, &c).await;
    queue.wait_for_expiry(&b_attempt).await;
    queue.wait_for_expiry(&c_attempt).await;
    let retiring = [
        (R, a_id, "CANCELLED"),
        cancelling[1],
        (R, c_id, "CANCEL_REQUESTED"),
    ];
    // A confirmed cancellation needs the original binding and expired
    // Attempt, but does not need to reload B's numeric inputs.
    let mut copy = InputCopy::for_run(&queue, b_id).await;
    copy.inject(InputFault::Missing);
    let events = worker_all(&queue, &retiring, "A", Fault::None, Some(&copy.root), None).await;
    drop(copy);
    assert!(!events.iter().any(|event| event["event"] == "claimed"));
    queue
        .verify_all(&[
            (R, a_id, "CANCELLED"),
            (R, b_id, "CANCELLED"),
            (R, c_id, "CANCELLED"),
        ])
        .await;
    assert_eq!(queue.attempts(b_id, &["EXPIRED"]).await[0].0, b_attempt);
    assert_eq!(queue.attempts(c_id, &["EXPIRED"]).await[0].0, c_attempt);
    for receipt in [&a, &b, &c] {
        queue.unpublished(receipt).await;
    }
    queue.close().await;
}

async fn blocked_page_keeps_next_run_visible() {
    use super::control::Worker;
    let mut queue = timeout(WAIT, Queue::open()).await.unwrap();
    let (one, a) = queue.admit().await;
    let a_id = a["run_id"].as_str().unwrap();
    let (two, b) = queue.admit_next(&[("RESEARCH", a_id, "QUEUED")]).await;
    let b_id = b["run_id"].as_str().unwrap();
    let first = [("RESEARCH", a_id, "QUEUED"), ("RESEARCH", b_id, "QUEUED")];
    let (three, c) = queue.admit_next(&first).await;
    let c_id = c["run_id"].as_str().unwrap();
    let before = [first[0], first[1], ("RESEARCH", c_id, "QUEUED")];
    let (mut client, driver) = isolated_config().connect(NoTls).await.unwrap();
    let driver = tokio::spawn(driver);
    let lock = client.transaction().await.unwrap();
    let held = lock
        .query(
            "SELECT run_id::text FROM public.research_run WHERE state='QUEUED'
        AND run_id IN ($1::text::uuid,$2::text::uuid,$3::text::uuid)
        ORDER BY queued_at,run_id LIMIT 2 FOR UPDATE NOWAIT",
            &[&a_id, &b_id, &c_id],
        )
        .await
        .unwrap();
    assert_eq!(
        held.iter().map(|r| r.get::<_, &str>(0)).collect::<Vec<_>>(),
        [a_id, b_id]
    );
    let worker = Worker::start(&queue, &before, Fault::BeforePublish).await;
    let events = worker.finish(false).await;
    lock.rollback().await.unwrap();
    drop(client);
    driver.await.unwrap().unwrap();
    let skipped = events
        .iter()
        .filter(|e| e["event"] == "candidate_skipped")
        .map(|e| {
            assert_eq!(e["reason"], "UNRESOLVED");
            e["run_id"].as_str().unwrap()
        })
        .collect::<Vec<_>>();
    assert_eq!(skipped, [a_id, b_id]);
    assert!(!events.iter().any(|e| e["event"] == "idle"));
    queue.attempts(a_id, &[]).await;
    queue.attempts(b_id, &[]).await;
    let attempt = assert_dispatch(&queue, &events, c_id).await;
    queue
        .verify_all(&[first[0], first[1], ("RESEARCH", c_id, "RUNNING")])
        .await;
    for (fixture, receipt) in [(&one, &a), (&three, &c)] {
        cancel(fixture, receipt).await;
        queue.unpublished(receipt).await;
    }
    queue.wait_for_expiry(&attempt).await;
    let mut after = [
        ("RESEARCH", a_id, "CANCELLED"),
        ("RESEARCH", b_id, "QUEUED"),
        ("RESEARCH", c_id, "CANCEL_REQUESTED"),
    ];
    Worker::cancel_before_claim(&queue, &after, "cancel_research", &b).await;
    queue.attempts(b_id, &[]).await;
    queue.unpublished(&b).await;
    after[1].2 = "CANCELLED";
    after[2].2 = "CANCELLED";
    queue.verify_all(&after).await;
    cancel(&two, &b).await;
    queue.verify_all(&after).await;
    assert_eq!(queue.attempts(c_id, &["EXPIRED"]).await[0].0, attempt);
    queue.close().await;
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Fault {
    None,
    BeforeCommit,
    AfterCommit,
    BeforePublish,
    DispatchBeforePublish,
    HoldPublish,
    AfterPublish,
    BeforeBegin,
    SignalAndSetting,
    InFlight,
    Dispatch,
    FirstDispatch,
    DispatchAndSpotFailure,
    HoldSpotFailure,
    DispatchAndHandoff,
    DispatchAndHeartbeats,
    RenewalTimeout,
    Admission(mixed::Admission),
    Mixed(mixed::Pages),
}

impl Fault {
    fn holds_publication(self) -> bool {
        matches!(self, Self::HoldPublish | Self::AfterPublish)
    }

    pub(super) fn interrupts_publication(self) -> bool {
        self.holds_publication()
            || matches!(self, Self::BeforePublish | Self::DispatchBeforePublish)
    }
}

include!("../../issue/test_attempt_retry_limit.rs");
include!("../../issue/test_attempt_publication_reply_loss.rs");

pub(super) enum Barrier {
    Scheduling(oneshot::Sender<()>),
    Stamped,
    Began,
    SettingReady,
    Locked(oneshot::Sender<()>),
    Heartbeat {
        began: Instant,
        release: oneshot::Sender<()>,
    },
    ClaimPending(wire::Claim, oneshot::Sender<()>),
    LostReply(wire::Claim),
    PublicationPending(wire::Publication, oneshot::Sender<()>),
    PublicationInterrupted(wire::Publication),
    SpotClaim(Instant),
    LaunchDispatch(LaunchAction, oneshot::Sender<()>),
    LaunchCommit(LaunchAction, Instant),
    RejectionCommit {
        run: String,
        attempt: String,
        fence: i64,
        release: oneshot::Sender<()>,
    },
    ControlCommit {
        began: Instant,
        committed: Instant,
        renewal: bool,
    },
    Restored(Instant),
}

// 派发和候选交接共用一条资格查询。只按同一写会话内实际绑定的 Attempt 区分两者。
#[derive(Clone)]
pub(super) struct LaunchAction {
    pub(super) event: &'static str,
    pub(super) run: String,
    pub(super) attempt: String,
    pub(super) worker: String,
    pub(super) began: Instant,
}

#[derive(Default)]
struct LaunchTrace {
    began: Option<Instant>,
    statement: Option<(Vec<u8>, &'static str)>,
    action: Option<LaunchAction>,
    first: Option<String>,
    attempts: BTreeMap<String, &'static str>,
}

impl LaunchTrace {
    fn request(&mut self, tag: u8, mut data: &[u8]) {
        if tag == b'Q' && data.starts_with(b"START TRANSACTION") {
            assert!(self.action.is_none() && self.statement.is_none());
            self.began = data
                .windows(b"READ WRITE".len())
                .any(|s| s == b"READ WRITE")
                .then(Instant::now);
        } else if tag == b'P' {
            let statement = wire::name(&mut data);
            let sql = wire::name(&mut data);
            let has = |part: &[u8]| sql.windows(part.len()).any(|s| s == part);
            let update = has(b"UPDATE public.research_run_attempt a");
            let event = if has(b"INSERT INTO public.research_run_attempt(") {
                "claimed"
            } else if has(b"FROM public.research_run_attempt a CROSS JOIN t")
                && has(b"a.lease_expires_at-t.at")
            {
                "check"
            } else if update && has(b"SET last_heartbeat_at=") {
                "renewed"
            } else if update
                && has(b"SET state=$8,finished_at=t.at,failure_code=$9,failure_detail=$10,failure_phase=$11")
            {
                "attempt_failed"
            } else {
                return;
            };
            assert!(
                self.statement
                    .replace((statement.to_vec(), event))
                    .is_none()
            );
        } else if tag == b'B'
            && let Some((statement, event)) = self.statement.take()
        {
            wire::name(&mut data);
            assert_eq!(wire::name(&mut data), statement);
            let args = wire::parameters(
                data,
                match event {
                    "claimed" => 6,
                    "attempt_failed" => 11,
                    _ => 7,
                },
            );
            let text = |i: usize| std::str::from_utf8(args[i].unwrap()).unwrap().to_owned();
            let (run, attempt, worker) = if event == "claimed" {
                assert_eq!(args[2].unwrap(), 1_i32.to_be_bytes());
                assert_eq!(args[5].unwrap(), 1_i64.to_be_bytes());
                (text(1), text(0), text(3))
            } else {
                assert_eq!(args[3].unwrap(), 1_i32.to_be_bytes());
                assert_eq!(args[5].unwrap(), b"RUNNING");
                assert_eq!(args[6].unwrap(), 1_i64.to_be_bytes());
                (text(0), text(1), text(2))
            };
            assert_eq!(args[4].unwrap(), 1_i64.to_be_bytes());
            let previous = self.attempts.get(&attempt).copied();
            let event = match (previous, event) {
                (None, "claimed") => {
                    self.first.get_or_insert_with(|| attempt.clone());
                    "claimed"
                }
                (Some("claimed"), "check") => "dispatched",
                (Some("dispatched"), "check") => "candidate_verified",
                (Some("claimed" | "dispatched"), "renewed") => "renewed",
                (Some("claimed"), "attempt_failed") => {
                    assert_eq!(args[7].unwrap(), b"FAILED");
                    assert_eq!(args[8].unwrap(), b"WORKER_START_FAILED");
                    assert_eq!(args[9].unwrap(), "无法启动计算进程".as_bytes());
                    assert_eq!(args[10].unwrap(), b"OPERATIONAL");
                    "attempt_failed"
                }
                _ => panic!("启动诊断的 Attempt 事务顺序不符 {previous:?} {event}"),
            };
            if event != "renewed" {
                self.attempts.insert(attempt.clone(), event);
            }
            let action = LaunchAction {
                event,
                run,
                attempt,
                worker,
                began: self.began.take().unwrap(),
            };
            assert!(self.action.replace(action).is_none());
        }
    }
}

/// Restrict the interruption to the session that sent the actual Attempt
/// insert. Other connections, including all original-input readers, pass through.
pub(super) async fn relay(
    client: TcpStream,
    server: TcpStream,
    events: mpsc::Sender<Barrier>,
    fault: Fault,
    watch_spot: bool,
) -> io::Result<()> {
    client.set_nodelay(true)?;
    server.set_nodelay(true)?;
    let (mut input, mut output) = client.into_split();
    let (mut reply, mut request) = server.into_split();
    let len = input.read_u32().await?;
    if !(8..=65536).contains(&len) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut start = vec![0; len as usize - 4];
    input.read_exact(&mut start).await?;
    request.write_u32(len).await?;
    request.write_all(&start).await?;
    let claim = matches!(fault, Fault::BeforeCommit | Fault::AfterCommit)
        .then(|| std::sync::Mutex::new(wire::ClaimTrace::default()));
    let publication = fault
        .interrupts_publication()
        .then(|| std::sync::Mutex::new(wire::PublicationTrace::default()));
    let awaiting_setting = AtomicBool::new(false);
    // One outstanding transaction on this connection. Observe the server's
    // acknowledgement before forwarding it, without holding up a control slot.
    let pending_commit = std::sync::Mutex::new(None);
    let launch_commit = std::sync::Mutex::new(None);
    let pressure = fault == Fault::DispatchAndHeartbeats;
    let renewal_lock = AtomicBool::new(false);
    let trace = mixed::Trace::new(fault);
    let send = async {
        let mut ready = false;
        let mut inserting = false;
        let mut held_setting = false;
        let mut began = false;
        let mut dispatch_pending = false;
        let mut launch = (fault == Fault::FirstDispatch).then(LaunchTrace::default);
        let mut handoff_pending = false;
        let mut dispatch = false;
        let mut next_renewal = false;
        let mut pressure_write = None;
        let mut restoring = false;
        let mut write_started = None;
        let mut spot_dispatched = false;
        let mut rejected_statement: Option<Vec<u8>> = None;
        let mut rejected_identity = None;
        loop {
            let (tag, data) =
                wire::control_frame(&mut input, &mut request, watch_spot.then_some(b'B')).await?;
            if ready && let Some(trace) = &publication {
                let submitted = trace.lock().unwrap().request(tag, &data).unwrap();
                if let Some(identity) = submitted {
                    if fault.holds_publication() {
                        let (gate, wait) = oneshot::channel();
                        events
                            .send(Barrier::PublicationPending(identity.clone(), gate))
                            .await
                            .unwrap();
                        wait.await.unwrap();
                    }
                    // 只有丢回执场景放行原 COMMIT，待服务端确认后再断开。
                    if fault != Fault::AfterPublish {
                        events
                            .send(Barrier::PublicationInterrupted(identity))
                            .await
                            .unwrap();
                        return Ok(());
                    }
                }
            }
            if ready && let Some(trace) = &claim {
                let submitted = trace.lock().unwrap().request(tag, &data).unwrap();
                if fault == Fault::BeforeCommit
                    && let Some(identity) = submitted
                {
                    let (gate, wait) = oneshot::channel();
                    events
                        .send(Barrier::ClaimPending(identity, gate))
                        .await
                        .unwrap();
                    wait.await.unwrap();
                    // 未向数据库写入本次 COMMIT，断开原连接。
                    return Ok(());
                }
            }
            if ready && let Some(trace) = &mut launch {
                trace.request(tag, &data);
                if tag == b'Q'
                    && data == b"COMMIT\0"
                    && let Some(action) = trace.action.take()
                {
                    if action.event == "dispatched" && trace.first.as_ref() == Some(&action.attempt)
                    {
                        let (gate, wait) = oneshot::channel();
                        events
                            .send(Barrier::LaunchDispatch(action.clone(), gate))
                            .await
                            .unwrap();
                        wait.await.unwrap();
                    }
                    assert!(launch_commit.lock().unwrap().replace(action).is_none());
                }
            }
            if tag == b'B'
                && let Some(statement) = rejected_statement.take()
            {
                let identity = wire::rejected_attempt(&statement, &data);
                assert!(rejected_identity.replace(identity).is_none());
            }
            if let Some(trace) = &trace {
                trace.lock().unwrap().request(tag, &data);
            }
            if matches!(tag, b'P' | b'Q') {
                let has = |sql: &[u8]| data.windows(sql.len()).any(|s| s == sql);
                let setting = has(b"SELECT pg_catalog.current_setting('synchronous_commit')");
                // 只在原认领与派发已提交的连接上观察下一次 Attempt 行锁。
                // 在转发 Parse 之前就绪，锁等待开始后不再拖延任何 SQL。
                if next_renewal
                    && tag == b'P'
                    && data.split(|b| *b == 0).nth(1)
                        == Some(
                            super::renewal::attempt_lock_sql(RunCommandKind::Research, true)
                                .as_bytes(),
                        )
                {
                    next_renewal = false;
                    renewal_lock.store(true, Ordering::Release);
                    let (gate, wait) = oneshot::channel();
                    events.send(Barrier::Locked(gate)).await.unwrap();
                    wait.await.unwrap();
                }
                // 原会话在 BEGIN 前读取持久性设置，提交、核对事务和恢复角色后再读一次。
                if pressure && ready && setting {
                    if restoring {
                        restoring = false;
                        awaiting_setting.store(true, Ordering::Release);
                    } else {
                        write_started = Some(Instant::now());
                    }
                }
                let renewal = ready
                    && ((pressure && has(b"UPDATE public.research_run_attempt a"))
                        || (watch_spot && has(b"UPDATE public.backtest_run_attempt a")))
                    && has(b"SET last_heartbeat_at=");
                if watch_spot && ready {
                    if tag == b'Q' && data.starts_with(b"START TRANSACTION") && has(b"READ WRITE") {
                        write_started = Some(Instant::now());
                    }
                    if has(b"INSERT INTO public.backtest_run_attempt(") {
                        events
                            .try_send(Barrier::SpotClaim(write_started.take().unwrap()))
                            .unwrap();
                    }
                    let check = has(b"FROM public.backtest_run_attempt a CROSS JOIN t")
                        && has(b"a.lease_expires_at-t.at");
                    // 确定失败走原 Attempt 的终结事务，不经过候选交接的只读资格查询。
                    let terminal = matches!(
                        fault,
                        Fault::DispatchAndSpotFailure | Fault::HoldSpotFailure
                    ) && has(b"UPDATE public.backtest_run_attempt a")
                        && has(b"SET state=$8,finished_at=t.at,failure_code=$9,failure_detail=$10")
                        && has(b"FROM t WHERE");
                    if terminal && fault == Fault::HoldSpotFailure {
                        assert_eq!(tag, b'P');
                        let statement = wire::name(&mut data.as_slice()).to_vec();
                        assert!(rejected_statement.replace(statement).is_none());
                    }
                    if check && !spot_dispatched {
                        spot_dispatched = true;
                    } else if renewal || check || terminal {
                        assert!(!terminal || spot_dispatched);
                        let pending = (write_started.take().unwrap(), renewal);
                        assert!(pending_commit.lock().unwrap().replace(pending).is_none());
                    }
                }
                if !ready && has(b"WITH pending_jobs AS NOT MATERIALIZED") {
                    let (gate, wait) = oneshot::channel();
                    events.send(Barrier::Scheduling(gate)).await.unwrap();
                    wait.await.unwrap();
                    ready = true;
                }
                if has(b"INSERT INTO public.research_run_attempt(")
                    || has(b"INSERT INTO public.backtest_run_attempt(")
                {
                    assert!(ready);
                    inserting = fault == Fault::InFlight;
                    dispatch_pending = matches!(
                        fault,
                        Fault::Dispatch
                            | Fault::DispatchBeforePublish
                            | Fault::DispatchAndSpotFailure
                            | Fault::HoldSpotFailure
                            | Fault::DispatchAndHeartbeats
                            | Fault::DispatchAndHandoff
                            | Fault::RenewalTimeout
                            | Fault::Mixed(_)
                    );
                }
                if ready
                    && !began
                    && matches!(
                        fault,
                        Fault::BeforeBegin | Fault::SignalAndSetting | Fault::InFlight
                    )
                    && tag == b'Q'
                    && data.starts_with(b"START TRANSACTION")
                    && has(b"READ WRITE")
                {
                    began = true;
                    events.send(Barrier::Began).await.unwrap();
                }
                // Only the first ownership check following an actual insert
                // guards dispatch. A later candidate handoff uses the same SQL.
                if (dispatch_pending || handoff_pending)
                    && (has(b"FROM public.research_run_attempt a CROSS JOIN t")
                        || has(b"FROM public.backtest_run_attempt a CROSS JOIN t"))
                    && has(b"a.lease_expires_at-t.at")
                {
                    handoff_pending = dispatch_pending && fault == Fault::DispatchAndHandoff;
                    dispatch_pending = false;
                    dispatch = true;
                }
                if ready
                    && matches!(fault, Fault::BeforeBegin | Fault::SignalAndSetting)
                    && !held_setting
                    && setting
                {
                    held_setting = true;
                    awaiting_setting.store(true, Ordering::Release);
                }
                if pressure
                    && ready
                    && (renewal || has(b"UPDATE public.research_run SET state='CANCEL_REQUESTED'"))
                {
                    pressure_write = Some((write_started.take().unwrap(), renewal));
                }
                if tag == b'Q' && data == b"COMMIT\0" {
                    if let Some((run, attempt, fence)) = rejected_identity.take() {
                        assert!(
                            pending_commit
                                .lock()
                                .unwrap()
                                .is_some_and(|(_, renewal)| !renewal)
                        );
                        let (release, wait) = oneshot::channel();
                        events
                            .send(Barrier::RejectionCommit {
                                run,
                                attempt,
                                fence,
                                release,
                            })
                            .await
                            .unwrap();
                        // 本例只允许撤销原连接，禁止将此 COMMIT 转发到服务端。
                        let _ = wait.await;
                        return Ok(());
                    } else if let Some((began, renewal)) = pressure_write.take() {
                        if renewal {
                            let (release, wait) = oneshot::channel();
                            events
                                .send(Barrier::Heartbeat { began, release })
                                .await
                                .unwrap();
                            wait.await.unwrap();
                        }
                        let pending = (began, renewal);
                        assert!(pending_commit.lock().unwrap().replace(pending).is_none());
                        restoring = true;
                    } else if inserting || dispatch {
                        let (gate, wait) = oneshot::channel();
                        events.send(Barrier::Locked(gate)).await.unwrap();
                        wait.await.unwrap();
                        next_renewal = dispatch && fault == Fault::RenewalTimeout;
                        dispatch = false;
                        inserting = false;
                    }
                }
            }
            write_frame(&mut request, tag, &data).await?;
        }
    };
    let receive = async {
        let mut released_setting = false;
        let mut lock_failed = false;
        loop {
            let (tag, mut data) =
                wire::control_frame(&mut reply, &mut output, watch_spot.then_some(b'D')).await?;
            if let Some(trace) = &publication {
                let committed = trace.lock().unwrap().response(tag, &data).unwrap();
                if let Some(identity) = committed {
                    assert_eq!(fault, Fault::AfterPublish);
                    events
                        .send(Barrier::PublicationInterrupted(identity))
                        .await
                        .unwrap();
                    // 服务端已确认 COMMIT，原 Worker 收不到此回执。
                    return Ok(());
                }
            }
            if let Some(trace) = &claim {
                let committed = trace.lock().unwrap().response(tag, &data).unwrap();
                if let Some(identity) = committed {
                    assert_eq!(fault, Fault::AfterCommit);
                    events.send(Barrier::LostReply(identity)).await.unwrap();
                    return Ok(());
                }
            }
            if fault == Fault::FirstDispatch
                && tag == b'C'
                && data == b"COMMIT\0"
                && let Some(action) = launch_commit.lock().unwrap().take()
            {
                // 向原宿主转发 COMMIT 回包前先记录证据，其他槽的派发不设屏障。
                events
                    .try_send(Barrier::LaunchCommit(action, Instant::now()))
                    .unwrap();
            }
            if let Some(trace) = &trace {
                let page = trace.lock().unwrap().response(tag, &mut data, &events);
                if page {
                    let (gate, wait) = oneshot::channel();
                    events.send(Barrier::Locked(gate)).await.unwrap();
                    wait.await.unwrap();
                }
            }
            // 目标 SELECT 一旦成功就不再接受后续语句的错误作为锁超时证据。
            if matches!(tag, b'C' | b'E') && renewal_lock.swap(false, Ordering::AcqRel) {
                assert_eq!(tag, b'E', "原续租取锁没有超时");
                let mut codes = data
                    .split(|b| *b == 0)
                    .filter(|field| field.starts_with(b"C"));
                assert_eq!(codes.next(), Some(b"C55P03".as_slice()));
                assert!(codes.next().is_none());
                lock_failed = true;
            }
            if lock_failed && tag == b'C' {
                assert_eq!(data, b"ROLLBACK\0");
                lock_failed = false;
                let (gate, wait) = oneshot::channel();
                events.send(Barrier::Locked(gate)).await.unwrap();
                wait.await.unwrap();
            }
            if (watch_spot || pressure)
                && tag == b'C'
                && data == b"COMMIT\0"
                && let Some((began, renewal)) = pending_commit.lock().unwrap().take()
            {
                events
                    .try_send(Barrier::ControlCommit {
                        began,
                        committed: Instant::now(),
                        renewal,
                    })
                    .unwrap();
            }
            if tag == b'D' && awaiting_setting.swap(false, Ordering::AcqRel) {
                if pressure {
                    events.try_send(Barrier::Restored(Instant::now())).unwrap();
                } else {
                    let (gate, wait) = oneshot::channel();
                    events.send(Barrier::Locked(gate)).await.unwrap();
                    wait.await.unwrap();
                    released_setting = fault == Fault::SignalAndSetting;
                }
            }
            write_frame(&mut output, tag, &data).await?;
            if released_setting && tag == b'Z' {
                released_setting = false;
                events.send(Barrier::SettingReady).await.unwrap();
            }
        }
    };
    tokio::select! { result=send=>result, result=receive=>result }
}

pub(super) async fn proxied(
    image: &str,
    fault: Fault,
    watch_spot: bool,
) -> (
    Command,
    mpsc::Receiver<Barrier>,
    tokio::task::JoinHandle<()>,
) {
    let config = isolated_config();
    let [Host::Tcp(host)] = config.get_hosts() else {
        unreachable!()
    };
    let target = (
        host.parse::<IpAddr>().unwrap(),
        config.get_ports().first().copied().unwrap_or(5432),
    );
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (events, barriers) = mpsc::channel(2);
    let proxy = tokio::spawn(async move {
        let mut sessions = JoinSet::new();
        loop {
            tokio::select! {
                incoming=listener.accept()=>{
                    let (client,_)=incoming.unwrap();
                    let events=events.clone();
                    sessions.spawn(async move {
                        relay(client,TcpStream::connect(target).await.unwrap(),events,fault,watch_spot).await
                    });
                }
                Some(result)=sessions.join_next()=>{let _=result.unwrap();}
            }
        }
    });
    let mut worker = Command::new(binary(image));
    for key in [
        NODE_DSN,
        "ONLYALPHA_POSTGRES_READER_DSN",
        "ONLYALPHA_POSTGRES_BUILDER_DSN",
    ] {
        let role: Config = required(key).parse().unwrap();
        assert_eq!(role.get_hosts(), config.get_hosts());
        assert_eq!(role.get_ports(), config.get_ports());
        assert_eq!(role.get_dbname(), config.get_dbname());
        worker.env(key, relay_dsn(&role, port));
    }
    if !matches!(fault, Fault::Admission(_)) {
        worker.arg("worker");
    }
    (worker, barriers, proxy)
}

async fn worker(queue: &Queue, run: &str, state: &str, image: &str, fault: Fault) -> Vec<Value> {
    worker_all(queue, &[("RESEARCH", run, state)], image, fault, None, None).await
}

async fn verify_claim_window(
    queue: &Queue,
    expected: &[(&str, &str, &str)],
    before: &[(i64, String)],
    fault: Fault,
    claim: wire::Claim,
    diagnostics: &[Value],
) {
    let &[("RESEARCH", run, state)] = expected else {
        panic!("认领中断只适用于原队列中的单个研究作业");
    };
    let (revision, rows) = &before[0];
    let history = parse_record(rows.as_bytes(), 64 * 1024).unwrap();
    let prior = history.as_array().unwrap();
    assert!(claim.matches_queue(run, state, *revision, prior));
    assert!(super::worker::diagnostics::only_ready(
        diagnostics,
        &claim.worker,
        &required("ONLYALPHA_STORAGE_TEST_RUNTIME_GENERATION")
    ));
    if fault == Fault::BeforeCommit {
        assert_eq!(state, "QUEUED");
        assert_eq!(queue.controls(expected).await, before);
        queue.research_heartbeats(run, &[], &[]).await;
        return;
    }
    assert_eq!(fault, Fault::AfterCommit);
    let current = queue.controls(&[("RESEARCH", run, "RUNNING")]).await;
    assert_eq!(current[0].0, claim.revision);
    let mut states = vec!["EXPIRED"; prior.len()];
    states.push("ACTIVE");
    let attempts = queue.attempts(run, &states).await;
    for ((id, worker), row) in attempts.iter().zip(prior) {
        assert_eq!(row["attempt_id"].as_str(), Some(id.as_str()));
        assert_eq!(row["worker_instance_id"].as_str(), Some(worker.as_str()));
    }
    assert_eq!(attempts[prior.len()], (claim.attempt, claim.worker));
    let history = states
        .into_iter()
        .map(|state| (state, 0))
        .collect::<Vec<_>>();
    queue.research_heartbeats(run, &attempts, &history).await;
}

pub(super) async fn observe_output<R: tokio::io::AsyncRead + Unpin>(
    output: &mut BufReader<tokio::io::Take<R>>,
    timings: &mut super::control::EventTimes,
    hold: impl Future<Output = ()>,
) -> Vec<Value> {
    // 认领、计算和复核可以跨调度轮次。全程沿用逐帧期限和同一份输出预算。
    let read = async {
        let mut diagnostics = Vec::new();
        while let Some(event) = super::worker::diagnostics::next_frame(output)
            .await
            .unwrap()
        {
            timings.observe(&event);
            diagnostics.push(event);
        }
        diagnostics
    };
    // 屏障和控制帧来自不同管道。屏障先到时继续原读取，保留尚未读完的帧。
    tokio::pin!(read);
    tokio::select! {
        biased;
        () = hold => read.await,
        _ = &mut read => panic!("发布屏障放行前 Worker 输出已关闭"),
    }
}

enum Rejection<'a> {
    Skipped(&'a str, &'a str),
    Unavailable,
}

async fn worker_all(
    queue: &Queue,
    expected: &[(&str, &str, &str)],
    image: &str,
    fault: Fault,
    input_root: Option<&std::path::Path>,
    rejection: Option<Rejection<'_>>,
) -> Vec<Value> {
    let _stage = super::Stage::start("worker");
    queue.writer(0).await;
    let before = queue.controls(expected).await;
    let (mut worker, mut barriers, proxy) = proxied(image, fault, false).await;
    if let Some(path) = input_root {
        worker.env("ONLYALPHA_SEMANTIC_STORE_ROOT", path);
    }
    let unavailable = matches!(rejection, Some(Rejection::Unavailable));
    if unavailable {
        worker.stderr(Stdio::piped());
    }
    let mut timings = super::control::EventTimes::default();
    let mut child = Supervisor(
        worker
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let output = Receiver::from_owned_fd(child.0.stdout.take().unwrap().into()).unwrap();
    let mut output = BufReader::new(output.take(64 * 1024));
    let Some(Barrier::Scheduling(release)) = timeout(WAIT, barriers.recv()).await.unwrap() else {
        panic!("原宿主没有进入队列检查");
    };
    let [writer] = queue.writer_sessions().await[..] else {
        panic!("未找到唯一的原写会话");
    };
    assert_eq!(before, queue.controls(expected).await);
    release.send(()).unwrap();
    let interrupted = if matches!(fault, Fault::BeforeCommit | Fault::AfterCommit) {
        assert_eq!(image, "A");
        assert_eq!(expected.len(), 1);
        assert!(input_root.is_none() && rejection.is_none());
        match (fault, timeout(WAIT, barriers.recv()).await.unwrap()) {
            (Fault::BeforeCommit, Some(Barrier::ClaimPending(claim, release))) => {
                let run = expected[0].1;
                let error=queue.client.query_one(
                    "SELECT run_id::text FROM public.research_run WHERE run_id=$1::text::uuid FOR UPDATE NOWAIT",
                    &[&run]).await.unwrap_err();
                assert_eq!(error.code(), Some(&SqlState::LOCK_NOT_AVAILABLE));
                release.send(()).unwrap();
                Some(claim)
            }
            (Fault::AfterCommit, Some(Barrier::LostReply(claim))) => Some(claim),
            _ => panic!("未抵达真实认领提交窗口"),
        }
    } else {
        None
    };
    let mut pending = None;
    let hold = async {
        if !fault.holds_publication() {
            return;
        }
        let Some(Barrier::PublicationPending(identity, release)) = barriers.recv().await else {
            panic!("未抵达发布提交窗口");
        };
        assert_eq!(identity.kind, "RESEARCH");
        assert_eq!(identity.run, expected[0].1);
        let run = crate::CommandId::parse(&identity.run).unwrap();
        let error=queue.client.query_one(
            "SELECT run_id FROM public.research_run WHERE run_id=$1::text::uuid FOR UPDATE NOWAIT",
            &[&identity.run]).await.unwrap_err();
        assert_eq!(error.code(), Some(&SqlState::LOCK_NOT_AVAILABLE));
        let actor = crate::subject();
        assert!(matches!(
            publication::observe_readonly(&actor, RunCommandKind::Research, &run).await,
            Ok(Observation::Unresolved)
        ));
        assert_eq!(queue.writer_sessions().await, [writer]);
        pending = Some(identity);
        release.send(()).unwrap();
    };
    let diagnostics = observe_output(&mut output, &mut timings, hold).await;
    let status = child.wait_for_exit(WAIT).await.expect("Worker 未按时退出");
    timings.report();
    if interrupted.is_some() || fault.interrupts_publication() || unavailable {
        // 先确认原写会话退出，不能把测试端终止转发造成的断连计作撤销。
        renewal::revoked(queue, writer).await;
    }
    proxy.abort();
    assert!(proxy.await.unwrap_err().is_cancelled());
    assert_eq!(
        status.code(),
        Some(if fault == Fault::None && rejection.is_none() {
            0
        } else {
            1
        })
    );
    super::worker::diagnostics::worker_exit(&diagnostics, status.success()).unwrap();
    if unavailable {
        let stderr = Receiver::from_owned_fd(child.0.stderr.take().unwrap().into()).unwrap();
        let mut reason = Vec::new();
        timeout(WAIT, stderr.take(1024).read_to_end(&mut reason))
            .await
            .unwrap()
            .unwrap();
        assert!(
            reason == "暂时无法核验原命令\n".as_bytes(),
            "未报告输入暂不可用"
        );
    }
    if let Some(Rejection::Skipped(id, reason)) = rejection {
        let errors = diagnostics
            .iter()
            .filter(|event| event["event"] == "candidate_skipped")
            .collect::<Vec<_>>();
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0]["run_id"], id);
        assert_eq!(errors[0]["reason"], reason);
        assert!(!diagnostics.iter().any(|event| event["event"] == "idle"));
    }
    queue.writer(0).await;
    if let Some(claim) = interrupted {
        assert!(timeout(WAIT, barriers.recv()).await.unwrap().is_none());
        verify_claim_window(queue, expected, &before, fault, claim, &diagnostics).await;
    }
    if fault.interrupts_publication() {
        let Some(Barrier::PublicationInterrupted(identity)) =
            timeout(WAIT, barriers.recv()).await.unwrap()
        else {
            panic!("未观察到预期的正式发布中断");
        };
        assert!(timeout(WAIT, barriers.recv()).await.unwrap().is_none());
        if fault.holds_publication() {
            assert_eq!(
                pending.as_ref(),
                Some(&identity),
                "持锁与中断必须是同一笔发布"
            );
        }
        identity.assert_candidate(&diagnostics);
        assert_eq!(identity.kind, "RESEARCH");
        assert!(expected.iter().any(|(_, run, _)| *run == identity.run));
        let id = crate::CommandId::parse(&identity.run).unwrap();
        if fault == Fault::HoldPublish {
            // 原写者已完全退出。让另一隔离会话只持有 Run 行锁，检查 NOWAIT 本身。
            let (mut lock, connection) = isolated_config().connect(NoTls).await.unwrap();
            let driver = tokio::spawn(connection);
            let tx = lock.transaction().await.unwrap();
            tx.query_one(
                "SELECT run_id FROM public.research_run WHERE run_id=$1::text::uuid FOR UPDATE NOWAIT",
                &[&identity.run],
            ).await.unwrap();
            assert!(matches!(
                publication::observe(&crate::subject(), RunCommandKind::Research, &id).await,
                Ok(Observation::Unresolved)
            ));
            tx.rollback().await.unwrap();
            drop(lock);
            driver.await.unwrap().unwrap();
        }
        let observed = publication::observe(&crate::subject(), RunCommandKind::Research, &id)
            .await
            .unwrap();
        match (fault, observed) {
            (Fault::AfterPublish, Observation::Published(record)) => {
                assert_eq!(record.attempt().as_str(), identity.attempt);
                assert_eq!(record.fingerprint(), identity.fingerprint);
                drop(record);
                assert_readback(
                    RunCommandKind::Research,
                    &identity.run,
                    &identity.attempt,
                    &identity.fingerprint,
                    &identity.binding,
                )
                .await;
            }
            (
                Fault::HoldPublish | Fault::BeforePublish,
                Observation::Unpublished {
                    binding_fingerprint,
                    revision: 1,
                    state,
                },
            ) => {
                assert_eq!(binding_fingerprint, identity.binding);
                assert_eq!(state, "RUNNING");
            }
            _ => panic!("原写会话撤销后的发布结论不符"),
        }
    }
    diagnostics
}

/// No resubmission: the two successful calculations below must use the same
/// original queue entry under different leases, even while G1 is draining.
pub(super) async fn recovers_original_run() {
    let mut queue = timeout(WAIT, Queue::open()).await.unwrap();
    let (fixture, receipt) = queue.admit().await;
    let run = receipt["run_id"].as_str().unwrap();
    let generation = required("ONLYALPHA_STORAGE_TEST_RUNTIME_GENERATION");
    let other = required("ONLYALPHA_STORAGE_TEST_RUNTIME_GENERATION_B");
    assert_ne!(generation, other);
    worker(&queue, run, "QUEUED", "A", Fault::BeforeCommit).await;
    queue.verify(run, "QUEUED").await;
    queue.attempts(run, &[]).await;
    queue.unpublished(&receipt).await;

    worker(&queue, run, "QUEUED", "A", Fault::AfterCommit).await;
    queue.verify(run, "RUNNING").await;
    let mut previous = queue.attempts(run, &["ACTIVE"]).await;
    queue
        .reject_orphan_success("RESEARCH", run, &previous[0].0)
        .await;
    queue.unpublished(&receipt).await;
    let idle = worker(&queue, run, "RUNNING", "A", Fault::None).await;
    assert!(only_idle(&idle, &generation));
    assert_eq!(previous, queue.attempts(run, &["ACTIVE"]).await);

    let original = binary("A");
    let mut restore =
        GenerationRestore::new(&original, &generation, &other, unique_command().as_str());
    restore.switch_to(&binary("B"));
    let mut fingerprint = None;
    for count in [2, 3] {
        queue.wait_for_expiry(&previous.last().unwrap().0).await;
        if count == 2 {
            let wrong = worker(&queue, run, "RUNNING", "B", Fault::None).await;
            assert!(only_idle(&wrong, &other));
            assert_eq!(previous, queue.attempts(run, &["ACTIVE"]).await);
        }
        let fault = if count == 2 {
            Fault::HoldPublish
        } else {
            Fault::BeforePublish
        };
        let events = worker(&queue, run, "RUNNING", "A", fault).await;
        let mut expected = vec!["EXPIRED"; count - 1];
        expected.push("ACTIVE");
        let actual = queue.attempts(run, &expected).await;
        assert_eq!(actual[..count - 1], previous);
        let (id, owner) = actual.last().unwrap();
        assert!(
            previous
                .iter()
                .all(|(prior, worker)| prior != id && worker != owner)
        );
        let claimed = events
            .iter()
            .filter(|e| e["event"] == "claimed")
            .collect::<Vec<_>>();
        assert_eq!(claimed.len(), 1);
        let completed = events
            .iter()
            .filter(|e| e["event"] == "candidate_verified")
            .collect::<Vec<_>>();
        assert_eq!(completed.len(), 1);
        for event in [claimed[0], completed[0]] {
            assert_eq!(event["run_id"], run);
            assert_eq!(event["generation"], generation);
            assert_eq!(event["attempt_id"], id.as_str());
            assert_eq!(event["worker_id"], owner.as_str());
            assert_eq!(event["attempt_number"], count);
            assert_eq!(event["fencing_token"], count);
        }
        assert_eq!(completed[0]["reaped"], true);
        let digest = completed[0]["content_sha256"].as_str().unwrap();
        assert_eq!(digest.len(), 64);
        assert_eq!(
            fingerprint.get_or_insert(digest.to_owned()).as_str(),
            digest
        );
        queue.verify(run, "RUNNING").await;
        queue.unpublished(&receipt).await;
        previous = actual;
    }
    restore.restore().unwrap();
    cancel(&fixture, &receipt).await;
    queue.verify(run, "CANCEL_REQUESTED").await;
    queue.wait_for_expiry(&previous.last().unwrap().0).await;
    let cancelled = worker(&queue, run, "CANCEL_REQUESTED", "A", Fault::None).await;
    assert!(only_idle(&cancelled, &generation));
    queue.verify(run, "CANCELLED").await;
    assert_eq!(previous, queue.attempts(run, &["EXPIRED"; 3]).await);
    queue.unpublished(&receipt).await;
    queue.close().await;
}
