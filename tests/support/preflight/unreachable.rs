//! 不可达用例只在正常一侧使用原配置。临时监听始终由本例持有，不接收真实登录。
use super::{
    BUILDER_DSN, CLICKHOUSE_DATABASE, NODE_DSN, POSTGRES_DATABASE, POSTGRES_STORE, PREFLIGHT_CASE,
    PreflightError, READER_DSN, SETTINGS, empty_preflight_command, observe_rejection,
};
use std::{
    collections::BTreeMap,
    env,
    ffi::OsStr,
    net::{Ipv4Addr, SocketAddr, TcpListener},
    process::Command,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Fault {
    Postgres,
    ClickHouse,
}

fn allowed_listener(address: SocketAddr) -> bool {
    address.ip() == Ipv4Addr::LOCALHOST && !matches!(address.port(), 0 | 25433 | 28133)
}

fn listen() -> TcpListener {
    TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("为本例保留临时回环端口")
}

fn command(fault: Fault, listener: &TcpListener, healthy: impl Fn(&str) -> String) -> Command {
    let address = listener.local_addr().expect("临时监听地址");
    assert!(allowed_listener(address));
    let mut command = empty_preflight_command();
    let dsn = |user: &str| {
        format!(
            "host=127.0.0.1 port={} user={user} dbname=offline_test sslmode=disable",
            address.port()
        )
    };
    for key in SETTINGS {
        let value = match (fault, key) {
            (Fault::Postgres, NODE_DSN) => dsn("preflight_node"),
            (Fault::Postgres, BUILDER_DSN) => dsn("preflight_builder"),
            (Fault::Postgres, READER_DSN) => dsn("preflight_reader"),
            (Fault::Postgres, POSTGRES_DATABASE) => "offline_test".into(),
            (Fault::Postgres, POSTGRES_STORE) => "3579c28a-6209-4cd8-8059-6eb3013c3b98".into(),
            (Fault::ClickHouse, "ONLYALPHA_CLICKHOUSE_URL") => format!("http://{address}"),
            (Fault::ClickHouse, CLICKHOUSE_DATABASE) => "offline_test".into(),
            (Fault::ClickHouse, "ONLYALPHA_CLICKHOUSE_USER") => "offline_reader".into(),
            (Fault::ClickHouse, "ONLYALPHA_CLICKHOUSE_PASSWORD") => "unused_reader".into(),
            (Fault::ClickHouse, "ONLYALPHA_CLICKHOUSE_ROLES") => String::new(),
            (Fault::ClickHouse, "ONLYALPHA_CLICKHOUSE_STORAGE_POLICY") => "default".into(),
            (Fault::ClickHouse, "ONLYALPHA_CLICKHOUSE_POLICY_READER_USER") => {
                "offline_audit".into()
            }
            (Fault::ClickHouse, "ONLYALPHA_CLICKHOUSE_POLICY_READER_PASSWORD") => {
                "unused_audit".into()
            }
            (Fault::Postgres, k) if k.starts_with("ONLYALPHA_CLICKHOUSE_") => healthy(k),
            (Fault::ClickHouse, k) if k.starts_with("ONLYALPHA_POSTGRES_") => healthy(k),
            _ => panic!("不可达预检字段没有登记用途"),
        };
        command.env(key, value);
    }
    command
}

pub(super) fn check_connection(fault: Fault) {
    let listener = listen();
    // 角色列表允许为空。只读取正常一侧，禁止先继承两组再覆盖。
    let child = command(fault, &listener, |key| {
        env::var(key).unwrap_or_else(|_| panic!("缺少正常侧预检设置 {key}"))
    });
    let expected = match fault {
        Fault::Postgres => PreflightError::PostgresConnection,
        Fault::ClickHouse => PreflightError::ClickHouseConnection,
    };
    observe_rejection(child, expected, Some(&listener));
    drop(listener);
}

#[cfg(not(target_os = "linux"))]
pub(super) fn observe(mut command: Command, _: &TcpListener) -> std::process::Output {
    command.output().expect("启动本机预检用例")
}

// 观察进程持有启动句柄和独占监听，用内核的连接四元组、socket inode 和子进程
// 的实际描述符交叉核对。保留已连接套接字至子进程退出，既不应答也不读认证数据。
#[cfg(target_os = "linux")]
pub(super) fn observe(mut command: Command, listener: &TcpListener) -> std::process::Output {
    use std::{
        fs,
        io::ErrorKind,
        os::unix::fs::MetadataExt,
        process::Stdio,
        time::{Duration, Instant},
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()
        .unwrap();
    listener.set_nonblocking(true).unwrap();
    let original = listener.local_addr().unwrap();
    let start = Instant::now();
    let child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("启动故障预检");
    let connection = runtime.block_on(async {
        let watcher = tokio::net::TcpListener::from_std(listener.try_clone()?)?;
        let (stream, remote) =
            tokio::time::timeout(Duration::from_secs(30), watcher.accept()).await??;
        let proc = std::path::PathBuf::from(format!("/proc/{}", child.id()));
        let image = fs::metadata(proc.join("exe"))?;
        let own = fs::metadata("/proc/self/exe")?;
        let local = format!("0100007F:{:04X}", remote.port());
        let target = format!("0100007F:{:04X}", original.port());
        let tcp = fs::read_to_string(proc.join("net/tcp"))?;
        let mut matches = tcp
            .lines()
            .map(|s| s.split_whitespace().collect::<Vec<_>>())
            .filter(|row| row.len() >= 10 && row[1] == local && row[2] == target && row[3] == "01");
        let row = matches.next().ok_or(ErrorKind::NotFound)?;
        let socket = format!("socket:[{}]", row[9]);
        let mut owners = 0;
        for fd in fs::read_dir(proc.join("fd"))? {
            match fs::read_link(fd?.path()) {
                Ok(path) => owners += usize::from(path.as_os_str() == OsStr::new(&socket)),
                Err(e) if e.kind() == ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            }
        }
        let valid = remote.ip() == Ipv4Addr::LOCALHOST
            && stream.local_addr()? == original
            && (image.dev(), image.ino()) == (own.dev(), own.ino())
            && row[9] != "0"
            && matches.next().is_none()
            && owners == 1;
        Ok::<_, std::io::Error>((stream, valid))
    });
    let output = child.wait_with_output().expect("回收故障预检");
    let (_socket, valid) = connection.expect("故障端必须观察到原子进程的实际连接");
    assert!(valid && start.elapsed() >= Duration::from_secs(5));
    assert_eq!(listener.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    output
}

// 独立列举完整输入。局部对照不执行合成命令，也不从父进程读取数据库配置。
pub(super) fn check_projection(fault: Fault) {
    let listener = listen();
    check_observation(fault, &listener);
    let port = listener.local_addr().unwrap().port();
    let postgres = [
        (
            NODE_DSN,
            "host=127.0.0.1 port=25433 user=node dbname=sample_test sslmode=disable",
        ),
        (
            BUILDER_DSN,
            "host=127.0.0.1 port=25433 user=builder dbname=sample_test sslmode=disable",
        ),
        (
            READER_DSN,
            "host=127.0.0.1 port=25433 user=reader dbname=sample_test sslmode=disable",
        ),
        (POSTGRES_DATABASE, "sample_test"),
        (POSTGRES_STORE, "da5bde0e-0c62-4362-9290-8e95accd8ef5"),
    ];
    let clickhouse = [
        ("ONLYALPHA_CLICKHOUSE_URL", "http://127.0.0.1:28133"),
        (CLICKHOUSE_DATABASE, "sample_test"),
        ("ONLYALPHA_CLICKHOUSE_USER", "sample_reader"),
        ("ONLYALPHA_CLICKHOUSE_PASSWORD", "sample_reader_marker"),
        ("ONLYALPHA_CLICKHOUSE_ROLES", "sample_role"),
        ("ONLYALPHA_CLICKHOUSE_STORAGE_POLICY", "sample_storage"),
        ("ONLYALPHA_CLICKHOUSE_POLICY_READER_USER", "sample_audit"),
        (
            "ONLYALPHA_CLICKHOUSE_POLICY_READER_PASSWORD",
            "sample_audit_marker",
        ),
    ];
    let expected_pg = [
        format!(
            "host=127.0.0.1 port={port} user=preflight_node dbname=offline_test sslmode=disable"
        ),
        format!(
            "host=127.0.0.1 port={port} user=preflight_builder dbname=offline_test sslmode=disable"
        ),
        format!(
            "host=127.0.0.1 port={port} user=preflight_reader dbname=offline_test sslmode=disable"
        ),
        "offline_test".into(),
        "3579c28a-6209-4cd8-8059-6eb3013c3b98".into(),
    ];
    let expected_ch = [
        format!("http://127.0.0.1:{port}"),
        "offline_test".into(),
        "offline_reader".into(),
        "unused_reader".into(),
        String::new(),
        "default".into(),
        "offline_audit".into(),
        "unused_audit".into(),
    ];
    let (normal, failed, replacements) = match fault {
        Fault::Postgres => (
            clickhouse.as_slice(),
            postgres.as_slice(),
            expected_pg.as_slice(),
        ),
        Fault::ClickHouse => (
            postgres.as_slice(),
            clickhouse.as_slice(),
            expected_ch.as_slice(),
        ),
    };
    let child = command(fault, &listener, |key| {
        normal
            .iter()
            .find(|(name, _)| *name == key)
            .expect("不允许读取故障侧设置")
            .1
            .into()
    });
    let mut args = vec!["--exact", PREFLIGHT_CASE, "--nocapture"];
    if env::var("RUST_TEST_THREADS").as_deref() == Ok("1") {
        args.push("--test-threads=1");
    }
    assert!(child.get_program() == env::current_exe().unwrap().as_os_str());
    assert!(child.get_args().eq(args.into_iter().map(OsStr::new)));
    let mut expected = BTreeMap::from_iter(normal.iter().copied());
    for ((key, _), value) in failed.iter().zip(replacements) {
        assert!(expected.insert(*key, value.as_str()).is_none());
    }
    assert_eq!(expected.len(), 13);
    check_variants(fault, child, &expected, failed, port);
}

// 仅验证合成观察记录的归属与时序。没有受保护的观察方时，不据此开放预检。
fn check_observation(fault: Fault, listener: &TcpListener) {
    use std::os::fd::AsRawFd;
    #[derive(Clone, Copy, PartialEq, Eq)]
    struct Binding {
        batch: u64,
        fault: Fault,
        parent: u32,
        child: u32,
        image: u64,
        generation: u64,
        listener: i32,
        endpoint: SocketAddr,
    }
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Event {
        Observe,
        Launch,
        Connect,
        Exit,
        Reap,
        Revoke,
    }
    use Event::*;
    let original = Binding {
        batch: 1,
        fault,
        parent: 11,
        child: 12,
        image: 13,
        generation: 14,
        listener: listener.as_raw_fd(),
        endpoint: listener.local_addr().unwrap(),
    };
    let required = [Observe, Launch, Connect, Exit, Reap, Revoke];
    let accepts = |events: &[(Binding, Event, usize)]| {
        events.len() == required.len()
            && events
                .iter()
                .zip(required)
                .all(|(&(seen, event, extra_fds), expected)| {
                    seen == original && event == expected && extra_fds == 0
                })
    };
    let positive = required.map(|event| (original, event, 0));
    assert!(accepts(&positive));
    let second = listen();
    let other = match fault {
        Fault::ClickHouse => Fault::Postgres,
        Fault::Postgres => Fault::ClickHouse,
    };
    for replacement in [
        Binding {
            batch: 2,
            ..original
        },
        Binding {
            fault: other,
            ..original
        },
        Binding {
            parent: 12,
            ..original
        },
        Binding {
            child: 11,
            ..original
        },
        Binding {
            image: 15,
            ..original
        },
        Binding {
            generation: 16,
            ..original
        },
        Binding {
            listener: second.as_raw_fd(),
            ..original
        },
        Binding {
            endpoint: second.local_addr().unwrap(),
            ..original
        },
    ] {
        let mut stale = positive;
        stale[2].0 = replacement;
        assert!(!accepts(&stale));
    }
    for index in 0..positive.len() {
        let mut extra = positive;
        extra[index].2 = 1;
        assert!(!accepts(&extra));
        let mut missing = positive.to_vec();
        missing.remove(index);
        assert!(!accepts(&missing));
        let mut swapped = positive;
        swapped.swap(index, (index + 1) % positive.len());
        assert!(!accepts(&swapped));
    }
    let mut reused = positive.to_vec();
    reused.push(positive[2]);
    assert!(!accepts(&reused));
}

fn check_variants(
    fault: Fault,
    child: Command,
    expected: &BTreeMap<&str, &str>,
    failed: &[(&str, &str)],
    port: u16,
) {
    let matches = |cmd: &Command| {
        cmd.get_envs().count() == expected.len()
            && cmd.get_envs().all(|(key, value)| {
                key.to_str()
                    .and_then(|k| expected.get(k))
                    .is_some_and(|v| value == Some(OsStr::new(v)))
            })
    };
    assert!(matches(&child));
    // 对照本身须能检出任一旧值残留、字段缺失、额外字段和角色错配。
    let mut altered = child;
    for &(key, marker) in failed {
        altered.env(key, marker);
        assert!(!matches(&altered));
        altered.env(key, expected[key]);
    }
    for (&key, &value) in expected {
        altered.env_remove(key);
        assert!(!matches(&altered));
        altered.env(key, value);
    }
    altered.env("ONLYALPHA_UNREGISTERED", "sample_extra");
    assert!(!matches(&altered));
    altered.env_remove("ONLYALPHA_UNREGISTERED");
    assert!(matches(&altered));
    let (key, other) = match fault {
        Fault::Postgres => (NODE_DSN, BUILDER_DSN),
        Fault::ClickHouse => (
            "ONLYALPHA_CLICKHOUSE_USER",
            "ONLYALPHA_CLICKHOUSE_POLICY_READER_USER",
        ),
    };
    altered.env(key, expected[other]);
    assert!(!matches(&altered));
    altered.env(key, expected[key]);
    let other_listener = listen();
    let wrong_port = other_listener.local_addr().unwrap().port();
    assert_ne!(port, wrong_port);
    let endpoint = match fault {
        Fault::Postgres => NODE_DSN,
        Fault::ClickHouse => "ONLYALPHA_CLICKHOUSE_URL",
    };
    let wrong = expected[endpoint].replace(&port.to_string(), &wrong_port.to_string());
    altered.env(endpoint, wrong);
    assert!(!matches(&altered));
    for address in [
        "127.0.0.1:0",
        "127.0.0.1:25433",
        "127.0.0.1:28133",
        "127.0.0.2:40000",
        "0.0.0.0:40000",
        "[::1]:40000",
    ] {
        assert!(!allowed_listener(address.parse().unwrap()));
    }
}
