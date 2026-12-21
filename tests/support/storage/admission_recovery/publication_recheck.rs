//! Introduce a read fault only after the real preparation has reached its original command lock.

use std::sync::Arc;

use super::{read_frame, role_endpoints, write_frame, *};

#[derive(Clone, Copy)]
enum ReadFault {
    Missing,
    Corrupt,
    Unavailable,
    Denied,
}

impl ReadFault {
    fn code(self) -> &'static str {
        match self {
            Self::Missing => "MISSING_EVIDENCE",
            Self::Corrupt => "CORRUPT",
            Self::Unavailable => "UNAVAILABLE",
            Self::Denied => "DENIED",
        }
    }
}

pub(super) async fn rejects_unreadable_original_publication(fixture: &ResearchFixture) {
    let config = isolated_config();
    let [Host::Tcp(host)] = config.get_hosts() else {
        panic!("需要本机 PostgreSQL 夹具");
    };
    let target = (
        host.clone(),
        config.get_ports().first().copied().unwrap_or(5432),
    );
    let (mut controller, driver) = config.connect(NoTls).await.unwrap();
    let driver = tokio::spawn(driver);
    let mut original = fixture.operator();
    let mut pending = Vec::new();
    for fault in [
        ReadFault::Unavailable,
        ReadFault::Missing,
        ReadFault::Corrupt,
        ReadFault::Denied,
    ] {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let armed = Arc::new(AtomicBool::new(false));
        let (report, injected) = oneshot::channel();
        let proxy = tokio::spawn(relay_connections(
            listener,
            target.clone(),
            armed.clone(),
            fault,
            b"LEFT JOIN public.private_factor_authoring_outcome o USING (command_id)",
            report,
        ));
        let request = fixture.request();
        let mut operator = fixture.operator_through(role_endpoints(&config, port));

        let tx = controller.transaction().await.unwrap();
        tx.query_one(
            "SELECT pg_advisory_xact_lock(hashtextextended('onlyalpha.product-command:' || $1::text,0))",
            &[&request["preparation_command_id"].as_str().unwrap()],
        ).await.unwrap();
        let sent = operator.send("prepare_research", &request).await;
        timeout(WAIT, async {
            loop {
                let waiting: bool = tx.query_one(
                    "SELECT EXISTS (SELECT FROM pg_locks l WHERE l.locktype='advisory' AND NOT l.granted
                        AND pg_backend_pid()=ANY(pg_blocking_pids(l.pid)))", &[],
                ).await.unwrap().get(0);
                if waiting {
                    break;
                }
                tokio::task::yield_now().await;
            }
        }).await.expect("正式准备须完成外层读取并到达原命令锁");
        armed.store(true, Ordering::Release);
        tx.rollback().await.unwrap();

        let (received, result) = operator.receive().await;
        assert_eq!(received, sent);
        timeout(WAIT, injected)
            .await
            .unwrap()
            .expect("原发布复核未命中设定的读故障");
        assert_eq!(result.unwrap_err()["code"], fault.code());
        operator.close().await;
        proxy.abort();
        assert!(proxy.await.unwrap_err().is_cancelled());

        assert_eq!(
            original
                .call(
                    "observe_run",
                    &json!({"kind":"RESEARCH","command_id":request["command_id"]})
                )
                .await
                .unwrap_err()["code"],
            "DENIED",
            "独立观察发现了此次失败请求的准备记录"
        );
        pending.push(request);
    }
    for request in pending {
        let recovered = original.call("prepare_research", &request).await.unwrap();
        assert_eq!(
            original.call("prepare_research", &request).await.unwrap(),
            recovered
        );
    }
    original.close().await;
    drop(controller);
    driver.await.unwrap().unwrap();
}

