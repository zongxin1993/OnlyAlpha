use super::{AdmissionError, CommandId, RunCommandKind};
#[path = "../../../src/worker/control/cancellation.rs"]
mod cancellation;
pub(super) mod diagnostics;
pub(crate) use onlyalpha::worker::schedule;
#[path = "../../../src/storage/postgres/attempt/history.rs"]
pub(super) mod history;
use schedule::{Control, Operation, Schedule, ScheduleError};
use std::time::{Duration, Instant};

#[cfg(any(target_os = "linux", target_os = "macos"))]
use crate::supervision::lifecycle as dispatch;
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
#[path = "../../../src/worker/process/dispatch.rs"]
mod dispatch;

include!("../../issue/test_worker_spot_probe.rs");

#[cfg(target_os = "macos")]
fn check_unbound_requests() {
    // Mac 子进程没有 Linux 部署描述。以下仅核对真实入口拒绝请求、无结果并退出。
    // 协议和用途的单变量对照由 verify_spot_probe 在同一解码器上完成。
    use std::{
        io::Write,
        os::unix::process::CommandExt,
        process::{Command, Stdio},
    };
    let current = "ONLYALPHA_SPOT_PIPE_V2";
    let old = "ONLYALPHA_SPOT_PIPE_V1";
    for (name, purpose, protocol) in [
        (
            "onlyalpha-backtest-compute",
            "BACKTEST_PREPARATION_VALIDATION",
            current,
        ),
        (
            "onlyalpha-backtest-validation",
            "BACKTEST_EXECUTION",
            current,
        ),
        ("onlyalpha-research-compute", "BACKTEST_EXECUTION", current),
        ("onlyalpha-backtest-compute", "BACKTEST_EXECUTION", old),
        (
            "onlyalpha-backtest-validation",
            "BACKTEST_PREPARATION_VALIDATION",
            old,
        ),
    ] {
        let (watch, _parent) = std::io::pipe().unwrap();
        let mut child = Command::new(env!("CARGO_BIN_EXE_OnlyAlpha"))
            .arg0(name)
            .env_clear()
            .current_dir("/")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(watch)
            .spawn()
            .unwrap();
        let header = onlyalpha_json::compact_bytes(&onlyalpha_json::json!({
            "protocol":protocol,"purpose":purpose,"scope":{},"parts":[]
        }));
        let mut request = child.stdin.take().unwrap();
        request
            .write_all(&(header.len() as u32).to_be_bytes())
            .unwrap();
        request.write_all(&header).unwrap();
        drop(request);
        let output = child.wait_with_output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(output.stdout, b"\0\0\0\x04null");
    }
}

include!("../../issue/test_worker_spot_series.rs");

include!("../../issue/test_worker_heartbeat_deadline.rs");

fn check_deferred_dispatch() {
    use tokio::sync::oneshot::error::TryRecvError;

    let advance = |schedule: &mut Schedule, expected| {
        let at = schedule.next_start();
        let window = schedule.begin(at).unwrap();
        assert_eq!(window.operation(), expected);
        let deadline = window.deadline();
        schedule.complete(window, at).unwrap();
        deadline
    };
    // 取消先占普通位置，槽 1 握手后暂存许可，继而某槽回收并排入收尾。
    // None 代表取消被拒。只有原槽仍在等待时才应在已有收尾后重排派发。
    for (finished, cancelled) in [
        (1, None),
        (1, Some(0)),
        (0, Some(1)),
        (0, None),
        (0, Some(0)),
    ] {
        let start = Instant::now();
        let mut schedule = Schedule::new(start);
        advance(&mut schedule, Operation::Renew(0));
        advance(&mut schedule, Operation::Renew(1));
        schedule.enqueue(Control::Command).unwrap();
        let end = start + Duration::from_secs(120);
        let (permit, mut waiting) = dispatch::Dispatch::new(end);
        let mut ready = Some((1, permit.clone()));
        if finished == 1 {
            permit.revoke();
        }
        schedule.enqueue(Control::Finish(finished)).unwrap();
        advance(&mut schedule, Operation::Control(Control::Command));
        dispatch::Dispatch::requeue_after_command(&mut ready, &mut schedule, |slot| {
            slot != finished && Some(slot) != cancelled
        })
        .unwrap();
        advance(&mut schedule, Operation::Control(Control::Finish(finished)));
        if finished == 1 || cancelled == Some(1) {
            assert!(ready.is_none());
            assert_eq!(waiting.try_recv(), Err(TryRecvError::Closed));
            advance(&mut schedule, Operation::Idle);
        } else {
            assert_eq!(waiting.try_recv(), Err(TryRecvError::Empty));
            let until = advance(&mut schedule, Operation::Control(Control::Command));
            let (slot, release) = ready.take().unwrap();
            assert_eq!(slot, 1);
            assert!(release.grant(until));
            assert_eq!(waiting.try_recv(), Ok(until));
            assert!(!permit.grant(end));
        }
    }
}

include!("../../issue/test_worker_writer_deadline.rs");

