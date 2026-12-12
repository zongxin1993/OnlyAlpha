//! Framing for the authenticated local Research operator process.

use std::{
    collections::BTreeSet,
    ffi::OsString,
    fs,
    io::{self, BufRead, Read, Write},
    os::unix::fs::FileTypeExt,
    process::ExitCode,
    rc::Rc,
};

use onlyalpha::admission::AdmissionOperator;
use onlyalpha_json::{Value, encode_record, json, parse_record};
use tokio::{
    sync::mpsc,
    task::{JoinSet, LocalSet},
};

const FRAME_LIMIT: usize = 1024 * 1024;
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
    if !cfg!(target_os = "linux")
        || ["/proc/self/fd/0", "/proc/self/fd/1"]
            .into_iter()
            .any(|fd| !fs::metadata(fd).is_ok_and(|metadata| metadata.file_type().is_fifo()))
    {
        eprintln!("Research operator 需要 Linux 工件和继承的标准输入输出管道。");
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

struct Request {
    id: String,
    op: String,
    body: Value,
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
            Ok(_) => decode(frame),
            Err(_) => Err("无法读取 Research operator 请求。"),
        };
        let stop = result.is_err();
        if tx.blocking_send(result).is_err() || stop {
            return;
        }
    }
}

fn decode(mut frame: Vec<u8>) -> Result<Request, &'static str> {
    const INVALID: &str = "Research operator 请求帧无效。";
    if frame.pop() != Some(b'\n') || frame.len() > FRAME_LIMIT {
        return Err(INVALID);
    }
    let value = parse_record(&frame, FRAME_LIMIT).map_err(|_| INVALID)?;
    let id = value["request_id"].as_str().ok_or(INVALID)?;
    let op = value["op"].as_str().ok_or(INVALID)?;
    if value.as_object().is_none_or(|object| object.len() != 3)
        || value["body"].as_object().is_none()
        || !valid_token(id)
        || !valid_token(op)
    {
        return Err(INVALID);
    }
    Ok(Request {
        id: id.to_owned(),
        op: op.to_owned(),
        body: value["body"].clone(),
    })
}

fn valid_token(value: &str) -> bool {
    (1..=64).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

async fn handle_requests(
    operator: Rc<AdmissionOperator>,
    mut input: mpsc::Receiver<Result<Request, &'static str>>,
) -> Result<(), &'static str> {
    let mut pending = JoinSet::new();
    let mut active = BTreeSet::new();
    let mut accepting = true;
    let mut failure = None;
    let mut output = io::stdout().lock();
    while accepting || !pending.is_empty() {
        tokio::select! {
            biased;
            completed = pending.join_next(), if !pending.is_empty() => {
                match completed {
                    Some(Ok((id, response))) => {
                        active.remove(&id);
                        if write_response(&mut output, &response).is_err() {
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
            request = input.recv(), if accepting && pending.len() < ACTIVE_LIMIT => {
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
                        let operator = operator.clone();
                        pending.spawn_local(async move {
                            let response = match operator.dispatch(&request.op, &request.body).await {
                                Ok(value) => json!({"request_id":request.id,"result":value}),
                                Err(error) => json!({"request_id":request.id,"error":error}),
                            };
                            (request.id, response)
                        });
                    }
                }
            }
        }
    }
    operator
        .close()
        .await
        .map_err(|_| "无法确认 Research operator 已释放写会话。")?;
    failure.map_or(Ok(()), Err)
}

fn write_response(output: &mut impl Write, response: &Value) -> Result<(), ()> {
    let bytes = encode_record(response, FRAME_LIMIT).map_err(|_| ())?;
    output.write_all(&bytes).map_err(|_| ())?;
    output.write_all(b"\n").map_err(|_| ())?;
    output.flush().map_err(|_| ())
}
