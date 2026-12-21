//! 使用原 Worker 的进程身份和管道定位中断。空管道本身不能证明从未写过描述帧。
use super::{Fault, JOB, Queue, Signal, WAIT, Worker, cancel};
use crate::{
    attempt::{spot, table_for},
    backtest_preparation::cancel_manual,
    control::{FrozenChild, all_stopped},
};
use onlyalpha_json::Value;
use std::{fs, io::Write, os::unix::fs::FileTypeExt};
use tokio::{io::AsyncReadExt, net::unix::pipe::Receiver, time::timeout};

#[derive(Clone, Copy, Debug)]
pub(super) enum Boundary {
    BeforeDescriptor,
    AfterHandshake,
}

// 描述帧之前，子进程可能还没安装父进程退出信号。查库、取证失败或任务取消时，
// 只终止本例已绑定的原子进程，不依赖宿主退出时的级联清理。
struct PendingKill<'a>(Option<&'a FrozenChild>);

impl Drop for PendingKill<'_> {
    fn drop(&mut self) {
        if let Some(child) = self.0
            && let Err(error) = child.try_signal(Signal::KILL)
        {
            let _ = writeln!(std::io::stderr().lock(), "终止原计算进程失败 {error}");
        }
    }
}

async fn interrupt(
    worker: &Worker,
    queue: &Queue,
    child: &FrozenChild,
    boundary: Boundary,
) -> Receiver {
    let mut pending = PendingKill(Some(child));
    if let Boundary::BeforeDescriptor = boundary {
        child.signal(Signal::STOP);
        timeout(WAIT, async {
            while !all_stopped(child.pid).unwrap() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("未能确认原计算进程已暂停");
        worker.verify_attempt(queue, child).await;
    }
    let file = fs::File::open(format!("/proc/{}/fd/1", child.pid)).unwrap();
    assert!(file.metadata().unwrap().file_type().is_fifo());
    assert_eq!(rustix::io::ioctl_fionread(&file).unwrap(), 0);
    let counters = fs::read_to_string(format!("/proc/{}/io", child.pid)).unwrap();
    let count = |key: &str| {
        counters
            .lines()
            .find_map(|line| line.strip_prefix(key))
            .unwrap()
            .trim()
            .parse::<u64>()
            .unwrap()
    };
    let written = count("wchar:");
    let writes = count("syscw:");
    eprintln!(
        "计算进程 PID={} {boundary:?}，累计写入 {written} 字节，写调用 {writes} 次",
        child.pid
    );
    match boundary {
        // 计算进程第一笔输出是描述帧。若已写入，父端可能将其读走，必须拒绝本例。
        Boundary::BeforeDescriptor => assert_eq!((written, writes), (0, 0)),
        // dispatch_frozen 已见派发锁和 dispatched，并在计算开始前封住输入或 EOF。
        Boundary::AfterHandshake => assert!(written > 4 && writes > 0),
    }
    let output = Receiver::from_owned_fd(file.into()).unwrap();
    pending.0.take().unwrap().signal(Signal::KILL);
    output
}

async fn check_failure(
    queue: &mut Queue,
    kind: &str,
    receipt: &Value,
    failed: &Value,
    state: &str,
) {
    let run = receipt["run_id"].as_str().unwrap();
    queue.verify_all(&[(kind, run, state)]).await;
    if kind == JOB {
        let (attempt, worker) = &queue.attempts(run, &["FAILED"]).await[0];
        assert_eq!(failed["attempt_id"], attempt.as_str());
        assert_eq!(failed["worker_id"], worker.as_str());
    } else {
        spot::attempts(queue, run, &[(failed, "FAILED")]).await;
    }
    let row = queue
        .client
        .query_one(
            &format!(
                "SELECT failure_code,failure_detail FROM public.{}_attempt
                 WHERE run_id=$1::text::uuid AND attempt_id=$2::text::uuid AND state='FAILED'",
                table_for(kind)
            ),
            &[&run, &failed["attempt_id"].as_str().unwrap()],
        )
        .await
        .unwrap();
    assert_eq!(row.get::<_, &str>(0), "WORKER_PROCESS_LOST");
    assert_eq!(row.get::<_, &str>(1), "计算进程异常退出");
    queue.unpublished_job(kind, receipt).await;
}

pub(super) async fn run(boundary: Boundary) {
    for kind in [JOB, "BACKTEST"] {
        let mut queue = timeout(WAIT, Queue::open()).await.unwrap();
        let (fixture, receipt) = if kind == JOB {
            let (fixture, receipt) = queue.admit().await;
            (Some(fixture), receipt)
        } else {
            (None, spot::admit(&queue).await)
        };
        let run = receipt["run_id"].as_str().unwrap();
        let fault = match boundary {
            Boundary::BeforeDescriptor => Fault::None,
            Boundary::AfterHandshake => Fault::Dispatch,
        };
        let mut worker = Worker::start(&queue, &[(kind, run, "QUEUED")], fault).await;
        let child = match boundary {
            Boundary::BeforeDescriptor => {
                let claimed = worker.event("claimed").await;
                let started = worker.event("child_started").await;
                worker.bind_child(run, &claimed, &started)
            }
            Boundary::AfterHandshake => worker.dispatch_frozen(&queue, run).await,
        };
        let mut output = interrupt(&worker, &queue, &child, boundary).await;
        let failed = worker.event("attempt_failed").await;
        child.assert_reaped(&failed);
        assert_eq!(failed["stage"], "Process");
        assert_eq!(failed["signal"], Signal::KILL.as_raw());
        assert!(failed["exit_code"].is_null());
        assert_eq!(
            timeout(WAIT, output.read(&mut [0])).await.unwrap().unwrap(),
            0
        );
        let events = worker.finish(false).await;
        assert!(!events.iter().any(|e| e["event"] == "candidate_verified"));
        assert_eq!(
            events.iter().filter(|e| e["event"] == "dispatched").count(),
            usize::from(matches!(boundary, Boundary::AfterHandshake))
        );
        check_failure(&mut queue, kind, &receipt, &failed, "RUNNING").await;
        if let Some(fixture) = fixture {
            cancel(&fixture, &receipt).await;
        } else {
            cancel_manual(&receipt).await;
        }
        let recovery = Worker::start(&queue, &[(kind, run, "CANCEL_REQUESTED")], Fault::None)
            .await
            .finish(true)
            .await;
        assert!(!recovery.iter().any(|e| e["event"] == "claimed"));
        check_failure(&mut queue, kind, &receipt, &failed, "CANCELLED").await;
        queue.close().await;
    }
}
