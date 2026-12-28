//! 只验证生产私有生命周期。没有受理、认领、数据库写入或候选交接。
use crate::worker::history::{Failure, Stopped};
#[path = "../../../../src/worker/control/finish.rs"]
mod finish;
#[path = "../../../../src/worker/pipe/transfer_error.rs"]
mod transfer_error;
use super::lifecycle::{self, Event, Exit, Launch, Pipes, Purpose, Release, Supervisor};
use crate::{Stage, WAIT, report};
use std::{
    io::{self, Read, Write},
    os::{fd::OwnedFd, unix::process::ExitStatusExt},
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{
    sync::{Semaphore, mpsc, oneshot},
    task::JoinHandle,
};
use transfer_error::{TransferError, transport};

type Slots = &'static Semaphore;

struct Probe<E = io::Error> {
    slot: usize,
    started: Instant,
    events: mpsc::Receiver<Event<(), E>>,
    stop: Option<oneshot::Sender<()>>,
    cancelled: bool,
}

fn setup(slot: usize, reservations: Slots, purpose: Purpose) -> (Supervisor<(), io::Error>, Probe) {
    setup_probe(slot, reservations, purpose)
}

fn setup_probe<E>(
    slot: usize,
    reservations: Slots,
    purpose: Purpose,
) -> (Supervisor<(), E>, Probe<E>) {
    let (events, receiver) = mpsc::channel(5);
    let (sender, stop) = oneshot::channel();
    let started = Instant::now();
    (
        Supervisor {
            runtime_limit: lifecycle::LIMIT,
            slot,
            started,
            events,
            stop,
            purpose,
            reservations,
        },
        Probe {
            slot,
            started,
            events: receiver,
            stop: Some(sender),
            cancelled: false,
        },
    )
}

impl<E> Probe<E> {
    fn stop(&mut self) {
        assert!(
            lifecycle::confirm_cancel(&mut self.cancelled, &mut self.stop),
            "缺少停止端或接收端提前丢失"
        );
        assert!(self.cancelled && self.stop.is_none());
    }

    fn offset(&self, name: &str) {
        report(format_args!(
            "offset {name} {}",
            self.started.elapsed().as_micros()
        ));
    }

    fn child_event(&self, name: &str, pid: u32) {
        assert!(pid > 1);
        report(format_args!(
            "offset {name} {} {} {pid}",
            self.started.elapsed().as_micros(),
            self.slot
        ));
    }

    async fn next(&mut self) -> Event<(), E> {
        let event = self.events.recv().await.expect("监督通道提前关闭");
        let slot = match &event {
            Event::Started(slot, _)
            | Event::Ready(slot, _)
            | Event::Reaped(slot, _)
            | Event::Pending(slot)
            | Event::Released(slot, _) => *slot,
            Event::Unreaped(slot, pid) => panic!("槽 {slot} 的进程 {pid} 未确认回收"),
        };
        assert_eq!(slot, self.slot);
        event
    }

    async fn pending(&mut self) {
        assert!(matches!(self.next().await, Event::Pending(_)));
        self.offset("supervision_pending");
    }

    async fn started(&mut self) -> u32 {
        let Event::Started(_, pid) = self.next().await else {
            panic!("未报告创建")
        };
        assert_ne!(pid, 0);
        self.child_event("child_started", pid);
        pid
    }

    async fn dispatch(&mut self, purpose: Purpose) {
        if purpose == Purpose::Execution {
            let Event::Ready(_, permit) = self.next().await else {
                panic!("派发请求缺失")
            };
            assert!(permit.grant(Instant::now() + WAIT));
        }
    }

    async fn reaped(&mut self, pid: u32) -> Exit {
        let Event::Reaped(_, exit) = self.next().await else {
            panic!("回收前出现收尾或额外派发")
        };
        assert_eq!(pid, exit.pid);
        assert!(exit.elapsed <= self.started.elapsed());
        Stage::record("child_lifetime", exit.elapsed);
        self.child_event("reaped", pid);
        exit
    }

    fn retained(&mut self, slots: Slots) {
        assert_eq!(slots.available_permits(), 0);
        assert!(matches!(
            self.events.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
    }
}

impl Probe {
    async fn joined(&mut self, task: JoinHandle<()>, exit: Exit, slots: Slots, accepted: bool) {
        let Event::Released(_, proof) = self.next().await else {
            panic!("监督任务未汇合")
        };
        task.await.unwrap();
        assert!(proof.matches(Some(exit.pid), Some(&exit)));
        assert!(!proof.joined_on_cancel(false));
        let joined = proof.joined_on_cancel(self.cancelled);
        assert_eq!(joined, accepted && self.cancelled);
        if joined {
            assert_eq!(finish::decide(joined, Ok(())), Ok(Err(Stopped::Cancelled)));
        }
        assert!(!proof.matches(None, None));
        assert!(!proof.matches(Some(exit.pid), None));
        assert!(!proof.matches(Some(0), Some(&exit)));
        let mut changed = exit.clone();
        changed.elapsed += Duration::from_nanos(1);
        assert!(!proof.matches(Some(exit.pid), Some(&changed)));
        let mut changed = exit.clone();
        changed.status = std::process::ExitStatus::from_raw(2 << 8);
        assert!(!proof.matches(Some(exit.pid), Some(&changed)));
        let Release::Joined {
            operation,
            reservation,
            ..
        } = proof
        else {
            panic!("缺原进程退出证明")
        };
        if accepted {
            assert!(matches!(operation, Some(Ok(()))));
        } else {
            assert!(operation.is_none(), "异常监督仍允许交接");
        }
        let available = slots.available_permits();
        assert!(available < 2);
        drop(reservation);
        assert_eq!(slots.available_permits(), available + 1);
        assert!(self.events.recv().await.is_none());
        self.child_event("joined", exit.pid);
    }
}

fn command() -> Command {
    let mut child = Command::new("/bin/cat");
    child
        .env_clear()
        .current_dir("/")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    child
}

fn launch(launch: Launch<'_>) -> io::Result<u32> {
    launch.spawn(|| command().spawn())
}

// 创建前复制同一管道的写端。监督任务即使先关输入，子进程也不会提前读到 EOF。
fn launch_with_held_input(owner: Launch<'_>) -> io::Result<(u32, io::PipeWriter)> {
    let (reader, writer) = io::pipe()?;
    let held = writer.try_clone()?;
    let pid = owner.spawn(move || {
        let mut child = command().stdin(reader).spawn()?;
        child.stdin = Some(OwnedFd::from(writer).into());
        Ok(child)
    })?;
    Ok((pid, held))
}

fn echo(pid: u32, pipes: Pipes<(), io::Error>) -> io::Result<()> {
    echo_until_eof(pid, pipes, || {})
}

fn echo_until_eof(
    pid: u32,
    mut pipes: Pipes<(), io::Error>,
    before_eof: impl FnOnce(),
) -> io::Result<()> {
    assert_eq!(pid, pipes.pid);
    let finish = pipes.gate.begin().expect("正常输入被拒绝");
    let _stage = Stage::start("verify");
    pipes.input.write_all(&pid.to_be_bytes())?;
    assert!(finish());
    drop(pipes.input);
    let mut result = [0; 4];
    pipes.output.read_exact(&mut result)?;
    assert_eq!(result, pid.to_be_bytes());
    before_eof();
    assert_eq!(pipes.output.read(&mut [0])?, 0);
    Ok(())
}

/// 故障出现前已在执行的另一槽。检查它可独立收尾，不具备续租或启动业务作业的权限。
struct OtherSlot {
    probe: Probe,
    task: JoinHandle<()>,
    resume: oneshot::Sender<()>,
    pid: u32,
    purpose: Purpose,
    slots: Slots,
    #[cfg(target_os = "macos")]
    window: Option<ShortWindow>,
}

impl OtherSlot {
    async fn start(slots: Slots, purpose: Purpose) -> Self {
        assert_eq!(slots.available_permits(), 2);
        let (supervisor, mut probe) = setup(1, slots, purpose);
        let (resume, gate) = oneshot::channel();
        let task = tokio::spawn(supervisor.start(
            Instant::now() + WAIT,
            launch,
            move |pid, pipes| {
                gate.blocking_recv().unwrap();
                echo(pid, pipes)
            },
            Child::try_wait,
        ));
        let pid = probe.started().await;
        assert_eq!(slots.available_permits(), 1);
        Self {
            probe,
            task,
            resume,
            pid,
            purpose,
            slots,
            #[cfg(target_os = "macos")]
            window: None,
        }
    }

    async fn finish(mut self) {
        assert_eq!(self.slots.available_permits(), 0);
        self.resume.send(()).unwrap();
        self.probe.dispatch(self.purpose).await;
        let exit = self.probe.reaped(self.pid).await;
        assert!(exit.status.success());
        self.probe.joined(self.task, exit, self.slots, true).await;
        assert_eq!(self.slots.available_permits(), 1);
    }
}

fn compute_command() -> Command {
    use std::os::unix::process::CommandExt;
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_OnlyAlpha"));
    cmd.arg0("onlyalpha-research-compute")
        .env_clear()
        .current_dir("/")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    cmd
}

#[cfg(target_os = "macos")]
struct ShortWindow {
    digest: String,
    reply: onlyalpha_json::Value,
}

// 不把空握手视为部署证明。只对无凭据短窗发送测试请求，独立复演完整结果。
#[cfg(target_os = "macos")]
fn short_window(
    pid: u32,
    mut pipes: Pipes<(), io::Error>,
    previous: Option<ShortWindow>,
    observed: oneshot::Sender<ShortWindow>,
) -> io::Result<()> {
    use super::{frame, research_result, research_terminal};
    use onlyalpha_json::json;
    assert_eq!(pid, pipes.pid);
    assert_eq!(
        frame::read_frame(&mut pipes.output, 8, false)?,
        onlyalpha_json::Value::Null
    );
    let finish = pipes.gate.begin().expect("短窗派发未获准");
    let _stage = Stage::start("verify");
    let input = research_terminal::panel_input(false);
    let (attempt, worker, number) = if previous.is_none() {
        (
            "b1010000-0000-4000-8000-000000000002",
            "b1010000-0000-4000-8000-000000000003",
            1,
        )
    } else {
        (
            "b1010000-0000-4000-8000-000000000004",
            "b1010000-0000-4000-8000-000000000005",
            2,
        )
    };
    let request = json!({
        "protocol":frame::VERSION,
        "scope":{
            "run":"b1010000-0000-4000-8000-000000000001",
            "attempt":attempt,"worker":worker,"number":number,
            "generation":"ab".repeat(32),"binding":"fe".repeat(32)
        },
        "input":input.clone()
    });
    let body = frame::encode(&request, frame::INPUT)?;
    frame::write_frame(&mut pipes.input, &body)?;
    assert!(finish());
    drop(pipes.input);
    let reply = frame::read_frame(&mut pipes.output, frame::OUTPUT, true)?;
    let digest = crate::sha256(&body);
    assert!(research_terminal::verify(&input, &digest, &reply).is_some());
    if let Some(old) = previous {
        assert_ne!(old.digest, digest);
        assert_eq!(old.reply["members"], reply["members"]);
        for (id, stale) in [(&digest, &old.reply), (&old.digest, &reply)] {
            assert!(
                research_result::verify(id, stale, || research_terminal::compute(&input)).is_err()
            );
        }
        // 逐一改变执行身份，确保单字段差异也能隔离相同的研究结果。
        for (field, changed) in [
            ("attempt", json!("b1010000-0000-4000-8000-000000000002")),
            ("worker", json!("b1010000-0000-4000-8000-000000000003")),
            ("number", json!(1)),
            ("run", json!("b1010000-0000-4000-8000-000000000006")),
            ("generation", json!("cd".repeat(32))),
            ("binding", json!("ef".repeat(32))),
        ] {
            let mut other = request.clone();
            other["scope"][field] = changed;
            let wrong = crate::sha256(&frame::encode(&other, frame::INPUT)?);
            assert_ne!(digest, wrong);
            assert!(
                research_result::verify(&wrong, &reply, || research_terminal::compute(&input))
                    .is_err()
            );
        }
        writeln!(
            io::stderr().lock(),
            "研究短窗原请求={} 新请求={digest} 成员一致，交叉末帧均拒绝",
            old.digest
        )?;
    }
    observed
        .send(ShortWindow { digest, reply })
        .map_err(|_| io::ErrorKind::BrokenPipe.into())
}

// 只核对生产监督者交还原槽的时机。这里没有 Worker 认领、续租或业务回执。
async fn successful_launch_beside(other: &mut OtherSlot) {
    let slots = other.slots;
    assert_eq!(slots.available_permits(), 1);
    let (supervisor, mut probe) = setup(0, slots, other.purpose);
    let deadline = Instant::now() + WAIT;
    #[cfg(target_os = "macos")]
    let (observed, result) = oneshot::channel();
    #[cfg(target_os = "macos")]
    let task = if other.purpose == Purpose::Execution {
        let previous = other.window.take();
        tokio::spawn(supervisor.start(
            deadline,
            |launch| launch.spawn_compute(&mut compute_command()),
            move |pid, pipes| short_window(pid, pipes, previous, observed),
            Child::try_wait,
        ))
    } else {
        tokio::spawn(supervisor.start(deadline, launch, echo, Child::try_wait))
    };
    #[cfg(not(target_os = "macos"))]
    let task = tokio::spawn(supervisor.start(deadline, launch, echo, Child::try_wait));
    let pid = probe.started().await;
    assert_ne!(pid, other.pid);
    assert_eq!(slots.available_permits(), 0);
    probe.dispatch(other.purpose).await;
    let exit = probe.reaped(pid).await;
    assert!(exit.status.success());
    probe.joined(task, exit, slots, true).await;
    #[cfg(target_os = "macos")]
    if other.purpose == Purpose::Execution {
        other.window = Some(result.await.expect("缺少已复核的短窗末帧"));
    }
    assert_eq!(slots.available_permits(), 1);
    assert!(!other.task.is_finished());
}

async fn confirmed_failure(slots: Slots, purpose: Purpose) {
    assert_eq!(slots.available_permits(), 1);
    let (supervisor, mut probe) = setup(0, slots, purpose);
    let task = tokio::spawn(supervisor.start(
        Instant::now() + WAIT,
        move |launch| {
            assert_eq!(slots.available_permits(), 0);
            #[cfg(target_os = "macos")]
            return launch.spawn_compute(compute_command().current_dir("/dev/null"));
            #[cfg(not(target_os = "macos"))]
            launch.spawn(|| {
                compute_command()
                    .current_dir("/dev/null")
                    .stderr(Stdio::null())
                    .spawn()
            })
        },
        echo,
        Child::try_wait,
    ));
    let Event::Released(_, proof) = probe.next().await else {
        panic!("确定未创建被判为未决")
    };
    task.await.unwrap();
    assert!(proof.matches(None, None));
    assert!(!proof.matches(Some(1), None));
    let Release::NotCreated {
        reason: Some(error),
        spawn: Some(spawn),
    } = proof
    else {
        panic!("缺启动错误原件")
    };
    assert_eq!(error.kind(), io::ErrorKind::NotADirectory);
    assert_eq!(
        error.raw_os_error(),
        Some(rustix::io::Errno::NOTDIR.raw_os_error())
    );
    assert_eq!(spawn.raw_os_error, error.raw_os_error());
    assert_eq!(spawn.kind, error.kind());
    assert!(probe.events.recv().await.is_none());
    assert_eq!(slots.available_permits(), 1);
    probe.offset("not_created");
}

async fn interrupted_before_create(slots: Slots, purpose: Purpose) {
    let (supervisor, mut probe) = setup(0, slots, purpose);
    let (entered, waiting) = oneshot::channel();
    let (resume, gate) = oneshot::channel();
    let mut task = std::pin::pin!(supervisor.start(
        Instant::now() + WAIT,
        move |launch| {
            entered.send(()).unwrap();
            gate.blocking_recv().unwrap();
            launch.spawn(|| panic!("停止后仍调用了创建操作"))
        },
        echo,
        Child::try_wait,
    ));
    tokio::select! {
        _=&mut task => panic!("启动屏障前监督已退出"),
        ready=waiting => ready.unwrap(),
    }
    probe.stop();
    // 先让原监督者处理停止，再允许阻塞线程进入 Launch::spawn。
    tokio::select! {
        biased;
        _=&mut task => panic!("阻塞线程未汇合就释放"),
        _=std::future::ready(()) => {},
    }
    resume.send(()).unwrap();
    task.await;
    let Event::Released(
        _,
        Release::NotCreated {
            reason: Some(error),
            spawn: None,
        },
    ) = probe.next().await
    else {
        panic!("停止被错误归为系统创建失败")
    };
    assert_eq!(error.kind(), io::ErrorKind::Interrupted);
    assert_eq!(error.raw_os_error(), None);
    assert!(probe.events.recv().await.is_none());
    assert_eq!(slots.available_permits(), 2);
}

pub(super) async fn launch_task_lost_before_spawn(slots: Slots, purpose: Purpose) {
    interrupted_before_create(slots, purpose).await;
    let mut other = OtherSlot::start(slots, purpose).await;
    successful_launch_beside(&mut other).await;
    confirmed_failure(slots, purpose).await;
    successful_launch_beside(&mut other).await;
    let (supervisor, mut probe) = setup(0, slots, purpose);
    let (trigger, entered) = oneshot::channel();
    // 直接持有监督 Future。只在测试隔离作用域结束时销毁，绝不把销毁当作回收或释放证据。
    let mut supervision = std::pin::pin!(supervisor.start(
        Instant::now() + WAIT,
        move |_| {
            trigger.send(()).unwrap();
            panic!("创建前阻塞任务异常")
        },
        echo,
        Child::try_wait,
    ));
    tokio::select! {
        _=&mut supervision => panic!("任务异常提前结束监督"),
        _=probe.pending() => {}
    }
    entered.await.unwrap();
    probe.offset("launch_lost");
    probe.retained(slots);
    probe.stop();
    tokio::select! {
        biased;
        _=&mut supervision => panic!("停止通知被当作未创建证明"),
        _=probe.events.recv() => panic!("未决后出现伪收尾"),
        _=other.finish() => {}
    }
    assert!(matches!(
        probe.events.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
    assert_eq!(slots.available_permits(), 1);
}

pub(super) async fn launch_task_lost_after_handoff(slots: Slots, purpose: Purpose) {
    let other = OtherSlot::start(slots, purpose).await;
    let (supervisor, mut probe) = setup(0, slots, purpose);
    let (trigger, handoff) = oneshot::channel();
    let task = tokio::spawn(supervisor.start(
        Instant::now() + WAIT,
        move |owner| {
            let (pid, input) = launch_with_held_input(owner).unwrap();
            trigger.send((pid, input)).unwrap();
            panic!("提交原句柄后阻塞任务异常")
        },
        echo,
        Child::try_wait,
    ));
    let (pid, _held_input) = handoff.await.unwrap();
    probe.pending().await;
    probe.offset("launch_lost");
    assert_eq!(probe.started().await, pid);
    other.finish().await;
    let exit = probe.reaped(pid).await;
    assert_eq!(exit.status.signal(), Some(9));
    probe.joined(task, exit, slots, false).await;
    assert_eq!(slots.available_permits(), 2);
}

pub(super) async fn late_child_gets_no_input(slots: Slots, purpose: Purpose) {
    let other = OtherSlot::start(slots, purpose).await;
    let (supervisor, mut probe) = setup(0, slots, purpose);
    let (trigger, entered) = oneshot::channel();
    let (resume, unblock) = oneshot::channel();
    let (reader, input) = oneshot::channel();
    let calls = Arc::new(AtomicUsize::new(0));
    let invoked = calls.clone();
    let deadline = Instant::now() + Duration::from_secs(1);
    let task = tokio::spawn(supervisor.start(
        deadline,
        move |owner| {
            let (stdin, writer) = io::pipe()?;
            let original_input = stdin.try_clone()?;
            let (reader_end, stdout) = io::pipe()?;
            // 保留输出读端直至回收，不让写端因 SIGPIPE 抢先退出。
            let held_output = reader_end.try_clone()?;
            let pid = owner.spawn(move || {
                trigger.send(Instant::now()).unwrap();
                unblock.blocking_recv().unwrap();
                // 持续写到有界输出管道，不读 stdin。原输入上的任何字节均可由独立读端查到。
                let mut child = command()
                    .arg("/dev/zero")
                    .stdin(stdin)
                    .stdout(stdout)
                    .spawn()?;
                child.stdin = Some(OwnedFd::from(writer).into());
                child.stdout = Some(OwnedFd::from(reader_end).into());
                Ok(child)
            })?;
            reader.send((pid, original_input, held_output)).unwrap();
            Ok(pid)
        },
        move |_, mut pipes| {
            invoked.fetch_add(1, Ordering::SeqCst);
            pipes.input.write_all(b"late")
        },
        Child::try_wait,
    ));
    assert!(entered.await.unwrap() < deadline);
    probe.pending().await;
    assert!(Instant::now() >= deadline + lifecycle::REAP_WINDOW);
    probe.retained(slots);
    other.finish().await;
    resume.send(()).unwrap();
    let (pid, mut original_input, _held_output) = input.await.unwrap();
    assert_eq!(probe.started().await, pid);
    probe.offset("late_child");
    let exit = probe.reaped(pid).await;
    assert_eq!(exit.status.signal(), Some(9));
    probe.joined(task, exit, slots, false).await;
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(original_input.read(&mut [0]).unwrap(), 0);
    assert_eq!(slots.available_permits(), 2);
}

pub(super) async fn wait_error_retains_child(slots: Slots, purpose: Purpose) {
    let other = OtherSlot::start(slots, purpose).await;
    let (supervisor, mut probe) = setup(0, slots, purpose);
    let (held, input) = oneshot::channel();
    let (failure, first) = oneshot::channel();
    let mut failure = Some(failure);
    let mut original = None;
    let task = tokio::spawn(supervisor.start(
        Instant::now() + WAIT,
        move |owner| {
            let (pid, input) = launch_with_held_input(owner)?;
            held.send(input).unwrap();
            Ok(pid)
        },
        |_, mut pipes| {
            assert_eq!(pipes.output.read(&mut [0])?, 0);
            Ok(())
        },
        move |child| {
            if let Some(failure) = failure.take() {
                assert!(child.try_wait()?.is_none());
                original = Some(child.id());
                failure.send(child.id()).unwrap();
                return Err(io::ErrorKind::Interrupted.into());
            }
            assert_eq!(Some(child.id()), original);
            child.try_wait()
        },
    ));
    let _held_input = input.await.unwrap();
    let pid = probe.started().await;
    assert_eq!(first.await.unwrap(), pid);
    probe.offset("wait_error");
    other.finish().await;
    let exit = probe.reaped(pid).await;
    assert_eq!(exit.status.signal(), Some(9));
    probe.joined(task, exit, slots, false).await;
    assert_eq!(slots.available_permits(), 2);
}

fn launch_with_output(
    owner: Launch<'_>,
    reader: io::PipeReader,
    writer: io::PipeWriter,
) -> io::Result<u32> {
    owner.spawn(move || {
        let mut child = command().stdout(writer).spawn()?;
        child.stdout = Some(OwnedFd::from(reader).into());
        Ok(child)
    })
}

pub(super) async fn exit_waits_for_verifier(slots: Slots, purpose: Purpose) {
    let other = OtherSlot::start(slots, purpose).await;
    let (supervisor, mut probe) = setup(0, slots, purpose);
    let (trigger, blocked) = oneshot::channel();
    let (resume, unblock) = oneshot::channel();
    let (finished, joined) = oneshot::channel();
    let (reader, writer) = io::pipe().unwrap();
    let held = writer.try_clone().unwrap();
    let (ready, at_eof) = oneshot::channel();
    let task = tokio::spawn(supervisor.start(
        Instant::now() + WAIT,
        move |owner| launch_with_output(owner, reader, writer),
        move |pid, pipes| {
            echo_until_eof(pid, pipes, || ready.send(pid).unwrap())?;
            trigger.send(pid).unwrap();
            unblock.blocking_recv().unwrap();
            finished.send(pid).unwrap();
            Ok(())
        },
        Child::try_wait,
    ));
    let pid = probe.started().await;
    probe.dispatch(purpose).await;
    assert_eq!(at_eof.await.unwrap(), pid);
    let exit = probe.reaped(pid).await;
    assert!(exit.status.success());
    // 原进程已经回收，但同一输出管道的写端尚未全部关闭，验证不能汇合。
    probe.retained(slots);
    assert!(!task.is_finished());
    let mut blocked = blocked;
    assert!(matches!(
        blocked.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ));
    drop(held);
    assert_eq!(blocked.await.unwrap(), pid);
    probe.offset("verifier_blocked");
    probe.retained(slots);
    let stopping = Instant::now();
    probe.stop();
    probe.pending().await;
    assert!(stopping.elapsed() >= lifecycle::REAP_WINDOW);
    probe.retained(slots);
    assert!(!task.is_finished());
    other.finish().await;
    resume.send(()).unwrap();
    assert_eq!(joined.await.unwrap(), pid);
    probe.joined(task, exit, slots, false).await;
    assert_eq!(slots.available_permits(), 2);

    // 同样先证实原进程退出 0，再分别触发复核异常和持权取消。
    join_after_reap(slots, purpose, false).await;
    join_after_reap(slots, purpose, true).await;
    for case in [
        AfterExit::Trailing,
        AfterExit::Closed,
        AfterExit::Unverified,
    ] {
        verify_after_exit(slots, purpose, case).await;
    }
}

async fn join_after_reap(slots: Slots, purpose: Purpose, cancel: bool) {
    let other = if cancel {
        Some(OtherSlot::start(slots, purpose).await)
    } else {
        None
    };
    let (supervisor, mut probe) = setup(0, slots, purpose);
    let (ready, at_barrier) = oneshot::channel();
    let (resume, unblock) = oneshot::channel();
    let task = tokio::spawn(supervisor.start(
        Instant::now() + WAIT,
        launch,
        move |pid, pipes| {
            echo(pid, pipes)?;
            ready.send(pid).unwrap();
            unblock.blocking_recv().unwrap();
            assert!(cancel, "原进程已正常回收，父端复核任务异常退出");
            Ok(())
        },
        Child::try_wait,
    ));
    let pid = probe.started().await;
    probe.dispatch(purpose).await;
    assert_eq!(at_barrier.await.unwrap(), pid);
    let exit = probe.reaped(pid).await;
    assert!(exit.status.success());
    if let Some(other) = other {
        probe.retained(slots);
        probe.offset("stop_after_reap");
        let stopping = Instant::now();
        probe.stop();
        other.finish().await;
        resume.send(()).unwrap();
        probe
            .joined(task, exit, slots, purpose == Purpose::Execution)
            .await;
        assert!(stopping.elapsed() < lifecycle::REAP_WINDOW);
    } else {
        assert_eq!(slots.available_permits(), 1);
        resume.send(()).unwrap();
        probe.pending().await;
        probe.joined(task, exit, slots, false).await;
    }
    assert_eq!(slots.available_permits(), 2);
}

#[derive(Clone, Copy)]
enum AfterExit {
    Trailing,
    Closed,
    Unverified,
}

async fn verify_after_exit(slots: Slots, purpose: Purpose, case: AfterExit) {
    use super::frame;
    let other = OtherSlot::start(slots, purpose).await;
    let (supervisor, mut probe) = setup_probe::<TransferError>(0, slots, purpose);
    let (reader, writer) = io::pipe().unwrap();
    let mut held = writer.try_clone().unwrap();
    let (ready, at_frame) = oneshot::channel();
    let task = tokio::spawn(supervisor.start(
        Instant::now() + WAIT,
        move |owner| launch_with_output(owner, reader, writer).map_err(transport),
        move |pid, mut pipes| {
            let finish = pipes.gate.begin().unwrap();
            let _stage = Stage::start("verify");
            frame::write_frame(&mut pipes.input, b"{}").unwrap();
            assert!(finish());
            drop(pipes.input);
            ready.send(pid).unwrap();
            frame::read_frame(&mut pipes.output, frame::OUTPUT, true).map_err(transport)?;
            if matches!(case, AfterExit::Unverified) {
                return Err(transport(io::ErrorKind::OutOfMemory.into()));
            }
            Ok(())
        },
        Child::try_wait,
    ));
    let pid = probe.started().await;
    probe.dispatch(purpose).await;
    assert_eq!(at_frame.await.unwrap(), pid);
    let exit = probe.reaped(pid).await;
    assert!(exit.status.success());
    probe.retained(slots);
    let stopping = Instant::now();
    match case {
        AfterExit::Closed => {
            probe.offset("close_after_reap");
            drop(probe.stop.take().unwrap());
        }
        AfterExit::Trailing | AfterExit::Unverified => {
            probe.offset(if matches!(case, AfterExit::Trailing) {
                "trailing_after_reap"
            } else {
                "unverified_after_reap"
            });
            probe.stop();
        }
    }
    other.finish().await;
    if matches!(case, AfterExit::Trailing) {
        // 读端发现首个尾随字节即可关闭。先编码，再将完整小帧一次写入管道。
        let mut trailing = Vec::new();
        frame::write_frame(&mut trailing, b"{}").unwrap();
        assert_eq!(held.write(&trailing).unwrap(), trailing.len());
    }
    drop(held);
    let Event::Released(_, proof) = probe.next().await else {
        panic!("正常汇合未释放")
    };
    task.await.unwrap();
    assert!(stopping.elapsed() < lifecycle::REAP_WINDOW);
    assert!(proof.matches(Some(pid), Some(&exit)));
    assert!(!proof.joined_on_cancel(false));
    let joined = proof.joined_on_cancel(probe.cancelled);
    assert_eq!(
        joined,
        purpose == Purpose::Execution && !matches!(case, AfterExit::Closed)
    );
    let Release::Joined {
        operation,
        reservation,
        ..
    } = proof
    else {
        panic!("未回收")
    };
    match (purpose, case) {
        (Purpose::Execution, AfterExit::Trailing) => {
            assert!(matches!(
                operation,
                Some(Err(TransferError::Confirmed(Failure::Protocol)))
            ));
            assert_eq!(
                finish::decide(joined, operation.unwrap()),
                Ok(Err(Stopped::Cancelled))
            );
        }
        (Purpose::Execution, AfterExit::Unverified) => {
            assert!(matches!(
                &operation,
                Some(Err(TransferError::Unverified(reason))) if reason == "FRAME_ALLOCATION"
            ));
            assert_eq!(
                finish::decide(joined, operation.unwrap()),
                Err("FRAME_ALLOCATION".into())
            );
        }
        _ => assert!(operation.is_none()),
    }
    assert_eq!(slots.available_permits(), 1);
    drop(reservation);
    assert_eq!(slots.available_permits(), 2);
    assert!(probe.events.recv().await.is_none());
    probe.child_event("joined", pid);
}
