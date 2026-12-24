//! Framing for the authenticated local Research operator process.

use std::{
    collections::BTreeSet,
    ffi::OsString,
    io::{self, BufRead, Read},
    os::fd::AsFd,
    process::ExitCode,
    rc::Rc,
};

use onlyalpha::admission::{AdmissionError, AdmissionOperator, OperatorRequest as Request};
use onlyalpha_json::{Value, encode_record, json};
use tokio::{
    io::AsyncWriteExt,
    net::unix::pipe::Sender,
    sync::mpsc,
    task::{JoinSet, LocalSet},
};

const FRAME_LIMIT: usize = Request::FRAME_LIMIT;
const ACTIVE_LIMIT: usize = 8;

pub(super) fn run(mut args: impl Iterator<Item = OsString>) -> ExitCode {
    match (
        args.next().as_deref().and_then(|value| value.to_str()),
        args.next(),
    ) {
        (Some("--help"), None) => {
            println!("用法: OnlyAlpha research operator（使用部署授权的进程配置和专用管道）");
            return ExitCode::SUCCESS;
        }
        (Some("operator"), None) => {}
        _ => {
            eprintln!("OnlyAlpha Research 参数无效。使用 research --help 查看用法。");
            return ExitCode::from(2);
        }
    }
    fn is_pipe(fd: impl AsFd) -> bool {
        rustix::fs::fstat(fd).is_ok_and(|stat| {
            rustix::fs::FileType::from_raw_mode(stat.st_mode) == rustix::fs::FileType::Fifo
        })
    }
    if !cfg!(any(target_os = "macos", target_os = "linux"))
        || !is_pipe(io::stdin())
        || !is_pipe(io::stdout())
    {
        eprintln!("Research operator 需要受支持的本机平台和继承的标准输入输出管道。");
        return ExitCode::from(2);
    }
    match run_operator() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::from(1)
        }
    }
}

fn run_operator() -> Result<(), &'static str> {
    let operator =
        Rc::new(AdmissionOperator::from_env().map_err(|_| "Research operator 配置或授权无效。")?);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .thread_keep_alive(std::time::Duration::from_secs(125))
        .enable_all()
        .build()
        .map_err(|_| "无法启动 Research operator。")?;
    let (tx, rx) = mpsc::channel(ACTIVE_LIMIT);
    std::thread::Builder::new()
        .name("research-operator-input".to_owned())
        .spawn(move || read_requests(tx))
        .map_err(|_| "无法打开 Research operator 请求管道。")?;
    LocalSet::new().block_on(&runtime, handle_requests(operator, rx))
}

fn read_requests(tx: mpsc::Sender<Result<Request, &'static str>>) {
    let mut input = io::stdin().lock();
    loop {
        let mut frame = Vec::new();
        let result = match (&mut input)
            .take(FRAME_LIMIT as u64 + 1)
            .read_until(b'\n', &mut frame)
        {
            Ok(0) => return,
            Ok(_) => Request::decode(frame),
            Err(_) => Err("无法读取 Research operator 请求。"),
        };
        let stop = result.is_err();
        if tx.blocking_send(result).is_err() || stop {
            return;
        }
    }
}

