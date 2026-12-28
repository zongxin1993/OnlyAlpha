//! 原租约的两个边界。跨期只调用生产取锁和资格读取，超时实际阻塞原 Worker。

use super::{Fault, NoTls, Queue, RunCommandKind, WAIT, isolated_config, limits};
use crate::{
    Stage,
    control::{FrozenChild, Worker},
    lease, renewal,
};
use onlyalpha_json::{Value, encode_record, json};
use rustix::process::Signal;
use std::{
    io::Write,
    time::{Duration, SystemTime},
};
use tokio::{io::AsyncWriteExt, time::timeout};
use tokio_postgres::{Client, Transaction};

const KIND: RunCommandKind = RunCommandKind::Research;
const JOB: &str = "RESEARCH";
const LOCK_LIMIT: Duration = Duration::from_secs(2);

pub(super) async fn cross_expiry() {
    exercise(Fault::Dispatch).await;
}

pub(super) async fn lock_timeout() {
    exercise(Fault::RenewalTimeout).await;
}

#[derive(Debug, Eq, PartialEq)]
struct Original {
    run: String,
    attempt: String,
    worker: String,
    revision: i64,
    number: i32,
    claimed: SystemTime,
    expires: SystemTime,
    body: String,
}

impl Original {
    async fn observe(queue: &Queue, run: &str) -> Self {
        queue.verify(run, "RUNNING").await;
        let row = queue.client.query_one(
            "SELECT a.attempt_id::text,a.worker_instance_id::text,r.revision,a.attempt_number,
                    a.claimed_at,a.lease_expires_at,to_jsonb(a)::text
             FROM public.research_run r JOIN public.research_run_attempt a USING(run_id)
             WHERE r.run_id=$1::text::uuid AND r.state='RUNNING' AND a.state='ACTIVE'
               AND a.last_heartbeat_at=a.claimed_at AND a.finished_at IS NULL
               AND (SELECT count(*)=3 FROM public.research_source_history
                    WHERE source_row->>'run_id'=$1 AND source_family IN ('RESEARCH_RUN','RESEARCH_ATTEMPT'))",
            &[&run],
        ).await.unwrap();
        let original = Self {
            run: run.into(),
            attempt: row.get(0),
            worker: row.get(1),
            revision: row.get(2),
            number: row.get(3),
            claimed: row.get(4),
            expires: row.get(5),
            body: row.get(6),
        };
        assert_eq!(original.revision, 1);
        assert_eq!(original.number, 1);
        assert_eq!(
            original.expires,
            original.claimed + Duration::from_secs(120)
        );
        assert_eq!(
            queue.attempts(run, &["ACTIVE"]).await,
            [(original.attempt.clone(), original.worker.clone())]
        );
        original
    }

    async fn hold(&self, tx: &Transaction<'_>) -> i32 {
        let row = tx
            .query_one(
                "SELECT pg_backend_pid() FROM public.research_run_attempt
             WHERE run_id=$1::text::uuid AND attempt_id=$2::text::uuid
               AND state='ACTIVE' AND lease_expires_at=$3 FOR UPDATE NOWAIT",
                &[&self.run, &self.attempt, &self.expires],
            )
            .await
            .unwrap();
        row.get(0)
    }

