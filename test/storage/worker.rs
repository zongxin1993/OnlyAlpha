use super::{AdmissionError, CommandId, RunCommandKind};
#[path = "../../src/worker/control/cancellation.rs"]
mod cancellation;
pub(super) mod diagnostics;
pub(crate) use onlyalpha::worker::schedule;
#[path = "../../src/storage/postgres/attempt/history.rs"]
mod history;
use schedule::{Control, Operation, Schedule, ScheduleError};
use std::time::{Duration, Instant};

#[cfg(any(target_os = "linux", target_os = "macos"))]
use crate::supervision::lifecycle as dispatch;
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
#[path = "../../src/worker/process/dispatch.rs"]
mod dispatch;

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn spot_probe_rejects_altered_economics() {
    use onlyalpha::{runtime_generation::Error, worker::verify_spot_probe};
    #[cfg(target_os = "macos")]
    let wasm = super::required("ONLYALPHA_BACKTEST_MARKET_WASM");
    #[cfg(target_os = "linux")]
    let wasm = "/artifacts/spot-probe.wasm";
    let mut bytes = std::fs::read(wasm).unwrap();
    let proof = verify_spot_probe(&bytes).unwrap();
    assert_eq!(proof["contract"], "ONLYALPHA_SPOT_EXECUTION_PROBE_V2");
    assert_eq!(proof["execution_config_version"], 5);
    assert_eq!(proof["account_checkpoint_version"], 6);
    assert_eq!(proof["bars"], 6);
    assert_eq!(proof["trades"], 2);
    assert_eq!(proof["fill_sequences"], onlyalpha_json::json!([4, 6]));
    assert_eq!(proof["final_cash"], "9999.99760000");
    assert_eq!(proof["final_quantity"], "0");
    assert_eq!(proof["fees"], "0.00200000");
    assert_eq!(proof["altered_body_rejected"], true);
    assert_eq!(proof["altered_binding_rejected"], true);
    assert_eq!(proof["content_sha256"].as_str().unwrap().len(), 64);
    assert_eq!(proof["artifact_size"], 2_281_870);
    assert_eq!(
        proof["artifact_sha256"],
        "0b3e233af00417c7268e75ad13fb484a2de19a4d583907084aba51d867530058"
    );
    bytes[0] ^= 1;
    assert!(matches!(
        verify_spot_probe(&bytes),
        Err(Error::RuleInstallation)
    ));
    bytes[0] ^= 1;
    bytes.pop();
    assert!(matches!(
        verify_spot_probe(&bytes),
        Err(Error::RuleInstallation)
    ));

    #[cfg(target_os = "macos")]
    check_unbound_requests();
}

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

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn official_spot_series_respects_the_registered_family_and_tail_budget() {
    use onlyalpha_calculation::factor_expr::FactorExpr;
    use onlyalpha_domain::time::OnlyTimestamp;
    use onlyalpha_json::parse_record;
    use onlyalpha_runtime::{
        OnlyAlphaRuntime, ResearchPanel,
        research::time_series::{Sampling, Study},
    };
    use sha2::{Digest, Sha256};
    use std::{collections::BTreeMap, fs, path::PathBuf};
    const START: i64 = 1_796_083_200_000_000_000;
    const MINUTE: i64 = 60_000_000_000;
    let pin = parse_record(
        include_bytes!("../../test-data/crypto-backtest/usdm-official-day-sources-2026-12-01.json"),
        64 * 1024,
    )
    .unwrap();
    #[cfg(target_os = "macos")]
    let csv = PathBuf::from(super::required("ONLYALPHA_BACKTEST_DAY_EVIDENCE_DIR"))
        .join("spot/original.csv");
    #[cfg(target_os = "linux")]
    let csv = PathBuf::from("/inputs/day/spot/original.csv");
    assert!(fs::metadata(&csv).unwrap().len() < 1024 * 1024);
    let data = fs::read_to_string(csv).unwrap();
    let digest = Sha256::digest(data.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    assert_eq!(pin["archives"]["spot"]["csv_sha256"], digest);
    assert_eq!(data.lines().count(), 1440);
    let mut times = Vec::new();
    let mut close = Vec::new();
    for (i, row) in data.lines().take(202).enumerate() {
        let fields = row.split(',').collect::<Vec<_>>();
        let opened = START + i as i64 * MINUTE;
        assert_eq!(fields[0].parse::<i64>().unwrap() * 1000, opened);
        assert_eq!(
            (fields[6].parse::<i64>().unwrap() + 1) * 1000,
            opened + MINUTE
        );
        times.push(OnlyTimestamp::from_unix_nanos((opened + MINUTE).into()));
        close.push(Some(fields[4].parse().unwrap()));
    }
    // 离线计算使用原件摘要标识此面板，不能用它签发正式 Dataset 授权。
    let panel = ResearchPanel::new(
        &digest,
        vec![(
            "BTCUSDT.BINANCE".parse().unwrap(),
            times,
            BTreeMap::from([("close".into(), close)]),
        )],
        2,
    )
    .unwrap();
    let runtime = OnlyAlphaRuntime::new().unwrap();
    let expression = FactorExpr::compile("Mean($close, 3)").unwrap();
    let mut points = None;
    for (replicates, expected) in [(400, "TAIL_RESOLUTION"), (4096, "AVAILABLE")] {
        let study = Study::new(
            START + 3 * MINUTE,
            START + 203 * MINUTE,
            MINUTE,
            1,
            Sampling {
                expected_block_length: 5,
                replicates,
                confidence_bps: 9500,
                seed: [0x33; 32],
            },
        )
        .unwrap();
        let completion = runtime
            .run_time_series(&panel, &expression, expression.fingerprint(), &study)
            .unwrap();
        let mut members = completion.members();
        assert_eq!(members["CALCULATION_VALUES"].as_array().unwrap().len(), 202);
        let mut observed = Vec::new();
        for sample in completion.samples() {
            assert_eq!(sample.diagnostics().complete_pairs, 99);
            assert_eq!(sample.diagnostics().boundary_exclusions, 1);
            let result = sample.to_record();
            for metric in ["pearson", "spearman"] {
                assert_eq!(result[metric]["point"]["status"], "VALID");
                observed.push(result[metric]["point"].clone());
                assert_eq!(result[metric]["interval"]["status"], expected);
            }
        }
        if let Some(prior) = points.replace(observed) {
            assert_eq!(points.as_ref().unwrap(), &prior);
        }
        members["STATISTICS"].as_array_mut().unwrap().swap(0, 1);
        assert!(completion.verify_members(&members).is_err());
    }
}

#[test]
fn heartbeats_and_control_work_have_reserved_deadlines() {
    let start = Instant::now();
    let mut schedule = Schedule::new(start);
    for round in [0, 30, 60] {
        for request in [Control::Finish(1), Control::Command, Control::Finish(0)] {
            schedule.enqueue(request).unwrap();
            assert_eq!(schedule.enqueue(request), Err(ScheduleError::Busy));
        }
        assert_eq!(
            schedule.enqueue(Control::Finish(2)),
            Err(ScheduleError::InvalidSlot)
        );
        for (offset, operation) in [
            (0, Operation::Renew(0)),
            (6, Operation::Renew(1)),
            (12, Operation::Control(Control::Finish(1))),
            (18, Operation::Control(Control::Command)),
            (24, Operation::Control(Control::Finish(0))),
        ] {
            let at = start + Duration::from_secs(round + offset);
            assert_eq!(schedule.next_start(), at);
            let issued = schedule.begin(at + Duration::from_secs(1)).unwrap();
            assert_eq!(issued.operation(), operation);
            assert_eq!(issued.deadline(), at + Duration::from_secs(6));
            schedule
                .complete(issued, at + Duration::from_secs(6))
                .unwrap();
        }
    }
    let first = schedule.begin(start + Duration::from_secs(90)).unwrap();
    assert_eq!(first.deadline(), start + Duration::from_secs(95));
    check_deferred_dispatch();
    diagnostics::check_exit_order();
}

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

#[tokio::test]
async fn expired_slots_and_late_receipts_stop_the_writer() {
    check_interrupted_cancellation().await;
    diagnostics::check_interrupted_claim().await;
    crate::wire::check_claim_trace();
    check_lease_receipts();
    check_takeover_history();
    // 控制组不装载市场组件。两组真实末帧及现货探针仍须各自执行。
    crate::supervision::check_terminal_decisions();
    let start = Instant::now();
    let mut missed = Schedule::new(start);
    let late = start + Duration::from_millis(1001);
    assert_eq!(missed.begin(late).unwrap_err(), ScheduleError::Missed);
    assert_eq!(missed.begin(start).unwrap_err(), ScheduleError::Stopped);
    let mut busy = Schedule::new(start);
    let first = busy.begin(start).unwrap();
    assert_eq!(busy.begin(start).unwrap_err(), ScheduleError::Busy);
    assert_eq!(
        busy.complete(first, start + Duration::from_millis(5001)),
        Err(ScheduleError::Missed)
    );
    assert_eq!(busy.enqueue(Control::Command), Err(ScheduleError::Stopped));
    assert_eq!(
        busy.begin(start + Duration::from_secs(6)).unwrap_err(),
        ScheduleError::Stopped
    );

    // 许可只作用于原子进程。回收、停止等待和超过进程预算都不能被记为派发，
    // 也不能让仍在期限内的另一槽失去自己的许可。
    let end = Instant::now() + Duration::from_secs(120);
    let (healthy, mut waiting) = dispatch::Dispatch::new(end);
    let (reaped, mut stopped) = dispatch::Dispatch::new(end);
    let queued = reaped.clone();
    reaped.revoke();
    assert!(!queued.grant(end));
    assert_eq!(
        stopped.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Closed)
    );
    let (abandoned, receiver) = dispatch::Dispatch::new(end);
    drop(receiver);
    assert!(!abandoned.grant(end));
    let (expired, mut late) = dispatch::Dispatch::new(start);
    assert!(!expired.grant(end));
    assert_eq!(
        late.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Closed)
    );
    let until = start + Duration::from_secs(5);
    assert!(healthy.grant(until));
    assert!(!healthy.grant(end));
    assert_eq!(waiting.try_recv(), Ok(until));
}

async fn check_interrupted_cancellation() {
    use cancellation::Cancellation;
    for kind in [RunCommandKind::Research, RunCommandKind::Backtest] {
        let original = CommandId::parse("22222222-2222-4222-8222-222222222222").unwrap();
        let queued = || Some(Cancellation::new("cancel-a".into(), original.clone(), kind));
        let mut waiting = queued();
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
