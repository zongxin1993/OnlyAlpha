use std::{
    env, fs,
    io::Write,
    net::Ipv4Addr,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use onlyalpha_json::{Value, encode_record, parse_record};
use tokio::{net::TcpListener, time::timeout};

use super::super::{WAIT, unique_command};
use super::fault::copy_tree;

pub(super) async fn rejects_inexact_installation(request: &Value) {
    let binary = Path::new(env!("CARGO_BIN_EXE_OnlyAlpha"));
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let endpoint = format!("http://{}/", listener.local_addr().unwrap());
    let connection = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        drop(stream);
    });
    let mut interrupted = Command::new(binary);
    interrupted.env("ONLYALPHA_CLICKHOUSE_URL", endpoint);
    assert_eq!(
        import_error(interrupted, request).await["code"],
        "OUTCOME_UNKNOWN"
    );
    timeout(WAIT, connection)
        .await
        .expect("已开始采集的请求应到达被中断的 ClickHouse 连接")
        .unwrap();

    let root = InstallationCopy::without_verifier();
    for replacement in [false, true] {
        if replacement {
            let installation = root.0.join("binance.spot.market_data");
            copy_tree(
                &installation.join("component.wasm"),
                &installation.join("verifier.wasm"),
            );
        }
        let mut process = Command::new(binary);
        process.env("ONLYALPHA_SOURCE_INSTALLATIONS", &root.0);
        assert_eq!(
            import_error(process, request).await["code"],
            "MISSING_EVIDENCE"
        );
    }
}

async fn import_error(mut process: Command, request: &Value) -> Value {
    let body = encode_record(request, 16_384).unwrap();
    let output = tokio::task::spawn_blocking(move || {
        let mut child = process
            .args(["market-source", "import"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(&body).unwrap();
        child.wait_with_output().unwrap()
    })
    .await
    .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    parse_record(output.stderr.trim_ascii_end(), 16_384).unwrap_or_else(|error| {
        panic!(
            "无法读回正式采集失败 {error:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

struct InstallationCopy(PathBuf);

impl InstallationCopy {
    fn without_verifier() -> Self {
        let original = PathBuf::from(env::var_os("ONLYALPHA_SOURCE_INSTALLATIONS").unwrap());
        let copy = Self(env::temp_dir().canonicalize().unwrap().join(format!(
            "onlyalpha-acquisition-reentry-{}",
            unique_command().as_str()
        )));
        fs::DirBuilder::new().mode(0o700).create(&copy.0).unwrap();
        let source = "binance.spot.market_data";
        for member in ["installation.json", "component.wasm"] {
            copy_tree(
                &original.join(source).join(member),
                &copy.0.join(source).join(member),
            );
        }
        copy
    }
}

impl Drop for InstallationCopy {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