    // 只借用原行的身份。此目标不持有 Claim、VerifiedExecution 或可写续租入口。
    async fn qualify(&self, tx: &Transaction<'_>) -> (SystemTime, renewal::Eligibility) {
        let (row, attempts) = renewal::lock(tx, KIND, &self.run, true)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.get::<_, &str>(0), "RUNNING");
        assert_eq!(row.get::<_, i64>(1), self.revision);
        assert!(row.get::<_, bool>(2));
        let [active] = attempts.as_slice() else {
            panic!("缺少唯一的原认领");
        };
        assert_eq!(active.get::<_, &str>(0), self.attempt);
        assert_eq!(active.get::<_, &str>(1), self.worker);
        assert_eq!(active.get::<_, i32>(2), self.number);
        assert_eq!(active.get::<_, &str>(3), "ACTIVE");
        assert!(active.get::<_, Option<&str>>(4).is_none());
        assert!(active.get::<_, bool>(5));
        assert_eq!(active.get::<_, i64>(6), i64::from(self.number));
        assert!(active.get::<_, Option<&str>>("failure_phase").is_none());
        assert!(active.get::<_, Option<&str>>("failure_detail").is_none());
        assert_eq!(active.get::<_, SystemTime>("claimed_at"), self.claimed);
        assert_eq!(
            active.get::<_, SystemTime>("last_heartbeat_at"),
            self.claimed
        );
        assert_eq!(
            active.get::<_, SystemTime>("lease_expires_at"),
            self.expires
        );
        assert!(active.get::<_, Option<SystemTime>>("finished_at").is_none());
        self.identity().eligibility(tx).await.unwrap()
    }

    fn identity(&self) -> lease::Identity<'_> {
        lease::Identity {
            kind: KIND,
            run: &self.run,
            attempt: &self.attempt,
            worker: &self.worker,
            number: self.number,
            revision: self.revision,
            state: "RUNNING",
            fence: i64::from(self.number),
        }
    }

    // 用第三个会话关联实际 SQL、等待者、唯一持锁者和数据库时间。
    async fn blocked(&self, observer: &Client, writer: i32, holder: i32) -> SystemTime {
        let sql = renewal::attempt_lock_sql(KIND, true);
        timeout(LOCK_LIMIT, async {
            loop {
                if let Some(row) = observer.query_opt(
                    "SELECT query_start,clock_timestamp() FROM pg_catalog.pg_stat_activity
                     WHERE pid=$1 AND datname=current_database() AND usename=session_user
                       AND state='active' AND wait_event_type='Lock' AND query=$2
                       AND pg_blocking_pids(pid)=ARRAY[$3::int]",
                    &[&writer, &sql, &holder],
                ).await.unwrap() {
                    let start: SystemTime = row.get(0);
                    let seen: SystemTime = row.get(1);
                    assert!(self.claimed <= start && start <= seen && seen < self.expires);
                    writeln!(std::io::stderr().lock(),
                        "原 Attempt {} 认领 {:?} 截止 {:?} 请求 {:?} 阻塞 {:?} 会话 {writer} 等待 {holder}",
                        self.attempt, self.claimed, self.expires, start, seen).unwrap();
                    break start;
                }
                tokio::task::yield_now().await;
            }
        }).await.expect("原 Attempt 未在租期内阻塞于指定行锁")
    }
}

async fn clock(client: &Client) -> SystemTime {
    client
        .query_one("SELECT clock_timestamp()", &[])
        .await
        .unwrap()
        .get(0)
}

