use std::{
    env, fs, io,
    net::{IpAddr, Ipv4Addr},
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use onlyalpha::research_dataset::{DatasetError, MaterializedDataset, observe_dataset};
use onlyalpha_json::{Value, encode_record, json, parse_record};
use reqwest::{Client, Url};
use sha2::{Digest, Sha256};
#[cfg(target_os = "linux")]
use tokio::sync::oneshot;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    time::timeout,
};

const PROBE: &str = "ONLYALPHA_STORAGE_DATASET_READ_PROBE";
const CASE: &str = "storage_dataset_v2_rejects_inexact_source_or_content";
const LIMIT: usize = 8 * 1024 * 1024;
const HTTP_HEADER_LIMIT: u64 = 64 * 1024;
const WAIT: Duration = Duration::from_secs(90);

pub(super) async fn observe_child() -> bool {
    let Some(path) = env::var_os(PROBE) else {
        return false;
    };
    let bytes = fs::read(path).unwrap();
    let fixture = parse_record(&bytes, LIMIT).unwrap();
    let output = observe_dataset(
        fixture["materialization_id"].as_str().unwrap(),
        super::sample_input(&fixture["source"]),
    )
    .await;
    match fixture["expected"].as_str().unwrap() {
        "original" => assert_eq!(output.unwrap().snapshot_fingerprint(), fixture["snapshot"]),
        "physical_row_missing" => assert!(
            matches!(output, Err(DatasetError::SourceMismatch)),
            "{output:?}"
        ),
        "corrupt_partition" => assert!(matches!(output, Err(DatasetError::Corrupt)), "{output:?}"),
        _ => panic!("无法识别 Dataset 只读探针场景"),
    }
    true
}

