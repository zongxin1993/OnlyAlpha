// Linux 隔离配对使用实际签发的产品二进制。CLI 客户端不继承数据库、管道或服务端授权。
use super::{Operator, Queue, ResearchFixture, WAIT, admitted, binary, unique_command};
use crate::{Stage, backtest_preparation, preparation_fixture, required, sha256};
use onlyalpha_json::{Value, compact_text, encode_record, json, parse_record};
use reqwest::Client;
use std::{
    io::Write,
    net::SocketAddr,
    process::{Command, Output},
    time::Duration,
};
use tokio::{io::AsyncReadExt, net::TcpListener, time::timeout};

const OWNER: &str = "onlyalpha-storage-operator";
const LIMIT: usize = 1 << 20;
struct Api {
    address: SocketAddr,
    client: Client,
    writer: String,
    reader: String,
    other: String,
    restricted: String,
}
fn string(v: &Value) -> &str {
    v.as_str().expect("精确文本缺失")
}

impl Api {
    async fn serve(source: &Value) -> (Self, Operator) {
        let fresh = || unique_command().as_str().to_owned();
        let (writer, reader, other, restricted) = (fresh(), fresh(), fresh(), fresh());
        let grant = |token: &str, subject: &str, access: &str| json!({"token_sha256":sha256(token.as_bytes()),"subject":subject,"access":access});
        let mut grants = json!([
            grant(&writer, OWNER, "operate"),
            grant(&reader, OWNER, "observe"),
            grant(&other, "another-operator", "operate"),
            grant(&restricted, OWNER, "operate")
        ]);
        for i in 0..3 {
            grants[i]["research_sources"] = json!([source]);
        }
        grants[3]["research_sources"] = json!(["b".repeat(64)]);
        let (host, address) = Operator::http(&binary("A"), &grants).await;
        assert!(address.ip().is_loopback() && address.port() != 0);
        assert!(TcpListener::bind(address).await.is_err());
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .timeout(WAIT * 6)
            .build()
            .unwrap();
        (
            Self {
                address,
                writer,
                reader,
                other,
                restricted,
                client,
            },
            host,
        )
    }
    async fn call(&self, token: &str, path: &str, body: Option<&Value>, status: u16) -> Value {
        let url = format!("http://{}/v1/{path}", self.address);
        let request = match body {
            Some(body) => self
                .client
                .post(&url)
                .header("Content-Type", "application/json")
                .body(encode_record(body, LIMIT).unwrap()),
            None => self.client.get(&url),
        };
        let response = request.bearer_auth(token).send().await.unwrap();
        let actual = response.status().as_u16();
        assert_eq!(response.headers()["content-type"], "application/json");
        let bytes = response.bytes().await.unwrap();
        let v = parse_record(&bytes, 16 << 20).unwrap();
        assert_eq!(actual, status, "{path} {:?}", v["code"]);
        if status != 200 {
            assert_eq!(v.as_object().unwrap().len(), 1);
        }
        v
    }
    async fn get(&self, path: &str) -> Value {
        self.call(&self.reader, path, None, 200).await
    }
    async fn post(&self, path: &str, v: &Value) -> Value {
        self.call(&self.writer, path, Some(v), 200).await
    }
    async fn published(&self, base: &str) -> Value {
        timeout(WAIT * 10, async {
            loop {
                let status = self.get(base).await;
                if status["terminal"] == true {
                    assert_eq!(status["state"], "COMPLETED");
                    assert_eq!(status["attempt_state"], "SUCCEEDED");
                    assert_eq!(status["attempt_number"], "1");
                    return status;
                }
                assert!(status["publication_fingerprint"].is_null());
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        })
        .await
        .expect("等待正式发布超时")
    }
    async fn cli(address: SocketAddr, token: &str, args: &[&str]) -> Output {
        let mut command = Command::new(binary("A"));
        command
            .env_clear()
            .env("ONLYALPHA_API_URL", format!("http://{address}"))
            .env("ONLYALPHA_API_TOKEN", token)
            .arg("backtest")
            .args(args);
        tokio::task::spawn_blocking(move || command.output().unwrap())
            .await
            .unwrap()
    }
    async fn reject_late_cancel(&self, path: &str, id: &Value) {
        let body = json!({"command_id":id});
        self.call(&self.reader, path, Some(&body), 403).await;
        self.call(&self.other, path, Some(&body), 403).await;
        let reply = self.call(&self.writer, path, Some(&body), 409).await;
        assert_eq!(reply["code"], "CONFLICT");
    }
    async fn research(&self, mut record: Value) -> String {
        let factor = json!({"parameters":record["parameters"],
            "factor_confirmation_command_id":record["factor_confirmation_command_id"],
            "factor_publication_command_id":record["factor_publication_command_id"]});
        let cert = self
            .call(&self.reader, "factors/validate", Some(&factor), 200)
            .await;
        assert_eq!(string(&cert["factor_revision_fingerprint"]).len(), 64);
        self.call(&self.other, "factors/validate", Some(&factor), 403)
            .await;
        for key in ["observations_start_ns", "observations_end_ns"] {
            record[key] = record[key].to_string().into();
        }
        let scope = &mut record["source_scope"];
        for key in ["start_ns", "end_ns"] {
            scope[key] = scope[key].to_string().into();
        }
        scope["bar_construction_json"] = compact_text(&scope["bar_construction"]).into();
        for key in [
            "bar_construction",
            "first_sequence",
            "last_sequence",
            "data_kind",
        ] {
            scope.as_object_mut().unwrap().remove(key).unwrap();
        }
        self.call(
            &self.restricted,
            "research/preparations",
            Some(&record),
            403,
        )
        .await;
        let prepared = self.post("research/preparations", &record).await;
        let path = format!(
            "research/preparations/{}",
            string(&record["preparation_command_id"])
        );
        self.call(&self.restricted, &path, None, 403).await;
        let mut other_scope = record.clone();
        other_scope["source_revision_fingerprint"] = "b".repeat(64).into();
        assert_ne!(
            other_scope["source_revision_fingerprint"],
            record["source_revision_fingerprint"]
        );
        for route in [
            "research/novelty/lookup",
            "research/preparations",
            "research",
        ] {
            self.call(&self.restricted, route, Some(&other_scope), 403)
                .await;
        }
        let recovered = self.get(&path).await;
        assert_eq!(recovered["state"], "READY");
        assert_eq!(recovered["command_id"], record["command_id"]);
        assert_eq!(
            recovered["dataset_snapshot_fingerprint"],
            prepared["dataset_snapshot_fingerprint"]
        );
        assert_eq!(string(&prepared["dataset_snapshot_fingerprint"]).len(), 64);
        let decision = self.post("research/novelty", &record).await;
        assert_eq!(decision["outcome"], "ADMIT");
        assert_eq!(
            decision,
            self.call(&self.reader, "research/novelty/lookup", Some(&record), 200)
                .await
        );
        self.call(&self.reader, "research", Some(&record), 403)
            .await;
        let receipt = self.post("research", &record).await;
        admitted("RESEARCH", &receipt);
        let run = string(&receipt["run_id"]);
        let path = format!("research/{run}");
        let status = self.published(&path).await;
        self.reject_late_cancel("research/cancellations", &record["command_id"])
            .await;
        self.call(&self.restricted, &path, None, 403).await;
        self.call(
            &self.restricted,
            &format!("research/submissions/{}", string(&record["command_id"])),
            None,
            403,
        )
        .await;
        assert_eq!(self.post("research", &record).await, receipt);
        assert_eq!(
            self.get(&format!(
                "research/submissions/{}",
                string(&record["command_id"])
            ))
            .await["receipt"],
            receipt
        );
        let pin = string(&status["publication_fingerprint"]);
        for key in [
            "calculation_values",
            "statistics",
            "research_report",
            "causal_evidence",
        ] {
            let url = format!("{path}/publications/{pin}/{key}");
            self.call(&self.other, &url, None, 403).await;
            self.call(&self.restricted, &url, None, 403).await;
            let member = self.get(&url).await;
            assert_eq!(member["attempt_id"], status["attempt_id"]);
            assert_eq!(member["publication_fingerprint"], pin);
            let raw = string(&member["content"]);
            assert!(parse_record(raw.as_bytes(), 16 << 20).is_ok());
        }
        run.into()
    }

    async fn lost_reply(&self, data: &Value, id: &str) -> Value {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let file = std::env::temp_dir().join(format!("onlyalpha-{id}.json"));
        std::fs::File::create_new(&file)
            .unwrap()
            .write_all(&encode_record(data, LIMIT).unwrap())
            .unwrap();
        let args = ["--request", file.to_str().unwrap(), "--submission-id", id];
        let proxy = async {
            let (mut peer, _) = listener.accept().await.unwrap();
            let mut headers = Vec::new();
            while !headers.ends_with(b"\r\n\r\n") {
                assert!(headers.len() < 8192);
                headers.push(peer.read_u8().await.unwrap());
            }
            let headers = String::from_utf8(headers).unwrap();
            assert!(headers.starts_with("POST /v1/backtests HTTP/1.1\r\n"));
            let mut lines = headers.lines().filter_map(|s| s.split_once(": "));
            let n = lines
                .clone()
                .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                .unwrap()
                .1
                .parse::<usize>()
                .unwrap();
            assert!(n <= LIMIT);
            let auth = lines
                .find(|(k, _)| k.eq_ignore_ascii_case("authorization"))
                .unwrap()
                .1
                .strip_prefix("Bearer ")
                .unwrap();
            assert!(auth == self.writer);
            let mut raw = vec![0; n];
            peer.read_exact(&mut raw).await.unwrap();
            let body = parse_record(&raw, LIMIT).unwrap();
            assert_eq!(body["command_id"], id);
            // 读全真实后端的确认成功响应后断开，不回传状态行或 Run。
            let receipt = self.call(auth, "backtests", Some(&body), 200).await;
            assert_eq!(receipt["command_id"], id);
            drop(peer);
            receipt
        };
        let (out, receipt) = timeout(WAIT * 5, async {
            tokio::join!(Self::cli(addr, &self.writer, &args), proxy)
        })
        .await
        .unwrap();
        std::fs::remove_file(file).unwrap();
        assert!(
            timeout(Duration::from_millis(150), listener.accept())
                .await
                .is_err(),
            "CLI 重发确认"
        );
        failed(&out, id, "OUTCOME_UNKNOWN");
        assert!(!String::from_utf8_lossy(&out.stderr).contains(string(&receipt["run_id"])));
        receipt
    }

    async fn backtest(&self, prep: &Value, queue: &Queue, research: &str) {
        let id = string(&prep["command_id"]);
        let original = format!("backtests/submissions/{id}");
        // 单独取消未推进的准备，核对重放并确认不会产生 Run。
        let mut pending = prep.clone();
        pending["preparation_command_id"] = unique_command().as_str().into();
        pending["command_id"] = unique_command().as_str().into();
        let cancel = json!({"preparation_command_id":pending["preparation_command_id"],"command_id":pending["command_id"],
            "cancellation_command_id":unique_command().as_str()});
        assert_eq!(
            self.post("backtests/preparations", &pending).await["state"],
            "ACCEPTED"
        );
        let route = "backtests/preparations/cancellations";
        self.call(&self.reader, route, Some(&cancel), 403).await;
        self.call(&self.other, route, Some(&cancel), 403).await;
        let cancelled = self.post(route, &cancel).await;
        assert_eq!(cancelled["state"], "CANCELLED");
        assert!(cancelled["run_id"].is_null());
        assert_eq!(self.post(route, &cancel).await, cancelled);
        let start = self.post("backtests/preparations", prep).await;
        assert_eq!(start["state"], "ACCEPTED");
        let ready = self.post("backtests/preparations/advance", prep).await;
        assert_eq!(ready["state"], "READY");
        assert_eq!(
            self.post("backtests/preparations/advance", prep).await,
            ready
        );
        assert_eq!(
            self.call(
                &self.reader,
                "backtests/preparations/lookup",
                Some(prep),
                200
            )
            .await,
            ready
        );
        queue
            .verify_all(&[("RESEARCH", research, "COMPLETED")])
            .await;
        let args = ["--lookup-submission-id", id];
        let lookup = || Self::cli(self.address, &self.reader, &args);
        assert_eq!(self.post("backtests/preparations", prep).await, ready);
        let (mut client, driver) = crate::isolated_config()
            .connect(tokio_postgres::NoTls)
            .await
            .unwrap();
        let driver = tokio::spawn(driver);
        let tx = client.transaction().await.unwrap();
        tx.query_one("SELECT pg_advisory_xact_lock(hashtextextended('onlyalpha.product-command:' || $1::text, 0))",&[&id]).await.unwrap();
        failed(&lookup().await, id, "UNRESOLVED");
        tx.rollback().await.unwrap();
        drop(client);
        driver.await.unwrap().unwrap();
        failed(&lookup().await, id, "NOT_ACCEPTED");
        failed(
            &Self::cli(self.address, &self.other, &args).await,
            id,
            "DENIED",
        );
        let data = json!({"market":"BINANCE_SPOT","preparation_command_id":prep["preparation_command_id"],"preparation_fingerprint":ready["preparation_fingerprint"]});
        let mut body = data.clone();
        body["command_id"] = id.into();
        self.call(&self.reader, "backtests", Some(&body), 403).await;
        self.call(&self.other, "backtests", Some(&body), 403).await;
        let receipt = self.lost_reply(&data, id).await;
        admitted("BACKTEST", &receipt);
        let run = string(&receipt["run_id"]);
        let url = format!("backtests/{run}");
        let found = lookup().await;
        if !found.status.success() {
            assert_eq!(found.status.code(), Some(1));
            let diagnostic = String::from_utf8_lossy(&found.stderr);
            assert!(
                diagnostic.contains(run)
                    && diagnostic.contains(id)
                    && found.stdout.is_empty()
                    && (diagnostic.starts_with("QUEUED ") || diagnostic.starts_with("RUNNING ")),
                "{diagnostic}"
            );
        }
        assert_eq!(self.get(&original).await["receipt"], receipt);
        let confirmed = self
            .call(
                &self.reader,
                "backtests/preparations/lookup",
                Some(prep),
                200,
            )
            .await;
        assert_eq!(confirmed["state"], "RUN_ACCEPTED");
        assert_eq!(confirmed["run_id"], run);
        // 用户明确用同一提交身份及意图再次确认。完整客户端应等到原 Run 发布。
        let file = std::env::temp_dir().join(format!("onlyalpha-confirm-{id}.json"));
        std::fs::File::create_new(&file)
            .unwrap()
            .write_all(&encode_record(&data, LIMIT).unwrap())
            .unwrap();
        let confirmed = Self::cli(
            self.address,
            &self.writer,
            &["--request", file.to_str().unwrap(), "--submission-id", id],
        )
        .await;
        std::fs::remove_file(file).unwrap();
        assert_eq!(confirmed.status.code(), Some(0));
        assert_eq!(self.post("backtests", &body).await, receipt);
        body["preparation_fingerprint"] = "e".repeat(64).into();
        self.call(&self.writer, "backtests", Some(&body), 409).await;
        let state = self.published(&url).await;
        self.reject_late_cancel("backtests/cancellations", &prep["command_id"])
            .await;
        let pin = string(&state["publication_fingerprint"]);
        let path = format!("{url}/publications/{pin}/statistics");
        self.call(&self.other, &path, None, 403).await;
        self.call(&self.other, &original, None, 403).await;
        self.call(&self.reader, &path.replace(pin, &"0".repeat(64)), None, 409)
            .await;
        let result = self.get(&path).await;
        assert_eq!(
            result["strategy_revision_fingerprint"],
            prep["strategy_revision_fingerprint"]
        );
        assert_eq!(
            result["specification_fingerprint"],
            receipt["specification_fingerprint"]
        );
        assert_eq!(
            result["release_manifest_fingerprint"],
            prep["release_manifest_fingerprint"]
        );
        for key in [
            "market_data_revision_fingerprint",
            "start_ns",
            "end_ns",
            "instrument_id",
        ] {
            assert_eq!(result[key], prep["source"][key]);
        }
        assert_eq!(result["trade_count"], "523");
        assert_eq!(result["bar_count"], "1440");
        assert_eq!(result["initial_cash"], "10000.00000000");
        assert_eq!(result["initial_equity"], "10000.00000000");
        assert_eq!(result["final_cash"], "9022.17268635");
        assert_eq!(result["final_equity"], "9619.13588635");
        assert_eq!(result["fees"]["USDT"], "316.77644797");
        assert_eq!(result["net_pnl"], "-380.86411365");
        assert_eq!(result["maximum_drawdown"], "-0.03811135");
        assert_eq!(result["margin"], "NOT_APPLICABLE");
        assert_eq!(result["funding"], "NOT_APPLICABLE");
        if found.status.success() {
            assert!(found.stderr.is_empty());
            assert_eq!(found.stdout, confirmed.stdout);
        }
        for out in [
            confirmed,
            lookup().await,
            Self::cli(self.address, &self.reader, &["--run-id", run]).await,
        ] {
            assert_eq!(
                out.status.code(),
                Some(0),
                "{:?}",
                String::from_utf8_lossy(&out.stderr)
            );
            assert!(out.stderr.is_empty());
            assert_eq!(
                out.stdout,
                format!("{}\n", compact_text(&result)).as_bytes()
            );
        }
        queue
            .verify_all(&[
                ("RESEARCH", research, "COMPLETED"),
                ("BACKTEST", run, "COMPLETED"),
            ])
            .await;
    }
}

fn failed(out: &Output, id: &str, code: &str) {
    assert_eq!(out.status.code(), Some(1));
    let text = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.stdout.is_empty() && text.contains(code) && text.contains(id),
        "{text}"
    );
}

#[tokio::test]
async fn storage_http_research_and_backtest() {
    let queue = Queue::open().await;
    let research = ResearchFixture::new().await.request();
    let origin = backtest_preparation::private_strategy(&binary("A"), OWNER).await;
    let fixture = preparation_fixture();
    let mut source = fixture["sources"]["recorded_a"].clone();
    for key in ["kind", "bar_semantic"] {
        source.as_object_mut().unwrap().remove(key).unwrap();
    }
    for key in ["start_ns", "end_ns"] {
        source[key] = source[key].to_string().into();
    }
    let request = json!({"preparation_command_id":unique_command().as_str(),"command_id":unique_command().as_str(),
        "market":"BINANCE_SPOT","strategy_id":origin["strategy_id"],"strategy_revision_fingerprint":origin["strategy_revision_fingerprint"],
        "source":source,"release_manifest_fingerprint":fixture["release_a"],
        "expected_active_generation":required("ONLYALPHA_STORAGE_TEST_RUNTIME_GENERATION")});
    let (api, host) = Api::serve(&research["source_revision_fingerprint"]).await;
    let _stage = Stage::start("verify");
    let run = api.research(research).await;
    api.backtest(&request, &queue, &run).await;
    host.shutdown_http().await;
    queue.close().await;
}