pub(super) async fn revoked(queue: &Queue, writer: i32) {
    timeout(WAIT, async {
        while queue
            .client
            .query_opt(
                "SELECT pid FROM pg_catalog.pg_stat_activity WHERE pid=$1",
                &[&writer],
            )
            .await
            .unwrap()
            .is_some()
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("原 Worker 会话没有退出");
    queue.writer(0).await;
}

// 只读核对原资格 SQL。两端都必须仍有效，防止把自然到期误判成身份不符。
async fn check_ownership(control: &Transaction<'_>, owner: lease::Identity<'_>) {
    use lease::Identity;
    use renewal::Eligibility;
    assert_eq!(
        owner.eligibility(control).await.unwrap().1,
        Eligibility::Active
    );
    assert_ne!(owner.run, owner.attempt);
    assert_ne!(owner.worker, owner.attempt);
    for changed in [
        Identity {
            run: owner.attempt,
            ..owner
        },
        Identity {
            attempt: owner.run,
            ..owner
        },
        Identity {
            worker: owner.attempt,
            ..owner
        },
        Identity {
            number: owner.number + 1,
            ..owner
        },
        Identity {
            fence: owner.fence + 1,
            ..owner
        },
        Identity {
            revision: owner.revision + 1,
            ..owner
        },
        Identity {
            state: "CANCEL_REQUESTED",
            ..owner
        },
    ] {
        assert_eq!(
            changed.eligibility(control).await.unwrap().1,
            Eligibility::Lost
        );
    }
    // 只对已锁定的原行投影三点，同时检查持权条件和过期条件，不签发新租约。
    let (table, _) = super::tables(owner.kind);
    let rows = control
        .query(
            &format!(
                "SELECT t.delta, {live}, {expired}, ({ownership})
             FROM public.{table}_attempt a
             CROSS JOIN LATERAL (SELECT d AS delta,
                 a.lease_expires_at + d * interval '1 microsecond' AS at
                 FROM generate_series(-1, 1) d) t
             WHERE a.run_id=$1::text::uuid AND a.attempt_id=$2::text::uuid
               AND a.worker_instance_id=$3::text::uuid AND a.state='ACTIVE'
             ORDER BY t.delta",
                live = lease::LIVE_LEASE,
                expired = renewal::EXPIRED_LEASE,
                ownership = owner.ownership(),
            ),
            &owner.args(),
        )
        .await
        .unwrap();
    assert_eq!(rows.len(), 3);
    for (row, delta) in rows.iter().zip(-1_i32..=1) {
        assert_eq!(row.get::<_, i32>(0), delta);
        assert_eq!(row.get::<_, bool>(1), delta < 0);
        assert_eq!(row.get::<_, bool>(2), delta >= 0);
        assert_eq!(row.get::<_, bool>(3), delta < 0);
    }
    assert_eq!(
        owner.eligibility(control).await.unwrap().1,
        Eligibility::Active
    );
}

// 该场景没有取消请求。回测每次认领使 Run 和 Attempt 的序号同步递增。
fn spot_identity(event: &Value) -> lease::Identity<'_> {
    let number = event["attempt_number"].as_i64().unwrap();
    lease::Identity {
        kind: RunCommandKind::Backtest,
        run: event["run_id"].as_str().unwrap(),
        attempt: event["attempt_id"].as_str().unwrap(),
        worker: event["worker_id"].as_str().unwrap(),
        number: number.try_into().unwrap(),
        revision: number,
        state: "RUNNING",
        fence: event["fencing_token"].as_i64().unwrap(),
    }
}

pub(super) async fn spot_ownership(queue: &mut Queue, event: &Value) {
    let owner = spot_identity(event);
    assert_eq!(owner.number, 1);
    let control = queue.client.transaction().await.unwrap();
    limits::apply(&control).await.unwrap();
    let (run, attempts) = renewal::lock(&control, owner.kind, owner.run, false)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(run.get::<_, i64>(1), owner.revision);
    assert_eq!(attempts.len(), 1);
    check_ownership(&control, owner).await;
    control.rollback().await.unwrap();
}

pub(super) async fn reject_expired_spot(queue: &mut Queue, original: &Value) {
    let owner = spot_identity(original);
    // 原写者已退出，尚未发起接管。持单写锁和原 Run 锁执行发布路径的成功收尾 SQL。
    let tx = queue.publication_probe("BACKTEST", owner.run).await;
    assert!(
        tx.query_opt(&owner.finish_sql(), &owner.args())
            .await
            .unwrap()
            .is_none(),
        "已过期的原 Attempt 仍可写入成功终态"
    );
    tx.rollback().await.unwrap();
}

pub(super) async fn check_spot_takeover(queue: &mut Queue, original: &Value, claimed: &Value) {
    use renewal::Eligibility::{Active, Lost};
    let old = spot_identity(original);
    let current = spot_identity(claimed);
    let tx = queue.client.transaction().await.unwrap();
    limits::apply(&tx).await.unwrap();
    let (run, attempts) = renewal::lock(&tx, current.kind, current.run, false)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(run.get::<_, i64>(1), 2);
    assert_eq!(attempts.len(), 2);
    assert_eq!(current.eligibility(&tx).await.unwrap().1, Active);
    assert_eq!(old.eligibility(&tx).await.unwrap().1, Lost);
    // 只替换围栏，排除租约自然过期、修订和作业身份变化造成的假阳性。
    let stale = lease::Identity {
        fence: old.fence,
        ..current
    };
    assert_eq!(stale.eligibility(&tx).await.unwrap().1, Lost);
    assert_eq!(current.eligibility(&tx).await.unwrap().1, Active);
    tx.rollback().await.unwrap();
}

async fn crosses_deadline(queue: &Queue, original: &Original, holder: &mut Client) {
    let (mut reader, connection) = isolated_config().connect(NoTls).await.unwrap();
    let driver = tokio::spawn(connection);
    let control = reader.transaction().await.unwrap();
    limits::apply(&control).await.unwrap();
    let (at, eligibility) = original.qualify(&control).await;
    assert!(original.claimed <= at && at < original.expires);
    assert_eq!(eligibility, renewal::Eligibility::Active);
    check_ownership(&control, original.identity()).await;
    control.rollback().await.unwrap();

    // 用数据库报告的真实剩余时长安排取锁。只有观察到数据库跨期后才放行。
    let _lease = Stage::start("lease");
    queue
        .lease_boundary(JOB, &original.attempt, LOCK_LIMIT / 2)
        .await;
    let _stage = Stage::start("renewal_expired");
    let blocking = holder.transaction().await.unwrap();
    let pid = original.hold(&blocking).await;
    let probe = reader.transaction().await.unwrap();
    limits::apply(&probe).await.unwrap();
    let row = probe
        .query_one(
            "SELECT pg_backend_pid(),pg_current_xact_id()::text,
                (SELECT setting::int FROM pg_settings WHERE name='lock_timeout')",
            &[],
        )
        .await
        .unwrap();
    let waiter: i32 = row.get(0);
    let xid: String = row.get(1);
    assert_eq!(row.get::<_, i32>(2), 2000);
    let observe = async {
        let start = original.blocked(&queue.client, waiter, pid).await;
        queue
            .lease_boundary(JOB, &original.attempt, Duration::ZERO)
            .await;
        let release = clock(&queue.client).await;
        assert!(original.expires <= release && release < start + LOCK_LIMIT);
        blocking.rollback().await.unwrap();
        (start, release)
    };
    let ((after, decision), (start, release)) = tokio::join!(original.qualify(&probe), observe);
    assert!(release <= after && after < start + LOCK_LIMIT);
    assert_eq!(decision, renewal::Eligibility::Lost);
    assert!(
        probe
            .query_one(
                "SELECT count(*)=2 AND sum(n_tup_upd)=0 FROM pg_catalog.pg_stat_xact_user_tables
         WHERE schemaname='public' AND relname IN ('research_run','research_run_attempt')",
                &[],
            )
            .await
            .unwrap()
            .get::<_, bool>(0)
    );
    probe.rollback().await.unwrap();
    assert_eq!(
        queue
            .client
            .query_one("SELECT pg_xact_status($1::text::xid8)", &[&xid],)
            .await
            .unwrap()
            .get::<_, &str>(0),
        "aborted"
    );
    writeln!(
        std::io::stderr().lock(),
        "原 Attempt {} 放锁 {:?} 锁后 {:?} Lost，零更新，事务 {xid} 已回滚",
        original.attempt,
        release,
        after
    )
    .unwrap();
    drop(reader);
    driver.await.unwrap().unwrap();
}

async fn times_out(
    queue: &Queue,
    original: &Original,
    holder: &mut Client,
    mut worker: Worker,
    writer: i32,
    child: &FrozenChild,
) {
    // 收到派发之后第一次真实续租的 Parse，原会话已经取得 Run 锁。
    let gate = worker.locked().await;
    let _stage = Stage::start("renewal_timeout");
    let blocking = holder.transaction().await.unwrap();
    let pid = original.hold(&blocking).await;
    gate.send(()).unwrap();
    let start = original.blocked(&queue.client, writer, pid).await;
    // 代理只在 PostgreSQL 返回 55P03 且确认 ROLLBACK 后抵达第二个屏障。
    let rolled_back = worker.locked().await;
    let after = clock(&queue.client).await;
    assert!(start < after && after < original.expires);
    assert_eq!(queue.writer_sessions().await, [writer]);
    rolled_back.send(()).unwrap();
    let stopped = worker.event("stopped").await;
    child.assert_reaped(&stopped);
    assert_eq!(stopped["signal"], Signal::KILL.as_raw());
    // 保留代理与行锁，先独立确认原物理连接消失，避免被测试端断开掩盖。
    revoked(queue, writer).await;
    assert!(clock(&queue.client).await < original.expires);
    blocking.rollback().await.unwrap();
    let events = worker.finish(false).await;
    assert_stopped(&events);
    writeln!(
        std::io::stderr().lock(),
        "原 Attempt {} PostgreSQL 55P03 回滚 {:?} 原写会话 {writer} 已撤销",
        original.attempt,
        after
    )
    .unwrap();
}

fn assert_stopped(events: &[Value]) {
    assert_eq!(
        events
            .iter()
            .map(|e| e["event"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "worker_ready",
            "claimed",
            "child_started",
            "dispatched",
            "stopped"
        ]
    );
}

async fn exercise(fault: Fault) {
    let mut queue = timeout(WAIT, Queue::open()).await.unwrap();
    let (_fixture, receipt) = queue.admit().await;
    let run = receipt["run_id"].as_str().unwrap();
    let mut worker = Worker::start(&queue, &[(JOB, run, "QUEUED")], fault).await;
    let child = worker.dispatch_frozen(&queue, run).await;
    let original = Original::observe(&queue, run).await;
    assert_eq!(original.attempt, child.attempt);
    assert_eq!(child.fence, i64::from(original.number));
    assert_eq!(worker.events[0]["worker_id"], original.worker);
    let [writer]: [i32; 1] = queue.writer_sessions().await.try_into().unwrap();
    let (mut holder, connection) = isolated_config().connect(NoTls).await.unwrap();
    let driver = tokio::spawn(connection);
    if fault == Fault::RenewalTimeout {
        times_out(&queue, &original, &mut holder, worker, writer, &child).await;
        assert_eq!(Original::observe(&queue, run).await, original);
        queue.unpublished(&receipt).await;
        queue.wait_for_expiry(&child.attempt).await;
    } else {
        worker.disconnect().await;
        revoked(&queue, writer).await;
        child.signal(Signal::CONT);
        let events = worker.finish(false).await;
        assert_stopped(&events);
        child.assert_reaped(events.last().unwrap());
        assert_eq!(Original::observe(&queue, run).await, original);
        queue.unpublished(&receipt).await;
        crosses_deadline(&queue, &original, &mut holder).await;
    }
    drop(holder);
    driver.await.unwrap().unwrap();
    assert_eq!(Original::observe(&queue, run).await, original);
    assert!(clock(&queue.client).await >= original.expires);
    queue.unpublished(&receipt).await;
    recover(&mut queue, &receipt, &original).await;
    queue.close().await;
}

// 在同一只读快照中比较接管前后的身份。这里没有 Claim，也不调用更新入口。
async fn check_takeover(queue: &mut Queue, original: &Original, owner: &(String, String)) {
    use lease::Identity;
    use renewal::Eligibility;
    let tx = queue
        .client
        .build_transaction()
        .read_only(true)
        .isolation_level(tokio_postgres::IsolationLevel::RepeatableRead)
        .start()
        .await
        .unwrap();
    limits::apply(&tx).await.unwrap();
    assert_ne!(original.run, original.attempt);
    let active = Identity {
        kind: KIND,
        run: &original.run,
        attempt: &owner.0,
        worker: &owner.1,
        number: 2,
        revision: original.revision,
        state: "RUNNING",
        fence: 2,
    };
    let (start, before) = active.eligibility(&tx).await.unwrap();
    assert_eq!(before, Eligibility::Active);
    let old = Identity {
        attempt: &original.attempt,
        worker: &original.worker,
        number: original.number,
        fence: i64::from(original.number),
        ..active
    };
    for (field, stale) in [
        ("原认领", old),
        (
            "Run",
            Identity {
                run: &original.attempt,
                ..active
            },
        ),
        (
            "Attempt",
            Identity {
                attempt: &original.attempt,
                ..active
            },
        ),
        (
            "Worker",
            Identity {
                worker: &original.worker,
                ..active
            },
        ),
        (
            "尝试号",
            Identity {
                number: original.number,
                ..active
            },
        ),
        (
            "围栏",
            Identity {
                fence: i64::from(original.number),
                ..active
            },
        ),
        (
            "修订",
            Identity {
                revision: 0,
                ..active
            },
        ),
        (
            "状态",
            Identity {
                state: "CANCEL_REQUESTED",
                ..active
            },
        ),
    ] {
        let (at, result) = stale.eligibility(&tx).await.unwrap();
        assert!(at >= start);
        assert_eq!(result, Eligibility::Lost, "{field} 错配仍可续租");
    }
    // 确认整个反例窗口内，新租约并未自然过期。
    let (end, after) = active.eligibility(&tx).await.unwrap();
    assert!(end >= start);
    assert_eq!(after, Eligibility::Active);
    tx.rollback().await.unwrap();
}

async fn recover(queue: &mut Queue, receipt: &Value, original: &Original) {
    let run = original.run.as_str();
    let mut worker = Worker::start(queue, &[(JOB, run, "RUNNING")], Fault::Dispatch).await;
    let owner = worker.dispatch_frozen(queue, run).await;
    let attempts = queue.attempts(run, &["EXPIRED", "ACTIVE"]).await;
    assert_eq!(
        attempts[0],
        (original.attempt.clone(), original.worker.clone())
    );
    assert_eq!(attempts[1].0, owner.attempt);
    assert_ne!(attempts[1].0, original.attempt);
    assert_ne!(attempts[1].1, original.worker);
    assert_eq!(owner.fence, 2);
    let [writer]: [i32; 1] = queue.writer_sessions().await.try_into().unwrap();
    let renewed = worker.event("renewed").await;
    owner.check(&renewed);
    assert_eq!(renewed["worker_id"], attempts[1].1);
    check_takeover(queue, original, &attempts[1]).await;
    assert_eq!(queue.writer_sessions().await, [writer]);
    assert!(
        queue
            .client
            .query_one(
                "SELECT last_heartbeat_at>claimed_at AND lease_expires_at>clock_timestamp()
           AND lease_expires_at=last_heartbeat_at+interval '120 seconds'
         FROM public.research_run_attempt WHERE attempt_id=$1::text::uuid AND state='ACTIVE'",
                &[&owner.attempt],
            )
            .await
            .unwrap()
            .get::<_, bool>(0)
    );
    let command = receipt["command_id"].as_str().unwrap();
    let mut request = encode_record(
        &json!({"request_id":"retire","op":"cancel_research","body":{"command_id":command}}),
        1023,
    )
    .unwrap();
    request.push(b'\n');
    timeout(WAIT, worker.input.write_all(&request))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        worker.frame().await,
        json!({"request_id":"retire","result":{"command_id":command,"cancellation_recorded":true}})
    );
    let cancelled = worker.event("cancelled").await;
    owner.assert_reaped(&cancelled);
    assert_eq!(cancelled["signal"], Signal::KILL.as_raw());
    let events = worker.finish(true).await;
    assert_eq!(events.iter().filter(|e| e["event"] == "renewed").count(), 1);
    assert!(!events.iter().any(|e| matches!(
        e["event"].as_str(),
        Some("candidate_verified" | "attempt_failed")
    )));
    queue.verify(run, "CANCELLED").await;
    assert_eq!(
        queue.attempts(run, &["EXPIRED", "CANCELLED"]).await,
        attempts
    );
    queue
        .research_heartbeats(run, &attempts, &[("EXPIRED", 0), ("CANCELLED", 1)])
        .await;
    assert!(
        queue
            .client
            .query_one(
                "SELECT r.revision=3 AND a.last_heartbeat_at=$3 AND a.lease_expires_at=$4
         FROM public.research_run r JOIN public.research_run_attempt a USING(run_id)
         WHERE r.run_id=$1::text::uuid AND a.attempt_id=$2::text::uuid",
                &[
                    &run,
                    &original.attempt,
                    &original.claimed,
                    &original.expires
                ],
            )
            .await
            .unwrap()
            .get::<_, bool>(0)
    );
    queue.unpublished(receipt).await;
}
