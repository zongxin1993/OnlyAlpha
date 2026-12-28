//! 研究和现货共用的末帧监督。storage 子进程只接收受控样本，不签发 Run 或 Attempt。
//! 子进程的 stderr 专用于二进制帧，避免混入 libtest 的 stdout。父端独立重建 Runtime。
use super::{
    WAIT, frame,
    lifecycle::{Event, Purpose, Release, Supervisor},
    research_result, spot_terminal,
    terminal::{Decision, classify},
};
use crate::{Stage, report, sha256};
use onlyalpha_calculation::factor_expr::FactorExpr;
use onlyalpha_domain::time::OnlyTimestamp;
use onlyalpha_json::{Value, json};
use onlyalpha_runtime::{
    OnlyAlphaRuntime, ResearchPanel,
    research::time_series::{Completion, Sampling, Study},
};
use std::{
    collections::BTreeMap,
    env,
    io::{self, Read, Write},
    os::unix::process::CommandExt,
    process::{self, Child, Command, Stdio},
    time::Instant,
};
use tokio::{
    sync::{Semaphore, mpsc, oneshot},
    time::timeout,
};

const MINUTE: i64 = 60_000_000_000;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Case {
    Success,
    Rejection,
}

impl Case {
    fn name(self) -> &'static str {
        match self {
            Self::Success => "abnormal_exit_after_success",
            Self::Rejection => "wrong_exit_after_rejection",
        }
    }

    fn exits(self) -> &'static [i32] {
        match self {
            Self::Success => &[0, 2],
            Self::Rejection => &[1, 0, 2],
        }
    }
}

#[derive(Clone, Copy)]
enum Job {
    Research,
    Spot,
}

impl Job {
    const BOTH: [Self; 2] = [Self::Research, Self::Spot];

    fn name(self) -> &'static str {
        match self {
            Self::Research => "research",
            Self::Spot => "spot",
        }
    }

    fn child(self, code: i32) -> String {
        format!("{}-terminal-probe-{code}", self.name())
    }

    fn input(self, rejected: bool) -> Value {
        match self {
            Self::Research => panel_input(rejected),
            Self::Spot => spot_terminal::input(rejected),
        }
    }
}

// 比较管道中的完整响应，包括长度、元数据、拒绝字段和所有分块。
// 仍由各自的生产读取器完成分帧与 EOF 核验。
struct Wire<R> {
    reader: R,
    bytes: Vec<u8>,
    eof: bool,
}

impl<R: Read> Read for Wire<R> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let count = self.reader.read(bytes)?;
        if count == 0 && !bytes.is_empty() {
            self.eof = true;
        }
        self.bytes.try_reserve(count).map_err(io::Error::other)?;
        self.bytes.extend_from_slice(&bytes[..count]);
        Ok(count)
    }
}