async fn check_interrupted_cancellation() {
    use cancellation::Cancellation;
    for kind in [RunCommandKind::Research, RunCommandKind::Backtest] {
        let original = CommandId::parse("22222222-2222-4222-8222-222222222222").unwrap();
        let queued = || Some(Cancellation::new("cancel-a".into(), original.clone(), kind));
        let mut waiting = queued();
        assert_eq!(waiting.as_ref().unwrap().request_id(), "cancel-a");
        // 只构造 Future，没有轮询，排空时仍能确定取消未开始。
        drop(Cancellation::submit(
            &mut waiting,
            async |_, _| unreachable!(),
        ));
        assert_eq!(
            waiting.take().unwrap().interrupted(),
            ("cancel-a".into(), AdmissionError::Unavailable)
        );

        let mut active = queued();
        let mut entered = false;
        let operation = Cancellation::submit(&mut active, async |command, job| {
            assert_eq!(command, &original);
            assert_eq!(job, kind);
            entered = true;
            std::future::pending::<()>().await;
        });
        // 和控制时隙一样，在等待回执时丢弃 Future，不能推断事务已回滚。
        assert!(
            tokio::time::timeout(Duration::ZERO, operation)
                .await
                .is_err()
        );
        assert!(entered);
        assert!(
            Cancellation::submit(&mut active, async |_, _| panic!("重复提交取消"))
                .await
                .is_err()
        );
        assert_eq!(
            active.take().unwrap().interrupted(),
            ("cancel-a".into(), AdmissionError::OutcomeUnknown)
        );
        for receipt in [
            Ok(()),
            Err(AdmissionError::Denied),
            Err(AdmissionError::OutcomeUnknown),
        ] {
            let mut slot = queued();
            let reply = Cancellation::submit(&mut slot, async |_, _| receipt)
                .await
                .unwrap();
            assert_eq!(reply, ("cancel-a".into(), original.clone(), receipt));
            assert!(slot.is_none(), "有答复的取消不能在排空时再次答复");
        }
    }
}

fn check_lease_receipts() {
    use history::{Active, Lease};
    let claimed = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1000);
    let span = Duration::from_secs(120);
    let tick = Duration::from_micros(1);
    let row = |heartbeat| Lease {
        claimed,
        heartbeat,
        expires: heartbeat + span,
    };
    let first = row(claimed);
    let next = row(claimed + Duration::from_secs(30));
    let original = Active {
        id: CommandId::parse("11111111-1111-4111-8111-111111111111").unwrap(),
        worker: "22222222-2222-4222-8222-222222222222".into(),
        number: 1,
        fence: 1,
        lease: first,
    };
    let owner = Active {
        id: CommandId::parse("33333333-3333-4333-8333-333333333333").unwrap(),
        worker: "44444444-4444-4444-8444-444444444444".into(),
        number: 2,
        fence: 2,
        lease: next,
    };
    assert!(first.initial());
    assert!(!next.initial());
    assert!(
        !Lease {
            expires: first.expires + tick,
            ..first
        }
        .initial()
    );
    assert!(first.renewed_by(next));
    assert!(next.renewed_by(row(next.expires - tick)));
    assert!(!next.renewed_by(row(next.expires)));
    assert!(!next.renewed_by(row(next.expires + tick)));
    assert!(!next.renewed_by(first));
    assert!(!next.renewed_by(next));
    assert!(!first.renewed_by(Lease {
        claimed: claimed + tick,
        ..next
    }));
    for expires in [next.expires - tick, next.expires + tick] {
        assert!(!first.renewed_by(Lease { expires, ..next }));
    }
    // 同一 Attempt 的旧回执、未确认的心跳均不能替换已确认的原租约。
    assert!(owner.matches_locked(Some(&owner)));
    assert!(!owner.matches_locked(None));
    assert!(!original.matches_locked(Some(&owner)));
    for stale in [
        Active {
            id: original.id,
            ..owner.clone()
        },
        Active {
            worker: original.worker,
            ..owner.clone()
        },
        Active {
            number: original.number,
            ..owner.clone()
        },
        Active {
            fence: original.fence,
            ..owner.clone()
        },
        Active {
            lease: first,
            ..owner.clone()
        },
        Active {
            lease: row(next.heartbeat + tick),
            ..owner.clone()
        },
        Active {
            lease: Lease {
                claimed: claimed + tick,
                ..next
            },
            ..owner.clone()
        },
        Active {
            lease: Lease {
                expires: next.expires - tick,
                ..next
            },
            ..owner.clone()
        },
    ] {
        assert!(!stale.matches_locked(Some(&owner)));
    }
}