pub(crate) async fn rejects_partial_backtest_preparation(
    binary: &std::path::Path,
    actor: &str,
    request: &Value,
    receipt: &Value,
) {
    let config = isolated_config();
    let [Host::Tcp(host)] = config.get_hosts() else {
        panic!("需要本机 PostgreSQL 夹具");
    };
    let target = (
        host.clone(),
        config.get_ports().first().copied().unwrap_or(5432),
    );
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (report, injected) = oneshot::channel();
    let proxy = tokio::spawn(relay_connections(
        listener,
        target,
        Arc::new(AtomicBool::new(true)),
        ReadFault::Missing,
        b"FROM public.research_preparation p",
        report,
    ));
    let mut command = std::process::Command::new(binary);
    command.envs(role_endpoints(&config, port));
    let mut reader = Operator::spawn(&mut command, actor);
    let result = reader.call("observe_backtest_preparation", request).await;
    timeout(WAIT, injected)
        .await
        .unwrap()
        .expect("未控制原准备关联的独立读取");
    assert_eq!(result.unwrap_err()["code"], "MISSING_EVIDENCE");
    reader.close().await;
    proxy.abort();
    assert!(proxy.await.unwrap_err().is_cancelled());

    let mut original = Operator::open(binary, actor);
    assert_eq!(
        original
            .call("observe_backtest_preparation", request)
            .await
            .unwrap(),
        json!({"state":"ACCEPTED","receipt":receipt})
    );
    original.close().await;
}

