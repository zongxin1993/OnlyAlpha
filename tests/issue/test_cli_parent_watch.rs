#[cfg(target_os = "linux")]
#[test]
fn compute_pipe_stops_when_parent_watch_is_lost() {
    use rustix::process::{
        Pid, PidfdFlags, Signal, WaitOptions, pidfd_open, pidfd_send_signal, waitpid,
    };
    use std::io::Write;
    use std::os::unix::process::ExitStatusExt;
    use std::sync::mpsc;
    use std::time::Duration;

    if controlled_child() {
        linux::verify_parent_and_pipes().unwrap();
        std::io::stdout().write_all(b"\nPIPES_VERIFIED\n").unwrap();
        std::thread::park();
        panic!("计算进程失去创建线程后仍在执行");
    }
    // Linux 将 PDEATHSIG 绑定到创建子进程的线程。移交原句柄后才允许创建线程退出，
    // 观察者始终持有输入写端，因此 EOF 不能替代父死信号。
    for paused in [false, true] {
        let (send, receive) = mpsc::sync_channel(0);
        let (leave, hold) = mpsc::sync_channel(0);
        let parent = std::thread::spawn(move || {
            let child = linux_child("compute_pipe_stops_when_parent_watch_is_lost")
                .spawn()
                .unwrap();
            send.send(child).unwrap();
            hold.recv().unwrap();
        });
        let mut child = receive.recv_timeout(Duration::from_secs(5)).unwrap();
        let pid = Pid::from_child(&child);
        let fd = pidfd_open(pid, PidfdFlags::empty()).unwrap();
        let input = child.stdin.take().unwrap();
        ready(&mut child);
        if paused {
            pidfd_send_signal(&fd, Signal::STOP).unwrap();
            let (observed, state) = waitpid(Some(pid), WaitOptions::UNTRACED).unwrap().unwrap();
            assert_eq!(observed, pid);
            assert_eq!(state.stopping_signal(), Some(Signal::STOP.as_raw()));
        }
        assert!(child.try_wait().unwrap().is_none());
        leave.send(()).unwrap();
        parent.join().unwrap();
        let (send, receive) = mpsc::sync_channel(1);
        let owner = std::thread::spawn(move || send.send(child.wait_with_output()).unwrap());
        let closed = receive
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();
        owner.join().unwrap();
        assert_eq!(closed.status.signal(), Some(Signal::KILL.as_raw()));
        assert!(closed.stdout.is_empty());
        drop(input);
    }
}