// 仅中继这两个固定小样本的实收字节。原读取器必须识别原帧，并拒绝截断和多余字节。
fn check_relay(job: Job, digest: &str, original: &[u8], expected: Option<&[u8]>) -> io::Result<()> {
    let relay = |bytes: &[u8]| -> io::Result<io::Result<()>> {
        let (mut reader, mut writer) = io::pipe()?;
        std::thread::scope(|scope| {
            let sending = scope.spawn(move || writer.write_all(bytes));
            let parsed = match job {
                Job::Research => frame::read_frame(&mut reader, frame::OUTPUT, true).map(|_| ()),
                Job::Spot => super::spot_frames::read_response(&mut reader, digest, false)
                    .and_then(|header| match (header, expected) {
                        (Ok(header), Some(bytes)) => super::spot_frames::success_body(
                            &mut reader,
                            &header,
                            digest,
                            false,
                            &super::spot_frames::Members::Single(bytes.to_vec()),
                        ),
                        (Err(_), None) => Ok(()),
                        _ => Err(io::ErrorKind::InvalidData.into()),
                    }),
            };
            // 读取器拒绝后也要排空中继，核对写入成功，排除发送失败引起的假阳性。
            io::copy(&mut reader, &mut io::sink())?;
            sending.join().unwrap()?;
            Ok(parsed)
        })
    };
    relay(original)??;
    if matches!(job, Job::Spot) {
        // 使用同一个实际返回的完整成功帧或拒绝帧，单独更换请求身份和用途。
        let other = sha256(b"another spot attempt");
        assert_ne!(other, digest);
        for (id, validation) in [(&other[..], false), (digest, true)] {
            let mut input = original;
            assert_eq!(
                super::spot_frames::read_response(&mut input, id, validation)
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::InvalidData
            );
        }
    }
    assert_eq!(
        relay(&original[..original.len() - 1])?.unwrap_err().kind(),
        io::ErrorKind::UnexpectedEof
    );
    let mut extended = original.to_vec();
    extended.push(0);
    assert_eq!(
        relay(&extended)?.unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    extended.pop();
    extended.extend_from_slice(original);
    assert_eq!(
        relay(&extended)?.unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    Ok(())
}

// 固定模拟时钟和数列。反例使用不连续的分钟轴，保留合法的面板和研究计划，
// 由 Runtime 在组合二者时给出确定错误。这里没有业务授权，摘要只绑定本例输入。
pub(super) fn panel_input(gap: bool) -> Value {
    let prices = [
        "8", "8", "8", "16", "32", "16", "8", "32", "16", "8", "4", "8",
    ];
    let rows = prices
        .iter()
        .zip(1_i64..)
        .map(|(price, n)| {
            let minute = if gap && n >= 6 { n + 1 } else { n };
            json!([minute * MINUTE, price])
        })
        .collect::<Vec<_>>();
    let factor = FactorExpr::compile("Mean($close, 3)").unwrap();
    let snapshot = sha256(&frame::encode(&json!(rows), frame::INPUT).unwrap());
    json!({
        "instrument":"PROBE.ONLYALPHA","rows":rows,"warmup":2,"snapshot":snapshot,
        "expression":factor.source(),"revision":sha256(factor.canonical().as_bytes()),
        "graph":factor.fingerprint(),"observations_start_ns":3*MINUTE,
        "observations_end_ns":13*MINUTE,"forecast_bars":1,
        "sampling":{"expected_block_length":5,"replicates":4096,"confidence_bps":9500,"seed":"0d".repeat(32)},
        "study":study().to_record()
    })
}

fn study() -> Study {
    Study::new(
        3 * MINUTE,
        13 * MINUTE,
        MINUTE,
        1,
        Sampling {
            expected_block_length: 5,
            replicates: 4096,
            confidence_bps: 9500,
            seed: [0x0d; 32],
        },
    )
    .unwrap()
}

pub(super) fn compute(input: &Value) -> Result<Completion, onlyalpha_runtime::Error> {
    assert!(input == &panel_input(false) || input == &panel_input(true));
    let study = study();
    let expression = FactorExpr::compile(input["expression"].as_str().unwrap()).unwrap();
    let mut times = Vec::new();
    let mut prices = Vec::new();
    for row in input["rows"].as_array().unwrap() {
        times.push(OnlyTimestamp::from_unix_nanos(
            row[0].as_i64().unwrap().into(),
        ));
        prices.push(Some(row[1].as_str().unwrap().parse().unwrap()));
    }
    let panel = ResearchPanel::new(
        input["snapshot"].as_str().unwrap(),
        vec![(
            input["instrument"].as_str().unwrap().parse().unwrap(),
            times,
            BTreeMap::from([("close".into(), prices)]),
        )],
        input["warmup"].as_u64().unwrap() as usize,
    )
    .unwrap();
    OnlyAlphaRuntime::new().unwrap().run_time_series(
        &panel,
        &expression,
        input["revision"].as_str().unwrap(),
        &study,
    )
}

// 退出码只在末帧实际写完后生效，不能决定运行结果或改写响应。
fn child(job: Job, case: Case, code: i32) -> ! {
    let input = frame::read_frame(&mut io::stdin().lock(), frame::INPUT, true).unwrap();
    let rejected = case == Case::Rejection;
    assert_eq!(input, job.input(rejected));
    let digest = sha256(&frame::encode(&input, frame::INPUT).unwrap());
    let mut out = io::stderr().lock();
    match job {
        Job::Research => {
            let members = compute(&input).map(|completion| completion.into_members());
            assert_eq!(members.is_err(), rejected);
            if let Err(error) = &members {
                assert_eq!(error.0, "RESEARCH_TIME_SERIES_AXIS");
            }
            let written = frame::write_research_result(&mut out, &digest, members);
            if rejected {
                assert_eq!(written.unwrap_err().kind(), io::ErrorKind::InvalidData);
            } else {
                written.unwrap();
            }
        }
        Job::Spot => spot_terminal::write(&mut out, &digest, &input).unwrap(),
    }
    out.flush().unwrap();
    drop(out);
    process::exit(code)
}

pub(super) fn verify(input: &Value, digest: &str, reply: &Value) -> Option<Vec<u8>> {
    let verified = research_result::verify(digest, reply, || compute(input)).unwrap();
    match compute(input) {
        Ok(completion) => {
            completion.verify_members(&reply["members"]).unwrap();
            assert_eq!(reply["members"]["CALCULATION_VALUES"][2]["feature"], "8");
            assert_eq!(reply["members"]["CALCULATION_VALUES"][2]["target"], "1");
            let members = completion.into_members();
            assert_eq!(
                verified.unwrap(),
                frame::encode(&members, frame::OUTPUT).unwrap()
            );
            assert_eq!(reply, &frame::response(digest, members));
            Some(frame::encode(reply, frame::OUTPUT).unwrap())
        }
        Err(error) => {
            assert_eq!(error.0, "RESEARCH_TIME_SERIES_AXIS");
            assert!(verified.is_none());
            assert_eq!(reply, &frame::rejected(digest));
            assert!(reply.get("members").is_none());
            None
        }
    }
}

fn check_binding(input: &Value, digest: &str, reply: &Value) {
    let stale = sha256(b"another attempt");
    assert_ne!(stale, digest);
    let unexpected_replay =
        || -> Result<Completion, ()> { panic!("错配末帧进入独立复算") };
    assert!(research_result::verify(&stale, reply, unexpected_replay).is_err());
    let mut changed = reply.clone();
    changed["extra"] = json!(true);
    assert!(research_result::verify(digest, &changed, unexpected_replay).is_err());
    let mut changed = reply.clone();
    changed["end"] = json!(false);
    assert!(research_result::verify(digest, &changed, unexpected_replay).is_err());
    let mut changed = reply.clone();
    changed["protocol"] = json!("ONLYALPHA_SPOT_PIPE_V2");
    assert!(research_result::verify(digest, &changed, unexpected_replay).is_err());
    let mut changed = reply.clone();
    if reply.get("members").is_some() {
        changed["members"]["CALCULATION_VALUES"][2]["feature"] = json!("9");
        assert!(
            research_result::verify(digest, &frame::rejected(digest), || compute(input)).is_err()
        );
    } else {
        changed["error"] = json!("WORKER_PROCESS_LOST");
        let mixed = frame::response(digest, json!({}));
        assert!(research_result::verify(digest, &mixed, || compute(input)).is_err());
    }
    assert!(research_result::verify(digest, &changed, || compute(input)).is_err());
}

async fn exchange(job: Job, case: Case, code: i32, slots: &'static Semaphore) -> Vec<u8> {
    let started = Instant::now();
    let (events, mut rx) = mpsc::channel(5);
    let (_stop, stop) = oneshot::channel();
    let supervisor = Supervisor::<Option<Vec<u8>>, io::Error> {
        slot: 0,
        started,
        events,
        stop,
        purpose: Purpose::Execution,
        runtime_limit: super::lifecycle::LIMIT,
        reservations: slots,
    };
    let rejected = case == Case::Rejection;
    let input = job.input(rejected);
    let (observed, terminal) = oneshot::channel();
    let task = tokio::spawn(supervisor.start(
        started + WAIT,
        move |launch| {
            let mut command = Command::new(env::current_exe()?);
            match job {
                Job::Research => command.current_dir("/"),
                Job::Spot => command.current_dir(super::spot_vector::probe_directory()),
            };
            command
                .arg0(job.child(code))
                .env_clear()
                .arg("--exact")
                .arg(format!("supervision::{}", case.name()))
                .arg("--nocapture")
                .arg("--test-threads=1")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let mut response = None;
            let pid = launch.spawn(|| {
                let mut process = command.spawn()?;
                response = process.stderr.take();
                Ok(process)
            })?;
            Ok((pid, response.unwrap()))
        },
        move |(pid, response), mut pipes| {
            assert_eq!(pid, pipes.pid);
            let finish = pipes.gate.begin().expect("未取得私有收发许可");
            let body = frame::encode(&input, frame::INPUT)?;
            frame::write_frame(&mut pipes.input, &body)?;
            assert!(finish());
            drop(pipes.input);
            let mut wire = Wire {
                reader: response,
                bytes: Vec::new(),
                eof: false,
            };
            let digest = sha256(&body);
            let verified = match job {
                Job::Research => {
                    let reply = frame::read_frame(&mut wire, frame::OUTPUT, true)?;
                    let _verify = Stage::start("verify");
                    if code == case.exits()[0] {
                        check_binding(&input, &digest, &reply);
                    }
                    verify(&input, &digest, &reply)
                }
                Job::Spot => spot_terminal::read(&mut wire, &digest, rejected)?,
            };
            assert!(wire.eof, "末帧读取器未确认 EOF");
            assert_eq!(verified.is_none(), rejected);
            if code == case.exits()[0] {
                check_relay(job, &digest, &wire.bytes, verified.as_deref())?;
            }
            observed
                .send((wire.bytes, verified.as_deref().map(sha256)))
                .map_err(|_| io::ErrorKind::BrokenPipe)?;
            Ok(verified)
        },
        Child::try_wait,
    ));
    let mark = |event: &str| {
        report(format_args!(
            "offset {event} {}",
            started.elapsed().as_micros()
        ))
    };
    let Some(Event::Started(0, pid)) = rx.recv().await else {
        panic!("未观察到计算进程");
    };
    assert!(pid > 1);
    let child_event = |event: &str| {
        report(format_args!(
            "offset {event} {} 0 {pid}",
            started.elapsed().as_micros()
        ))
    };
    child_event("child_started");
    let Some(Event::Ready(0, permit)) = rx.recv().await else {
        panic!("未观察到输入许可请求");
    };
    assert!(permit.grant(started + WAIT));
    let Some(Event::Reaped(0, exit)) = rx.recv().await else {
        panic!("原进程未回收");
    };
    assert_eq!(exit.pid, pid);
    assert_eq!(exit.status.code(), Some(code));
    Stage::record("child_lifetime", exit.elapsed);
    child_event("reaped");
    let Some(Event::Released(0, release)) = rx.recv().await else {
        panic!("监督任务未汇合");
    };
    task.await.unwrap();
    assert!(rx.recv().await.is_none());
    assert!(release.matches(Some(pid), Some(&exit)));
    let Release::Joined {
        operation,
        reservation,
        ..
    } = release
    else {
        panic!("原进程退出证明缺失");
    };
    child_event("joined");
    let (original, candidate) = terminal.await.expect("缺少完整末帧、EOF 或独立复核");
    let digest = sha256(&original);
    assert!(matches!(&operation, Some(Ok(response)) if response.is_none() == rejected));
    // 原进程正常退出但缺少复核结果时，不能推断业务结论或进程失败。
    let missing = classify::<(), ()>(exit.status, None);
    if exit.status.success() {
        assert!(matches!(missing, Decision::Unverified));
    } else {
        assert!(matches!(missing, Decision::Process));
    }
    let outcome = classify(exit.status, operation);
    let observed = match (rejected, code, outcome) {
        (false, 0, Decision::Candidate(response)) => {
            assert_eq!(candidate, Some(sha256(&response)));
            "success"
        }
        (false, 2, Decision::Process) => "exit_after_success",
        (true, 1, Decision::Execution) => "rejected",
        (true, 0, Decision::Protocol) => "false_success",
        (true, 2, Decision::Process) => "exit_after_rejection",
        _ => panic!("退出码和末帧的联合判定错误"),
    };
    assert_eq!(slots.available_permits(), 1);
    drop(reservation);
    assert_eq!(slots.available_permits(), 2);
    writeln!(
        io::stderr().lock(),
        "{} 受控计算 PID={pid} 拒绝={rejected} 完整响应={digest} EOF 已核对 退出码={code}",
        job.name()
    )
    .unwrap();
    mark(&format!("{}_{observed}", job.name()));
    original
}

pub(super) async fn run(case: Case) {
    let mut args = env::args_os();
    let executable = args.next().unwrap();
    for job in Job::BOTH {
        let Some(&code) = case
            .exits()
            .iter()
            .find(|&&code| executable.to_str() == Some(job.child(code).as_str()))
        else {
            continue;
        };
        let name = format!("supervision::{}", case.name());
        assert!(
            args.eq(
                ["--exact", name.as_str(), "--nocapture", "--test-threads=1"]
                    .map(std::ffi::OsString::from)
            )
        );
        assert!(
            env::vars_os().all(|(name, _)| {
                cfg!(target_os = "macos") && name == "__CF_USER_TEXT_ENCODING"
            })
        );
        for fd in [
            rustix::fs::fstat(io::stdin()),
            rustix::fs::fstat(io::stderr()),
        ] {
            assert_eq!(
                rustix::fs::FileType::from_raw_mode(fd.unwrap().st_mode),
                rustix::fs::FileType::Fifo
            );
        }
        child(job, case, code);
    }
    #[cfg(not(feature = "worker-completion-diagnostic"))]
    if case == Case::Success {
        spot_terminal::check_lengths();
    }
    static SUCCESS: Semaphore = Semaphore::const_new(2);
    static REJECTION: Semaphore = Semaphore::const_new(2);
    let slots = match case {
        Case::Success => &SUCCESS,
        Case::Rejection => &REJECTION,
    };
    crate::scenario(case.name(), async {
        for job in Job::BOTH {
            let mut exits = case.exits().iter().copied();
            let one = |code| timeout(WAIT, exchange(job, case, code, slots));
            let control = one(exits.next().unwrap()).await.unwrap();
            for code in exits {
                assert!(
                    one(code).await.unwrap() == control,
                    "退出码改变了完整响应字节"
                );
            }
        }
    })
    .await;
}