/// One controlled read fault on the deployment operator's single connection.
pub(crate) async fn missing_read(
    sql: &'static [u8],
) -> (
    [(&'static str, String); 3],
    oneshot::Receiver<()>,
    tokio::task::JoinHandle<()>,
) {
    let config = isolated_config();
    let [Host::Tcp(host)] = config.get_hosts() else {
        panic!("需要本机 PostgreSQL 夹具");
    };
    let target = (
        host.clone(),
        config.get_ports().first().copied().unwrap_or(5432),
    );
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let endpoints = role_endpoints(&config, listener.local_addr().unwrap().port());
    let (report, injected) = oneshot::channel();
    let proxy = tokio::spawn(relay_connections(
        listener,
        target,
        Arc::new(AtomicBool::new(true)),
        ReadFault::Missing,
        sql,
        report,
    ));
    (endpoints, injected, proxy)
}

async fn relay_connections(
    listener: TcpListener,
    target: (String, u16),
    armed: Arc<AtomicBool>,
    fault: ReadFault,
    intercepted_query: &'static [u8],
    report: oneshot::Sender<()>,
) {
    let mut sessions = JoinSet::new();
    let mut report = Some(report);
    loop {
        tokio::select! {
            incoming = listener.accept() => {
                let (mut client, _) = incoming.unwrap();
                if armed.swap(false, Ordering::AcqRel) {
                    let report = report.take().expect("每条用例只控制一次复核");
                    if matches!(fault, ReadFault::Unavailable) {
                        drop(client);
                        report.send(()).unwrap();
                    } else {
                        let server = TcpStream::connect((&*target.0, target.1)).await.unwrap();
                        sessions.spawn(async move { alter_record_read(client, server, fault, intercepted_query, report).await });
                    }
                } else {
                    let mut server = TcpStream::connect((&*target.0, target.1)).await.unwrap();
                    sessions.spawn(async move { tokio::io::copy_bidirectional(&mut client, &mut server).await.map(|_| ()) });
                }
            }
            Some(result) = sessions.join_next() => {
                if let Err(error) = result.unwrap() {
                    assert!(matches!(error.kind(), io::ErrorKind::UnexpectedEof | io::ErrorKind::ConnectionReset));
                }
            }
        }
    }
}

async fn alter_record_read(
    client: TcpStream,
    server: TcpStream,
    fault: ReadFault,
    intercepted_query: &'static [u8],
    report: oneshot::Sender<()>,
) -> io::Result<()> {
    // Forward each protocol frame immediately, as in the commit fault relay.
    // This connection may carry every transition of a single preparation.
    client.set_nodelay(true)?;
    server.set_nodelay(true)?;
    let (mut request, mut response) = client.into_split();
    let (mut reply, mut query) = server.into_split();
    let size = request.read_u32().await?;
    if !(8..=65_536).contains(&size) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut startup = vec![0; (size - 4) as usize];
    request.read_exact(&mut startup).await?;
    query.write_u32(size).await?;
    query.write_all(&startup).await?;

    let awaiting_row = AtomicBool::new(false);
    let forward = async {
        loop {
            let (tag, body) = read_frame(&mut request).await?;
            if tag == b'P'
                && body
                    .windows(intercepted_query.len())
                    .any(|bytes| bytes == intercepted_query)
            {
                awaiting_row.store(true, Ordering::Release);
            }
            write_frame(&mut query, tag, &body).await?;
        }
    };
    let read = async {
        let mut report = Some(report);
        loop {
            let (tag, mut body) = read_frame(&mut reply).await?;
            if tag == b'D' && awaiting_row.swap(false, Ordering::AcqRel) {
                let report = report.take().ok_or(io::ErrorKind::InvalidData)?;
                match fault {
                    ReadFault::Missing => {}
                    ReadFault::Corrupt => corrupt_schema_version(&mut body)?,
                    ReadFault::Denied => return_other_owner(&mut body)?,
                    ReadFault::Unavailable => unreachable!(),
                }
                report.send(()).map_err(|_| io::ErrorKind::BrokenPipe)?;
                if matches!(fault, ReadFault::Missing) {
                    continue;
                }
            }
            write_frame(&mut response, tag, &body).await?;
        }
    };
    tokio::select! { result = forward => result, result = read => result }
}

fn return_other_owner(data: &mut Vec<u8>) -> io::Result<()> {
    const AUTHORING_BODY_INDEX: usize = 10;
    const LIMIT: usize = 256 * 1024;
    let invalid = io::ErrorKind::InvalidData;
    if data.get(..2) != Some(&13_u16.to_be_bytes()) {
        return Err(invalid.into());
    }
    let mut position = 2;
    for index in 0..=AUTHORING_BODY_INDEX {
        let length_at = position;
        let field = data.get(position..position + 4).ok_or(invalid)?;
        let len =
            usize::try_from(i32::from_be_bytes(field.try_into().unwrap())).map_err(|_| invalid)?;
        position += 4;
        let end = position.checked_add(len).ok_or(invalid)?;
        let value = data.get(position..end).ok_or(invalid)?;
        if index == AUTHORING_BODY_INDEX {
            let mut record = onlyalpha_json::parse_record(value, LIMIT).map_err(|_| invalid)?;
            if record["owner"] != "onlyalpha-storage-operator" {
                return Err(invalid.into());
            }
            record["owner"] = json!("onlyalpha-storage-unrelated-observer");
            let body = onlyalpha_json::encode_record(&record, LIMIT).map_err(|_| invalid)?;
            data[length_at..position].copy_from_slice(&(body.len() as i32).to_be_bytes());
            data.splice(position..end, body);
            return Ok(());
        }
        position = end;
    }
    unreachable!()
}

fn corrupt_schema_version(data: &mut [u8]) -> io::Result<()> {
    let (count, mut fields) = data
        .split_at_mut_checked(2)
        .ok_or(io::ErrorKind::InvalidData)?;
    if count != 13_u16.to_be_bytes() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    // Skip the kind and command fingerprint. The third column is the original admission schema.
    for _ in 0..2 {
        let (size, rest) = fields
            .split_at_mut_checked(4)
            .ok_or(io::ErrorKind::InvalidData)?;
        let size = u32::from_be_bytes(size.try_into().unwrap());
        fields = rest
            .get_mut(size as usize..)
            .ok_or(io::ErrorKind::InvalidData)?;
    }
    let version = fields.get_mut(..6).ok_or(io::ErrorKind::InvalidData)?;
    if version != [0, 0, 0, 2, 0, 1] {
        return Err(io::ErrorKind::InvalidData.into());
    }
    version[5] = 0;
    Ok(())
}