async fn handle_requests(
    operator: Rc<AdmissionOperator>,
    mut input: mpsc::Receiver<Result<Request, &'static str>>,
) -> Result<(), &'static str> {
    let mut pending = JoinSet::new();
    let mut active = BTreeSet::new();
    let mut accepting = true;
    let mut failure = None;
    // Own a bounded reply queue independently of the current-thread operator.
    // Slow readers must not park child supervision or cancellation.
    let fd = io::stdout()
        .as_fd()
        .try_clone_to_owned()
        .map_err(|_| "无法复制响应管道。")?;
    let mut output = Sender::from_owned_fd(fd).map_err(|_| "无法打开响应管道。")?;
    // Classify requests before reserving reply space. A burst of busy
    // replies must not borrow the one preparation cancellation position.
    let (send, mut replies) = mpsc::channel::<Vec<u8>>(ACTIVE_LIMIT);
    let (cancel, mut cancellations) = mpsc::channel::<Vec<u8>>(1);
    let (reject, mut rejections) = mpsc::channel::<Vec<u8>>(ACTIVE_LIMIT);
    let writer = tokio::spawn(async move {
        loop {
            let frame = tokio::select! {
                Some(frame) = cancellations.recv() => frame,
                Some(frame) = replies.recv() => frame,
                Some(frame) = rejections.recv() => frame,
                else => break,
            };
            tokio::time::timeout(std::time::Duration::from_secs(5), output.write_all(&frame))
                .await
                .map_err(|_| ())?
                .map_err(|_| ())?;
        }
        Ok::<_, ()>(())
    });
    while accepting || !pending.is_empty() {
        tokio::select! {
            biased;
            _ = send.closed(), if accepting => {
                accepting = false;
                failure.get_or_insert("Research operator 响应管道已关闭。");
            }
            completed = pending.join_next(), if !pending.is_empty() => {
                match completed {
                    Some(Ok((id, permit, response))) => {
                        active.remove(&id);
                        if queue_response(permit, &response).is_err() {
                            accepting = false;
                            failure.get_or_insert("无法发送 Research operator 响应。");
                        }
                    }
                    _ => {
                        accepting = false;
                        failure.get_or_insert("Research operator 调用异常结束。");
                    }
                }
            }
            request = input.recv(), if accepting => {
                match request {
                    None => accepting = false,
                    Some(Err(error)) => {
                        accepting = false;
                        failure.get_or_insert(error);
                    }
                    Some(Ok(request)) => {
                        if !active.insert(request.id.clone()) {
                            accepting = false;
                            failure.get_or_insert("Research operator 请求标识与在途请求重复。");
                            continue;
                        }
                        let queue = if request.op == "cancel_backtest_preparation" {
                            &cancel
                        } else {
                            &send
                        };
                        let Ok(permit) = queue.clone().try_reserve_owned() else {
                            active.remove(&request.id);
                            let busy = json!({"request_id":request.id,
                                "error":{"code":"UNAVAILABLE","message":AdmissionError::Unavailable.to_string()}});
                            if reject.clone().try_reserve_owned().map_err(|_| ())
                                .and_then(|slot| queue_response(slot, &busy)).is_err() {
                                accepting = false;
                                failure.get_or_insert("无法发送 Research operator 拒绝答复。");
                            }
                            continue;
                        };
                        let operator = operator.clone();
                        pending.spawn_local(async move {
                            let response = match operator.dispatch(&request.op, &request.body).await {
                                Ok(value) => json!({"request_id":request.id,"result":value}),
                                Err(error) => json!({"request_id":request.id,"error":error}),
                            };
                            (request.id, permit, response)
                        });
                    }
                }
            }
        }
    }
    drop(send);
    drop(cancel);
    drop(reject);
    if operator.close().await.is_err() {
        failure.get_or_insert("无法确认 Research operator 已释放写会话或完成验证回收。");
    }
    if !matches!(writer.await, Ok(Ok(()))) {
        failure.get_or_insert("Research operator 响应交付未确认。");
    }
    failure.map_or(Ok(()), Err)
}

fn queue_response(permit: mpsc::OwnedPermit<Vec<u8>>, response: &Value) -> Result<(), ()> {
    let mut frame = encode_record(response, FRAME_LIMIT).map_err(|_| ())?;
    frame.push(b'\n');
    permit.send(frame);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn response_limit_counts_encoded_bytes_before_the_line_separator() {
        let (tx, mut rx) = mpsc::channel(1);
        // 双引号占两字节，字符串中的换行编码为两个字节，分隔符另计。
        let payload = "a".repeat(FRAME_LIMIT - 4);
        let slot = tx.clone().try_reserve_owned().unwrap();
        queue_response(slot, &json!(format!("{payload}\n"))).unwrap();
        let frame = rx.try_recv().unwrap();
        assert_eq!(frame.len(), FRAME_LIMIT + 1);
        assert!(frame.ends_with(b"\\n\"\n"));

        let slot = tx.clone().try_reserve_owned().unwrap();
        assert!(queue_response(slot, &json!(format!("{payload}\nx"))).is_err());
        assert_eq!(rx.try_recv(), Err(mpsc::error::TryRecvError::Empty));
    }
}