fn check_takeover_history() {
    use history::{Failure, Record, Stopped};
    use std::time::SystemTime;
    let claimed = SystemTime::UNIX_EPOCH + Duration::from_secs(1000);
    let end = claimed + Duration::from_secs(120);
    // 原子进程已回收，收尾时须重新裁决锁内的取消意图。失权不等于已取消。
    for failure in [
        Failure::Start,
        Failure::Process,
        Failure::Handshake,
        Failure::Protocol,
        Failure::Execution,
    ] {
        let reported = Stopped::Failed(failure);
        assert_eq!(reported.resolve("RUNNING"), Some(reported));
        assert_eq!(
            reported.resolve("CANCEL_REQUESTED"),
            Some(Stopped::Cancelled)
        );
        for state in ["QUEUED", "CANCELLED", "COMPLETED", "FAILED"] {
            assert_eq!(reported.resolve(state), None);
        }
        assert_eq!(
            reported.finishes_run(1),
            !matches!(failure, Failure::Start | Failure::Process)
        );
        assert!(reported.finishes_run(3));
    }
    assert_eq!(Stopped::Cancelled.resolve("RUNNING"), None);
    assert_eq!(
        Stopped::Cancelled.resolve("CANCEL_REQUESTED"),
        Some(Stopped::Cancelled)
    );
    assert!(Stopped::Cancelled.finishes_run(1));
    for kind in [RunCommandKind::Research, RunCommandKind::Backtest] {
        let phase = (kind == RunCommandKind::Research).then_some("OPERATIONAL");
        let mut first = Record {
            number: 1,
            fence: 1,
            lease: history::Lease {
                claimed,
                heartbeat: claimed,
                expires: end,
            },
            finished: Some(end),
            state: "EXPIRED",
            phase,
            code: Some("LEASE_EXPIRED"),
            detail: Some("租约已过期"),
        };
        assert!(first.valid(kind, "RUNNING", 2, None));
        first.finished = Some(end - Duration::from_micros(1));
        assert!(!first.valid(kind, "RUNNING", 2, None));
        first.finished = Some(end);
        first.detail = None;
        assert!(!first.valid(kind, "RUNNING", 2, None));
        first.state = "FAILED";
        first.finished = Some(end - Duration::from_secs(1));
        for (failure, detail) in [
            (Failure::Start, "无法启动计算进程"),
            (Failure::Process, "计算进程异常退出"),
        ] {
            let (_, code, _) = failure.for_job(kind);
            assert!(history::retryable(code));
            first.code = Some(code);
            first.detail = Some(detail);
            assert!(first.valid(kind, "RUNNING", 2, None));
            first.phase = Some("EXECUTION");
            assert!(!first.valid(kind, "RUNNING", 2, None));
            first.phase = phase;
            first.detail = Some("租约已过期");
            assert!(!first.valid(kind, "RUNNING", 2, None));
        }
        first.detail = Some("计算进程异常退出");
        assert!(first.valid(kind, "RUNNING", 2, None));
        first.finished = Some(end);
        assert!(!first.valid(kind, "RUNNING", 2, None));
        first.finished = Some(end - Duration::from_secs(1));
        let start = first.finished.unwrap();
        let mut next = Record {
            number: 2,
            fence: 2,
            lease: history::Lease {
                claimed: start,
                heartbeat: start,
                expires: start + Duration::from_secs(120),
            },
            finished: None,
            state: "ACTIVE",
            phase: None,
            code: None,
            detail: None,
        };
        assert!(next.valid(kind, "RUNNING", 2, Some(&first)));
        assert!(!next.valid(kind, "CANCELLED", 2, Some(&first)));
        assert!(!next.valid(kind, "RUNNING", 3, Some(&first)));
        next.lease.claimed -= Duration::from_micros(1);
        assert!(!next.valid(kind, "RUNNING", 2, Some(&first)));
        next.lease.claimed = start;
        next.lease.heartbeat = start - Duration::from_micros(1);
        next.lease.expires -= Duration::from_micros(1);
        assert!(!next.valid(kind, "RUNNING", 2, Some(&first)));
        next.lease.heartbeat = start;
        next.lease.expires += Duration::from_micros(1);
        assert!(next.valid(kind, "RUNNING", 2, Some(&first)));
        next.fence = 1;
        assert!(!next.valid(kind, "RUNNING", 2, Some(&first)));
        next.fence = 2;
        next.number = 3;
        assert!(!next.valid(kind, "RUNNING", 3, Some(&first)));
        next.number = 2;
        next.state = "CANCELLED";
        next.finished = Some(end);
        assert!(next.valid(kind, "CANCELLED", 2, Some(&first)));
        assert!(!next.valid(kind, "RUNNING", 2, Some(&first)));
        next.finished = Some(next.lease.expires);
        assert!(!next.valid(kind, "CANCELLED", 2, Some(&first)));
        next.lease.heartbeat = end;
        next.lease.expires = end + Duration::from_secs(120);
        next.finished = Some(end - Duration::from_micros(1));
        assert!(!next.valid(kind, "CANCELLED", 2, Some(&first)));
        next.finished = Some(end);
        assert!(next.valid(kind, "CANCELLED", 2, Some(&first)));
        assert!(!first.valid(kind, "RUNNING", 4, None));
        for failure in [Failure::Handshake, Failure::Protocol, Failure::Execution] {
            let (stage, code, detail) = failure.for_job(kind);
            assert!(!history::retryable(code));
            first.phase = (kind == RunCommandKind::Research).then_some(stage);
            first.code = Some(code);
            first.detail = Some(detail);
            assert!(!first.valid(kind, "RUNNING", 2, None));
        }
    }
}