pub(super) async fn check(source: &Value, original: &MaterializedDataset) {
    let isolated = CopyRoot::from_original(original);
    probe(&isolated, source, original, "original", None).await;

    let segment = original.manifest()["provenance"][0]["source_metadata"]["sealed_input"]["segments"][0]["segment_id"]
        .as_str().unwrap().to_owned();
    let (endpoint, removed, serve) = hide_physical_row(segment, 12).await;
    probe(
        &isolated,
        source,
        original,
        "physical_row_missing",
        Some(endpoint),
    )
    .await;
    assert_eq!(
        removed.load(Ordering::Acquire),
        1,
        "正式读取须恰好丢失一条物理行"
    );
    serve.abort();

    let mut bytes = fs::read(&isolated.partition).unwrap();
    assert_eq!(
        Sha256::digest(&bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>(),
        original.manifest()["partitions"][0]["byte_sha256"]
    );
    let middle = bytes.len() / 2;
    bytes[middle] ^= 1;
    fs::write(&isolated.partition, bytes).unwrap();
    probe(&isolated, source, original, "corrupt_partition", None).await;
}

async fn probe(
    copy: &CopyRoot,
    source: &Value,
    original: &MaterializedDataset,
    expected: &str,
    endpoint: Option<String>,
) {
    let path = copy.root.join("read-probe.json");
    fs::write(
        &path,
        encode_record(
            &json!({
                "source":source, "materialization_id":original.materialization_id(),
                "snapshot":original.snapshot_fingerprint(), "expected":expected,
            }),
            LIMIT,
        )
        .unwrap(),
    )
    .unwrap();
    let mut child = Command::new(env::current_exe().unwrap());
    child
        .args(["--exact", CASE, "--nocapture"])
        .env(PROBE, path)
        .env("ONLYALPHA_SEMANTIC_STORE_ROOT", &copy.root);
    if let Some(endpoint) = endpoint {
        child.env("ONLYALPHA_CLICKHOUSE_URL", endpoint);
    }
    let output = timeout(WAIT, tokio::task::spawn_blocking(move || child.output()))
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed; 0 failed; 0 ignored"),
        "{expected}\n{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

struct CopyRoot {
    root: PathBuf,
    partition: PathBuf,
}

impl CopyRoot {
    fn from_original(dataset: &MaterializedDataset) -> Self {
        let original = PathBuf::from(env::var_os("ONLYALPHA_SEMANTIC_STORE_ROOT").unwrap());
        let root = env::temp_dir().canonicalize().unwrap().join(format!(
            "onlyalpha-dataset-read-{}",
            super::super::unique_command().as_str()
        ));
        fs::DirBuilder::new().mode(0o700).create(&root).unwrap();

        let dataset_root = Path::new("research/datasets");
        let snapshot = dataset.snapshot_fingerprint();
        let lineage = dataset
            .materialization_id()
            .strip_prefix("dataset-materialization:")
            .unwrap();
        let selected = dataset_root
            .join("sha256")
            .join(&snapshot[..2])
            .join(snapshot);
        let partition = selected.join(
            dataset.manifest()["partitions"][0]["relative_path"]
                .as_str()
                .unwrap(),
        );
        let fixture = Self {
            partition: root.join(&partition),
            root,
        };
        let lineage = dataset_root
            .join("materializations/sha256")
            .join(&lineage[..2])
            .join(format!("{lineage}.json"));
        for path in [
            PathBuf::from("runtime/.semantic-store.json"),
            PathBuf::from("runtime/.generation-authority.lock"),
            PathBuf::from("runtime/generation-events.jsonl"),
            dataset_root.join(".dataset.lock"),
            selected.join("manifest.json"),
            partition,
            lineage,
        ] {
            copy_tree(&original.join(&path), &fixture.root.join(&path));
        }
        for path in [
            "runtime/runtime-generations",
            "runtime/runtime-generation-validation",
        ] {
            let source = original.join(path);
            if source.try_exists().unwrap() {
                copy_tree(&source, &fixture.root.join(path));
            }
        }
        fixture
    }
}

impl Drop for CopyRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

// 与现有 Research operator 和 Worker 实库用例一起编译。
#[cfg(target_os = "linux")]
pub(crate) mod frozen {
    use super::*;

    #[derive(Clone, Copy, Debug)]
    pub(crate) enum InputFault {
        Budget,
        Missing,
        Corrupt,
        Conflict,
        Busy,
    }

    // 故障、受理错误码、Worker 跳过原因。存储忙导致该批停止，不得报单项跳过。
    pub(crate) const INPUT_FAILURES: [(InputFault, &str, Option<&str>); 5] = [
        (
            InputFault::Budget,
            "RESEARCH_INPUT_BINDING_BUDGET_EXCEEDED",
            Some("INPUT_BUDGET"),
        ),
        (
            InputFault::Missing,
            "MISSING_EVIDENCE",
            Some("MISSING_EVIDENCE"),
        ),
        (InputFault::Corrupt, "CORRUPT", Some("CORRUPT")),
        (InputFault::Conflict, "CONFLICT", Some("MISMATCH")),
        (InputFault::Busy, "UNAVAILABLE", None),
    ];

    /// 受理和 Worker 都用同一份已冻结的输入。只改变副本中的指定原件或锁，
    /// 不改来源、准备、授权和数据库内的原始作业。
    pub(crate) struct InputCopy {
        pub(crate) root: PathBuf,
        lineage: PathBuf,
        original: PathBuf,
        lock: Option<fs::File>,
    }

    impl InputCopy {
        pub(crate) fn new(materialization: &str) -> Self {
            let digest = materialization
                .strip_prefix("dataset-materialization:")
                .unwrap();
            assert!(digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit()));
            let source = PathBuf::from(env::var_os("ONLYALPHA_SEMANTIC_STORE_ROOT").unwrap());
            let root = env::temp_dir().canonicalize().unwrap().join(format!(
                "onlyalpha-inputs-{}",
                crate::unique_command().as_str()
            ));
            let path = Path::new("research/datasets/materializations/sha256")
                .join(&digest[..2])
                .join(format!("{digest}.json"));
            fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
            let copy = Self {
                lineage: root.join(&path),
                original: source.join(path),
                root,
                lock: None,
            };
            for path in ["runtime", "research/datasets"] {
                copy_tree(&source.join(path), &copy.root.join(path));
            }
            assert!(copy.lineage.is_file());
            copy
        }

        pub(crate) fn inject(&mut self, fault: InputFault) {
            self.lock = None;
            fs::copy(&self.original, &self.lineage).unwrap();
            match fault {
                InputFault::Budget => {
                    // Dataset 读取上限为 128 MiB。只改变文件长度，读取前必须拒绝。
                    fs::OpenOptions::new()
                        .write(true)
                        .open(&self.lineage)
                        .unwrap()
                        .set_len(128 * 1024 * 1024 + 1)
                        .unwrap();
                }
                InputFault::Missing => fs::remove_file(&self.lineage).unwrap(),
                InputFault::Corrupt => fs::write(&self.lineage, b"{").unwrap(),
                InputFault::Conflict => {
                    let mut record =
                        parse_record(&fs::read(&self.lineage).unwrap(), LIMIT).unwrap();
                    let wrong = format!("dataset-materialization:{}", "0".repeat(64));
                    assert_ne!(record["materialization_id"], wrong);
                    record["materialization_id"] = wrong.into();
                    fs::write(&self.lineage, encode_record(&record, LIMIT).unwrap()).unwrap();
                }
                InputFault::Busy => {
                    let lock = fs::OpenOptions::new()
                        .read(true)
                        .write(true)
                        .open(self.root.join("research/datasets/.dataset.lock"))
                        .unwrap();
                    lock.try_lock().unwrap();
                    self.lock = Some(lock);
                }
            }
        }
    }

    impl Drop for InputCopy {
        fn drop(&mut self) {
            self.lock = None;
            let _ = fs::remove_dir_all(&self.root);
        }
    }
}

pub(crate) fn copy_tree(source: &Path, destination: &Path) {
    let kind = source.symlink_metadata().unwrap().file_type();
    if kind.is_dir() {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(destination)
            .unwrap();
        for entry in source.read_dir().unwrap() {
            let entry = entry.unwrap();
            copy_tree(&entry.path(), &destination.join(entry.file_name()));
        }
    } else {
        assert!(kind.is_file(), "只复制原 owner 的常规文件: {source:?}");
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(destination.parent().unwrap())
            .unwrap();
        fs::copy(source, destination).unwrap();
    }
}

enum PhysicalRead {
    HideRow {
        segment: String,
        expected_rows: usize,
        removed: Arc<AtomicUsize>,
    },
    #[cfg(target_os = "linux")]
    HoldFirst(Option<oneshot::Sender<oneshot::Sender<()>>>),
}

async fn serve(listener: TcpListener, origin: Url, client: Client, mut read: PhysicalRead) {
    loop {
        let (stream, _) = listener.accept().await.unwrap();
        forward(stream, &origin, &client, &mut read)
            .await
            .expect("ClickHouse 只读夹具转发失败");
    }
}

/// 仅控制本机原服务返回的物理分段。身份、权限和目录查询全部照常转发。
async fn forward(
    stream: TcpStream,
    origin: &Url,
    client: &Client,
    read: &mut PhysicalRead,
) -> io::Result<()> {
    let mut stream = BufReader::new(stream);
    let mut header = Vec::new();
    let mut bounded = (&mut stream).take(HTTP_HEADER_LIMIT);
    loop {
        let start = header.len();
        assert!(bounded.read_until(b'\n', &mut header).await? > 0);
        if &header[start..] == b"\r\n" {
            break;
        }
    }
    let request = std::str::from_utf8(&header).unwrap();
    let mut lines = request.lines();
    let request_line = lines.next().unwrap();
    let uri = request_line
        .strip_prefix("GET ")
        .unwrap()
        .strip_suffix(" HTTP/1.1")
        .unwrap();
    let (path, query) = uri.split_once('?').unwrap();
    assert_eq!(path, origin.path());
    let auth = lines
        .filter_map(|line| line.split_once(':'))
        .find(|(field, _)| field.eq_ignore_ascii_case("authorization"))
        .unwrap()
        .1
        .trim();

    let mut url = origin.clone();
    url.set_query(Some(query));
    let target = url.query_pairs().any(|(key, value)| {
        key == "param_segment"
            && match read {
                PhysicalRead::HideRow { segment, .. } => value == segment.as_str(),
                #[cfg(target_os = "linux")]
                PhysicalRead::HoldFirst(_) => true,
            }
    }) && url
        .query_pairs()
        .any(|(key, value)| key == "query" && value.contains(" FROM market_bar WHERE segment_id="));
    let mut response = client
        .get(url)
        .header(reqwest::header::AUTHORIZATION, auth)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert!(
        !response
            .headers()
            .contains_key("x-clickhouse-exception-code")
    );
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.unwrap() {
        assert!(chunk.len() <= LIMIT - body.len());
        body.extend_from_slice(&chunk);
    }
    if target {
        match read {
            #[cfg(target_os = "linux")]
            PhysicalRead::HoldFirst(hold) => {
                if let Some(started) = hold.take() {
                    let (resume, paused) = oneshot::channel();
                    started.send(resume).unwrap();
                    paused.await.unwrap();
                }
            }
            PhysicalRead::HideRow {
                expected_rows,
                removed,
                ..
            } => {
                let mut result = parse_record(&body, LIMIT).unwrap();
                let clock = result["meta"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .position(|field| field["name"] == "ts_event_ns")
                    .unwrap();
                assert_eq!(result["rows"].as_u64(), Some(*expected_rows as u64));
                let rows = result["data"].as_array_mut().unwrap();
                assert_eq!(rows.len(), *expected_rows);
                let sample_close = rows
                    .iter()
                    .position(|row| row[clock] == "1796140440000000000")
                    .unwrap();
                rows.remove(sample_close);
                result["rows"] = rows.len().into();
                body = encode_record(&result, LIMIT).unwrap();
                removed.fetch_add(1, Ordering::Release);
            }
        }
    }
    let mut stream = stream.into_inner();
    stream
        .write_all(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .as_bytes(),
        )
        .await?;
    stream.write_all(&body).await?;
    stream.shutdown().await
}

pub(crate) async fn hide_physical_row(
    segment: String,
    expected_rows: usize,
) -> (String, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
    let removed = Arc::new(AtomicUsize::new(0));
    let (endpoint, serve) = relay(PhysicalRead::HideRow {
        segment,
        expected_rows,
        removed: removed.clone(),
    })
    .await;
    (endpoint, removed, serve)
}

#[cfg(target_os = "linux")]
pub(crate) async fn hold_physical_read() -> (
    String,
    oneshot::Receiver<oneshot::Sender<()>>,
    tokio::task::JoinHandle<()>,
) {
    let (started, reached) = oneshot::channel();
    let (endpoint, serve) = relay(PhysicalRead::HoldFirst(Some(started))).await;
    (endpoint, reached, serve)
}

async fn relay(read: PhysicalRead) -> (String, tokio::task::JoinHandle<()>) {
    let origin = Url::parse(&env::var("ONLYALPHA_CLICKHOUSE_URL").unwrap()).unwrap();
    assert_eq!(origin.scheme(), "http");
    assert!(
        origin
            .host_str()
            .and_then(|value| value.parse::<IpAddr>().ok())
            .is_some_and(|ip| ip.is_loopback())
    );
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let endpoint = format!("http://{}/", listener.local_addr().unwrap());
    let client = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(WAIT)
        .build()
        .unwrap();
    (
        endpoint,
        tokio::spawn(serve(listener, origin, client, read)),
    )
}
