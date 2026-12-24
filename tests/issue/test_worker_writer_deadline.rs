#[tokio::test]
async fn expired_slots_and_late_receipts_stop_the_writer() {
    check_interrupted_cancellation().await;
    diagnostics::check_interrupted_claim().await;
    crate::wire::check_claim_trace();
    #[cfg(target_os = "linux")]
    {
        use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader, duplex};
        // 模拟跨轮续租后抵达发布屏障。单字节管道要求观察端在屏障前读帧，
        // 末尾换行仍在管道中，屏障就绪时不能丢掉已读的半帧。
        let (mut writer, reader) = duplex(1);
        let mut output = BufReader::new(reader.take(64 * 1024));
        let mut timings = crate::control::EventTimes::default();
        let hold = async move {
            writer
                .write_all(b"{\"event\":\"renewed\"}\n{\"event\":\"candidate_verified\"}\n")
                .await
                .unwrap();
        };
        let frames = tokio::time::timeout(
            Duration::from_secs(5),
            crate::attempt::observe_output(&mut output, &mut timings, hold),
        )
        .await
        .expect("等待发布屏障时未消费 Worker 控制帧");
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0]["event"], "renewed");
        assert_eq!(frames[1]["event"], "candidate_verified");
    }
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
