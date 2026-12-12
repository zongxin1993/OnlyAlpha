use std::{
    io,
    net::{IpAddr, Ipv4Addr},
    ops::Range,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use onlyalpha_json::{Value, json};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::oneshot,
    task::{JoinHandle, JoinSet},
    time::timeout,
};
use tokio_postgres::{Config, config::Host};

use super::{
    NODE_DSN, WAIT,
    admission_recovery::{read_frame, write_frame},
    confirmation_commit_reply::relay_dsn,
    isolated_config, required,
    research_novelty::ResearchFixture,
    research_operator::Operator,
    unique_command,
};

pub(super) async fn rejects_mismatched_outcome() {
    let fixture = ResearchFixture::new().await;
    let mut writer = fixture.operator();
    let request = fixture.prepare(&mut writer).await;
    assert_eq!(
        writer
            .call("issue_research_novelty", &request)
            .await
            .unwrap()["outcome"],
        "ADMIT"
    );
    let original = writer
        .call("admit_research", &request)
        .await
        .expect("正式原命令受理失败");
    writer.close().await;

    let actual_run = original["run_id"].as_str().unwrap().to_owned();
    let wrong_run = unique_command();
    assert_ne!(wrong_run.as_str(), actual_run);
    let (mut observer, proxy) = through_corrupt_read(
        &fixture,
        CorruptRead::Outcome {
            command_fingerprint: original["command_fingerprint"].as_str().unwrap().to_owned(),
            run: actual_run,
            replacement: wrong_run.as_str().to_owned(),
        },
    )
    .await;
    let lookup = json!({"kind":"RESEARCH","command_id":request["command_id"]});
    let rejected = observer.call("observe_run", &lookup).await;
    observer.close().await;
    let event = proxy.first_close().await;
    assert_eq!(
        event.substitutions, 1,
        "必须恰好替换实际原回执的一个 outcome_id 值"
    );
    assert_eq!(
        rejected.expect_err("Backend 接受了指向其他 Run 的回执")["code"],
        "CORRUPT"
    );

    assert_original_receipt(&fixture, &lookup, &original).await;
    rejects_corrupt_binding(&fixture, &request, &lookup, &original).await;
}

async fn rejects_corrupt_binding(
    fixture: &ResearchFixture,
    request: &Value,
    lookup: &Value,
    original: &Value,
) {
    let (mut writer, proxy) = through_corrupt_read(
        fixture,
        CorruptRead::Binding {
            fingerprint: original["binding_fingerprint"].as_str().unwrap().to_owned(),
            specification: original["specification_fingerprint"]
                .as_str()
                .unwrap()
                .to_owned(),
            namespace: required("ONLYALPHA_POSTGRES_SEMANTIC_STORE_ID"),
        },
    )
    .await;
    let failed = writer
        .call("admit_research", request)
        .await
        .expect_err("错配冻结绑定被接受");
    assert_eq!(failed["code"], "CORRUPT");

    // Only the first exact row was changed. If the original writer survives
    // the scoped read failure, the next replay sees the unmodified binding.
    let closed = writer
        .call("admit_research", request)
        .await
        .expect_err("子角色失败后原写会话仍可受理");
    assert_eq!(closed["code"], "UNAVAILABLE");
    let event = proxy.first_close().await;
    assert_eq!(
        event.substitutions, 1,
        "必须命中原冻结绑定在 job_reader 下读出的真实正文"
    );
    assert!(
        event.closed_by_backend,
        "Backend 必须在进程仍运行时关闭原物理写连接"
    );
    let mut replacement = fixture.operator();
    assert_eq!(
        replacement.call("admit_research", request).await.unwrap(),
        *original
    );
    replacement.close().await;
    assert_original_receipt(fixture, lookup, original).await;
    writer.close().await;
}

async fn assert_original_receipt(fixture: &ResearchFixture, lookup: &Value, original: &Value) {
    let mut independent = fixture.operator();
    let observed = independent
        .call("observe_run", lookup)
        .await
        .expect("独立查回原回执失败");
    assert_eq!(observed, json!({"state":"ACCEPTED","receipt":original}));
    independent.close().await;
}

struct Trace {
    substitutions: usize,
    closed_by_backend: bool,
}

struct Proxy {
    task: JoinHandle<()>,
    observed_close: oneshot::Receiver<io::Result<Trace>>,
    connections: Arc<AtomicUsize>,
}

