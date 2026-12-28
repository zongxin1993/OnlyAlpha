//! 仅启动指定的预检、单个存储测试或独立部署命令。配置和屏障均使用继承的管道。
#![forbid(unsafe_code)]

use std::{
    collections::BTreeMap,
    io::{self, BufRead, Read, Write},
    net::{Ipv4Addr, TcpStream},
    os::unix::process::CommandExt,
    process::{Command, ExitCode, Stdio},
    time::Duration,
};

const RECHECK: &str = "storage_admission_rechecks_exact_backtest_v2_preparation";

// 仅在两库服务端均观察到本次连接后完成请求。没有地址参数、重定向或认证字段。
fn check_endpoints() -> io::Result<()> {
    fn connect(port: u16, prefix: &[u8]) -> io::Result<TcpStream> {
        let timeout = Duration::from_secs(5);
        let mut socket = TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, port).into(), timeout)?;
        socket.set_read_timeout(Some(timeout))?;
        socket.set_write_timeout(Some(timeout))?;
        socket.write_all(prefix)?;
        Ok(socket)
    }
    // PostgreSQL SSLRequest 仅协商协议，不发送 StartupMessage。
    let mut pg = connect(25433, &8_u32.to_be_bytes())?;
    let mut ch = connect(28133, b"GET /ping HTTP/1.0\r\nHost: 127.0.0.1:28133\r\n")?;
    writeln!(io::stdout().lock(), "CONNECTED")?;
    let mut signal = Vec::new();
    io::stdin().take(7).read_to_end(&mut signal)?;
    if signal != b"CHECK\n" {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    pg.write_all(&80877103_u32.to_be_bytes())?;
    let mut reply = [0; 2];
    if pg.read(&mut reply)? != 1 || !matches!(reply[0], b'N' | b'S') {
        return Err(io::ErrorKind::InvalidData.into());
    }
    ch.write_all(b"Connection: close\r\n\r\n")?;
    let mut response = Vec::new();
    ch.take(8193).read_to_end(&mut response)?;
    if response.len() > 8192
        || !(response.starts_with(b"HTTP/1.1 200 OK\r\n")
            || response.starts_with(b"HTTP/1.0 200 OK\r\n"))
        || !response
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .is_some_and(|i| &response[i + 4..] == b"Ok.\n")
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(())
}

// 外层已固定程序、参数和专属挂载。只接受一个启动信号，不从管道追加参数。
fn deployment(arguments: &[String]) -> ExitCode {
    match arguments {
        [action, _] if action == "issue-backtest-release" => (),
        [action, _, profile]
            if action == "issue-backtest-release"
                && matches!(
                    profile.as_str(),
                    "BTC_SPOT_MINUTE_BACKTEST_V1" | "BTC_USDM_MINUTE_BACKTEST_V1"
                ) =>
        {
            ()
        }
        [action, _, _, _, _, _, _, _]
            if matches!(
                action.as_str(),
                "grant-backtest-source" | "revoke-backtest-source"
            ) =>
        {
            ()
        }
        _ => return ExitCode::FAILURE,
    }
    // 父目录只含空挂载点。缺少独立投递时不得向外层报告就绪。
    let Ok(issuer) = std::fs::symlink_metadata("/run/onlyalpha-deployment/issuer.json") else {
        return ExitCode::FAILURE;
    };
    if !issuer.is_file() || !(1..=16_384).contains(&issuer.len()) {
        return ExitCode::FAILURE;
    }
    let mut start = Vec::new();
    if writeln!(io::stdout().lock(), "READY").is_err()
        || io::stdin().take(7).read_to_end(&mut start).is_err()
        || start != b"START\n"
    {
        return ExitCode::FAILURE;
    }
    let _ = Command::new("/artifacts/OnlyAlpha-A")
        .arg("runtime-generation")
        .args(arguments)
        .env_clear()
        .env("ONLYALPHA_SEMANTIC_STORE_ROOT", "/owners")
        .stdin(Stdio::null())
        .exec();
    ExitCode::FAILURE
}

fn main() -> ExitCode {
    const LIMIT: u64 = 1024 * 1024;
    let mut input = String::new();
    let args: Vec<_> = std::env::args().skip(1).collect();
    let (target, case) = match args.as_slice() {
        [kind] if kind == "check-endpoints" => {
            return match check_endpoints() {
                Ok(()) => ExitCode::SUCCESS,
                Err(_) => ExitCode::FAILURE,
            };
        }
        [kind, tail @ ..] if kind == "deployment" => return deployment(tail),
        [] => ("/tests/preflight", None),
        [threads, exact, name, format, pretty, color, never]
            if threads == "--test-threads=1"
                && exact == "--exact"
                && format == "--format"
                && pretty == "pretty"
                && color == "--color"
                && never == "never"
                && !name.is_empty()
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b':')) =>
        {
            ("/tests/storage", Some(name))
        }
        _ => return ExitCode::FAILURE,
    };
    let paired = case
        .is_some_and(|name| name == RECHECK || name == "attempt::http::storage_http_minute_mean");
    if paired {
        // 只读到配置帧结束。首次指令由 exec 后的复核进程发起。
        let mut stream = io::stdin().lock().take(LIMIT + 2);
        while !input.ends_with("\n\n") {
            if !matches!(stream.read_line(&mut input),Ok(n) if n>0) {
                return ExitCode::FAILURE;
            }
        }
        input.pop();
    } else if io::stdin()
        .take(LIMIT + 1)
        .read_to_string(&mut input)
        .is_err()
    {
        return ExitCode::FAILURE;
    }
    if input.len() > LIMIT as usize || !input.ends_with('\n') || input.contains(['\0', '\r']) {
        return ExitCode::FAILURE;
    }
    let mut settings = BTreeMap::new();
    for row in input.lines() {
        let Some((key, value)) = row.split_once('=') else {
            return ExitCode::FAILURE;
        };
        if !key.starts_with("ONLYALPHA_")
            || !key
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
            || key.contains("ISSUER")
            || key.contains("DEPLOYMENT")
            || key.contains("ADMIN")
            || (case.is_some()
                && key.starts_with("ONLYALPHA_PREFLIGHT_")
                && !key.starts_with("ONLYALPHA_PREFLIGHT_PG_MANUAL_"))
            || settings.insert(key, value).is_some()
        {
            return ExitCode::FAILURE;
        }
    }
    let isolated = |name: &&str| name.len() > 5 && name.ends_with("_test");
    if !settings
        .get("ONLYALPHA_POSTGRES_DATABASE")
        .is_some_and(isolated)
        || settings
            .get("ONLYALPHA_CLICKHOUSE_DATABASE")
            .is_some_and(|name| !isolated(name))
        || settings.contains_key("ONLYALPHA_ENV_FILE")
        || !settings.contains_key("ONLYALPHA_POSTGRES_DSN")
    {
        return ExitCode::FAILURE;
    }
    let mut command = Command::new(target);
    if let Some(name) = case {
        command.arg("--exact").arg(name);
    }
    let _ = command
        .args(["--format", "pretty", "--color", "never", "--test-threads=1"])
        .env_clear()
        .env("RUST_TEST_THREADS", "1")
        .envs(settings)
        .stdin(if paired {
            Stdio::inherit()
        } else {
            Stdio::null()
        })
        .exec();
    ExitCode::FAILURE
}
