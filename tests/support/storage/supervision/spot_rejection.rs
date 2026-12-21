//! 只观察已完成派发的一个计算子进程。原 Worker 仍负责回收、复算和业务终结。
use super::{frame, spot_frames, terminal};
use crate::{
    Stage,
    control::{FrozenChild, Worker, all_stopped},
    sha256,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use onlyalpha_json::{Value, json};
use rustix::io::ioctl_fionread;
use std::{
    fs::{self, OpenOptions},
    io::{self, ErrorKind, Write},
    os::unix::{
        fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
        process::ExitStatusExt,
    },
    process::ExitStatus,
    time::Instant,
};
use tokio::{io::AsyncReadExt, net::unix::pipe::Receiver, time::timeout_at};

pub(crate) struct Rejection {
    digest: String,
    wire: Vec<u8>,
}

fn expected(code: &str) -> Value {
    json!({"category":"EXECUTION_REJECTED","stage":"FINISH","code":code})
}

fn check(wire: &[u8], digest: &str, error: &Value) -> io::Result<()> {
    let received = spot_frames::read_response(&mut &wire[..], digest, false)?
        .err()
        .ok_or_else(frame::invalid)?;
    spot_frames::check_rejection(Some(error), &received)
}

impl Rejection {
    pub(crate) async fn capture(worker: &Worker, child: &FrozenChild, contradict: bool) -> Self {
        Self::capture_expected(
            worker,
            child,
            expected("SPOT_SIMULATION_NOTIONAL"),
            contradict.then(|| expected("SPOT_SIMULATION_MIN_NOTIONAL")),
        )
        .await
    }

    pub(crate) async fn capture_expected(
        worker: &Worker,
        child: &FrozenChild,
        error: Value,
        replacement: Option<Value>,
    ) -> Self {
        let contradict = replacement.is_some();
        let mut child_resume = child.resume_guard();
        let dispatched = worker.events.last().expect("原回测没有派发事件");
        assert_eq!(dispatched["event"], "dispatched");
        child.check(dispatched);
        let started = Instant::now();
        // 逆序析构。中断时也先关掉额外管道端，再唤醒原宿主和仍暂停的子进程。
        let mut parent_resume;
        let deadline = child.response_deadline();
        let path = format!("/proc/{}/fd/1", child.pid);
        let read = fs::File::open(&path).unwrap();
        let mut write = OpenOptions::new()
            .write(true)
            .custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32)
            .open(&path)
            .unwrap();
        let info = read.metadata().unwrap();
        let other = write.metadata().unwrap();
        assert!(info.file_type().is_fifo());
        assert_eq!((info.dev(), info.ino()), (other.dev(), other.ino()));
        assert_eq!(ioctl_fionread(&read).unwrap(), 0);
        let mut reader = Receiver::from_owned_fd(read.into()).unwrap();
        let parent = worker.process.0.id();
        assert!(Instant::now() < deadline, "本次派发已无完整取证窗口");
        parent_resume = worker.pause_for_response();
        let result = timeout_at(deadline.into(), async {
            // 父端的所有读线程都暂停后，才允许原子进程写响应，避免抢读。
            // 暂停期间不能同步写日志或触发断言的 panic hook。先返回错误，
            // 关闭全部额外管道端并恢复宿主后再报告。
            while !all_stopped(parent)? {
                tokio::task::yield_now().await;
            }
            child_resume.resume()?;
            let size = reader.read_u32().await?;
            if !(1..=4092).contains(&size) {
                return Err(frame::invalid());
            }
            let mut wire = size.to_be_bytes().to_vec();
            wire.resize(size as usize + 4, 0);
            reader.read_exact(&mut wire[4..]).await?;
            // 额外写端尚在，不能靠 EOF 判断子进程已写完。必须等原 PID 退出。
            loop {
                let status = fs::read_to_string(format!("/proc/{}/status", child.pid))?;
                if status.lines().any(|line| line.starts_with("State:\tZ")) {
                    if !status
                        .lines()
                        .any(|line| line == format!("PPid:\t{parent}"))
                    {
                        return Err(frame::invalid());
                    }
                    break;
                }
                tokio::task::yield_now().await;
            }
            if !all_stopped(parent)? || ioctl_fionread(&reader)? != 0 {
                return Err(frame::invalid());
            }
            let envelope = frame::read_frame(&mut wire.as_slice(), spot_frames::META, true)?;
            let digest = envelope["request_sha256"]
                .as_str()
                .filter(|s| onlyalpha_wasm_host::is_valid_sha256_hex(s))
                .ok_or_else(frame::invalid)?
                .to_owned();
            check(&wire, &digest, &error)?;
            let mut altered = Vec::new();
            let elapsed = if let Some(alternative) = &replacement {
                let begin = Instant::now();
                spot_frames::write_rejection(&mut altered, &digest, alternative.clone())?;
                check(&altered, &digest, alternative)?;
                if altered == wire {
                    return Err(frame::invalid());
                }
                Some(begin.elapsed())
            } else {
                None
            };
            let sent = if contradict { &altered } else { &wire };
            if sent.len() > 4096
                || write.write(sent)? != sent.len()
                || ioctl_fionread(&reader)? != sent.len() as u64
            {
                return Err(frame::invalid());
            }
            Ok((Self { digest, wire }, altered, elapsed))
        })
        .await;
        drop(write);
        drop(reader);
        parent_resume.resume().unwrap();
        drop(child_resume);
        let resumed = Instant::now();
        assert!(resumed < deadline, "未在派发取证窗口内恢复原进程");
        let (reply, altered, elapsed) = result
            .expect("拒绝帧取证超时")
            .expect("未在原管道取得完整、可复核的真实拒绝");
        Stage::record("spot_response", resumed.duration_since(started));
        if let Some(elapsed) = elapsed {
            Stage::record("spot_contradiction", elapsed);
        }
        let sent = if contradict { &altered } else { &reply.wire };
        // 原管道已关闭附加端并恢复。包括大端长度前缀，供原宿主的复算摘要逐字核对。
        let line = format!(
            "SPOT_REJECTION_FRAMES parent={parent} child={} run={} attempt={} request_sha256={} original_sha256={} forwarded_sha256={} original_b64={} forwarded_b64={}\n",
            child.pid,
            dispatched["run_id"].as_str().unwrap(),
            child.attempt,
            reply.digest,
            sha256(&reply.wire),
            sha256(sent),
            STANDARD.encode(&reply.wire),
            STANDARD.encode(sent)
        );
        io::stderr()
            .lock()
            .write_all(line.as_bytes())
            .expect("未留存原拒绝帧和转发帧");
        reply
    }

    pub(crate) fn assert_completion_counterexamples(&self, error: &Value) {
        let received = spot_frames::read_response(&mut self.wire.as_slice(), &self.digest, false)
            .unwrap()
            .unwrap_err();
        spot_frames::check_rejection(Some(error), &received).unwrap();
        assert_eq!(
            spot_frames::check_rejection(None, &received)
                .unwrap_err()
                .kind(),
            ErrorKind::InvalidData
        );
        let maximum = error["maximum"].as_u64().unwrap();
        for (key, value) in [
            ("unit", json!("NODES")),
            ("measurement", json!("EXACT")),
            ("required", json!(maximum)),
            ("required", json!(maximum + 2)),
        ] {
            let mut changed = received.clone();
            changed[key] = value;
            let mut wire = Vec::new();
            spot_frames::write_rejection(&mut wire, &self.digest, changed.clone()).unwrap();
            check(&wire, &self.digest, &changed).unwrap();
            assert_eq!(
                check(&wire, &self.digest, error).unwrap_err().kind(),
                ErrorKind::InvalidData
            );
        }
        assert_eq!(
            check(&self.wire, &sha256(&self.wire), error)
                .unwrap_err()
                .kind(),
            ErrorKind::InvalidData
        );
        assert_eq!(
            check(&self.wire[..self.wire.len() - 1], &self.digest, error)
                .unwrap_err()
                .kind(),
            ErrorKind::UnexpectedEof
        );
        let mut trailing = self.wire.clone();
        trailing.push(0);
        assert_eq!(
            check(&trailing, &self.digest, error).unwrap_err().kind(),
            ErrorKind::InvalidData
        );

        // 对端成功帧只有与独立复演字节完全相符才可接收。诊断预算不再是接收上限。
        let size = usize::try_from(maximum).unwrap();
        for n in [size - 1, size, size + 1] {
            let expected = spot_frames::Members::Single(vec![b'x'; n]);
            let mut wire = vec![];
            spot_frames::write_success(&mut wire, &self.digest, false, &expected).unwrap();
            let mut unread = wire.as_slice();
            let header = frame::read_frame(&mut unread, spot_frames::META, false).unwrap();
            let other = spot_frames::Members::Single(vec![b'y'; n]);
            let remaining = unread.len();
            assert!(
                spot_frames::success_body(&mut unread, &header, &self.digest, false, &other)
                    .is_err()
            );
            assert_eq!(unread.len(), remaining);
            spot_frames::success_body(&mut unread, &header, &self.digest, false, &expected)
                .unwrap();
            assert!(unread.is_empty());
        }

        let classify = |status, operation| {
            terminal::classify::<(), ()>(ExitStatus::from_raw(status), operation)
        };
        assert!(matches!(
            classify(1 << 8, Some(Ok(None))),
            terminal::Decision::Execution
        ));
        assert!(matches!(
            classify(0, Some(Ok(None))),
            terminal::Decision::Protocol
        ));
        assert!(matches!(
            classify(1 << 8, None),
            terminal::Decision::Process
        ));
        writeln!(io::stderr().lock(),
            "SPOT_COMPLETION_NEGATIVES request_sha256={} maximum={maximum} checked=request,unit,measurement,lower_bound,unproven,truncation,trailing,success_bytes,exit,unresolved",
            self.digest).expect("未留存完成正文拒绝反例");
    }

    pub(crate) fn reject_previous(&self, old: &Self) {
        let _stage = Stage::start("spot_mismatch");
        assert_ne!(old.digest, self.digest);
        // 两个摘要都已由各自原 Worker 对派发输入独立核对。交叉时只改变期望的请求身份。
        for (response, other) in [(old, self), (self, old)] {
            check(
                &response.wire,
                &response.digest,
                &expected("SPOT_SIMULATION_NOTIONAL"),
            )
            .unwrap();
            let fault =
                spot_frames::read_response(&mut response.wire.as_slice(), &other.digest, false)
                    .unwrap_err();
            assert_eq!(fault.kind(), ErrorKind::InvalidData);
        }
    }
}