impl Proxy {
    async fn first_close(mut self) -> Trace {
        let trace = timeout(WAIT, &mut self.observed_close)
            .await
            .expect("原回执读取连接未关闭")
            .expect("原回执读取代理提前退出")
            .expect("原回执读取代理失败");
        assert_eq!(
            self.connections.load(Ordering::Relaxed),
            1,
            "原写会话失败后不得重新连接"
        );
        trace
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn through_corrupt_read(fixture: &ResearchFixture, fault: CorruptRead) -> (Operator, Proxy) {
    let config = isolated_config();
    let [Host::Tcp(host)] = config.get_hosts() else {
        panic!("PostgreSQL 需通过本机回环访问");
    };
    let target = (
        host.parse::<IpAddr>().unwrap(),
        config.get_ports().first().copied().unwrap_or(5432),
    );
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let proxied = |key| {
        let role: Config = required(key).parse().expect("原回执夹具角色配置无效");
        assert_eq!(role.get_hosts(), config.get_hosts());
        assert_eq!(role.get_ports(), config.get_ports());
        assert_eq!(role.get_dbname(), config.get_dbname());
        (key, relay_dsn(&role, port))
    };
    let operator = fixture.operator_through([
        (NODE_DSN, relay_dsn(&config, port)),
        proxied("ONLYALPHA_POSTGRES_BUILDER_DSN"),
        proxied("ONLYALPHA_POSTGRES_READER_DSN"),
    ]);
    let (send, observed_close) = oneshot::channel();
    let connections = Arc::new(AtomicUsize::new(0));
    let accepted = connections.clone();
    let task = tokio::spawn(async move {
        // Forward any further connection without changing its rows. The
        // fixture must not make a reconnect appear to be a closed writer.
        let mut first = Some((fault, send));
        let mut sessions = JoinSet::new();
        loop {
            tokio::select! {
                incoming = listener.accept() => {
                    let (client, _) = incoming.expect("原回执代理无法接收连接");
                    accepted.fetch_add(1, Ordering::Relaxed);
                    let first = first.take();
                    sessions.spawn(async move {
                        let result = async {
                            let server = TcpStream::connect(target).await?;
                            relay_read(client, server, first.as_ref().map(|(fault, _)| fault)).await
                        }.await;
                        if let Some((_, notify)) = first {
                            let _ = notify.send(result);
                        }
                    });
                }
                Some(completed) = sessions.join_next() => {
                    completed.expect("原回执代理任务异常结束");
                }
            }
        }
    });
    (
        operator,
        Proxy {
            task,
            observed_close,
            connections,
        },
    )
}

async fn relay_read(
    client: TcpStream,
    server: TcpStream,
    fault: Option<&CorruptRead>,
) -> io::Result<Trace> {
    client.set_nodelay(true)?;
    server.set_nodelay(true)?;
    let (mut from_client, mut to_client) = client.into_split();
    let (mut from_server, mut to_server) = server.into_split();
    let mut replacements = 0;
    let replies = async {
        loop {
            let (tag, mut row) = match read_frame(&mut from_server).await {
                Ok(frame) => frame,
                Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(()),
                Err(error) => return Err(error),
            };
            if tag == b'D'
                && replacements == 0
                && fault.is_some_and(|fault| fault.replace(&mut row))
            {
                replacements += 1;
            }
            write_frame(&mut to_client, tag, &row).await?;
        }
    };
    let closed_by_backend = tokio::select! {
        biased;
        result = tokio::io::copy(&mut from_client, &mut to_server) => { result?; true },
        result = replies => { result?; false },
    };
    Ok(Trace {
        substitutions: replacements,
        closed_by_backend,
    })
}

enum CorruptRead {
    Outcome {
        command_fingerprint: String,
        run: String,
        replacement: String,
    },
    Binding {
        fingerprint: String,
        specification: String,
        namespace: String,
    },
}

impl CorruptRead {
    fn replace(&self, row: &mut [u8]) -> bool {
        match self {
            Self::Outcome {
                command_fingerprint,
                run,
                replacement,
            } => {
                let Some(columns) = columns::<7>(row) else {
                    return false;
                };
                if &row[columns[0].clone()] != b"CREATE_RESEARCH_RUN"
                    || &row[columns[1].clone()] != command_fingerprint.as_bytes()
                    || &row[columns[4].clone()] != b"RESEARCH_RUN"
                    || &row[columns[5].clone()] != run.as_bytes()
                {
                    return false;
                }
                row[columns[5].clone()].copy_from_slice(replacement.as_bytes());
            }
            Self::Binding {
                fingerprint,
                specification,
                namespace,
            } => {
                let Some(columns) = columns::<6>(row) else {
                    return false;
                };
                if &row[columns[0].clone()] != fingerprint.as_bytes()
                    || &row[columns[2].clone()] != namespace.as_bytes()
                    || &row[columns[4].clone()] != specification.as_bytes()
                {
                    return false;
                }
                let first = &mut row[columns[0].start];
                *first = if *first == b'0' { b'1' } else { b'0' };
            }
        }
        true
    }
}

fn columns<const N: usize>(row: &[u8]) -> Option<[Range<usize>; N]> {
    if usize::from(u16::from_be_bytes(row.get(..2)?.try_into().ok()?)) != N {
        return None;
    }
    let mut columns = std::array::from_fn(|_| 0..0);
    let mut offset: usize = 2;
    for column in &mut columns {
        let length_end = offset.checked_add(4)?;
        let length = i32::from_be_bytes(row.get(offset..length_end)?.try_into().ok()?);
        let end = length_end.checked_add(usize::try_from(length).ok()?)?;
        row.get(length_end..end)?;
        *column = length_end..end;
        offset = end;
    }
    (offset == row.len()).then_some(columns)
}
