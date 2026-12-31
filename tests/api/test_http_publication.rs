// Linux 隔离配对使用实际签发的产品二进制。CLI 客户端不继承数据库、管道或服务端授权。
use super::{
    GenerationRestore, Operator, Queue, ResearchFixture, RunCommandKind, WAIT, admitted, binary,
    table_for, unique_command,
};
use crate::{
    Stage, backtest_preparation, preparation_fixture, required, research_day,
    research_novelty::{research_pins, single_source},
    runtime_generation::descriptor,
    sha256,
};
use onlyalpha_json::{Value, compact_text, encode_record, json, parse_record};
use reqwest::Client;
use std::{
    collections::BTreeMap,
    io::Write,
    net::SocketAddr,
    process::{Command, Output},
    time::Duration,
};
use tokio::{io::AsyncReadExt, net::TcpListener, time::timeout};

#[path = "../mcp/test_mcp_publication.rs"]
mod mcp;
#[path = "../support/storage/minute_economics.rs"]
mod minute_economics;
#[path = "../support/storage/research_binding.rs"]
mod research_binding;
#[path = "../support/storage/restart.rs"]
mod restart;

const OWNER: &str = "onlyalpha-storage-operator";
const LIMIT: usize = 1 << 20;

struct Study {
    record: Value,
    prepared: Value,
    receipt: Value,
    status: Value,
    members: BTreeMap<&'static str, Value>,
}

impl Study {
    fn run(&self) -> &str {
        string(&self.receipt["run_id"])
    }
}

struct Api {
    slot: &'static str,
    generation: String,
    worker: String,
    address: SocketAddr,
    client: Client,
    writer: String,
    reader: String,
    other: String,
    restricted: String,
    agents: mcp::Agents,
}
fn string(v: &Value) -> &str {
    v.as_str().expect("精确文本缺失")
}

impl Api {
    async fn serve(
        slot: &'static str,
        generation: &str,
        research: &[ResearchFixture],
    ) -> (Self, Operator) {
        let fresh = || unique_command().as_str().to_owned();
        let (writer, reader, other, restricted) = (fresh(), fresh(), fresh(), fresh());
        let grant = |token: &str, subject: &str, access: &str| json!({"token_sha256":sha256(token.as_bytes()),"subject":subject,"access":access,"mcp":true});
        let mut grants = json!([
            grant(&writer, OWNER, "operate"),
            grant(&reader, OWNER, "observe"),
            grant(&other, "another-operator", "operate"),
            grant(&restricted, OWNER, "operate")
        ]);
        let sources = research
            .iter()
            .flat_map(ResearchFixture::source_revisions)
            .collect::<std::collections::BTreeSet<_>>();
        for i in 0..3 {
            grants[i]["research_sources"] = json!(sources);
        }
        grants[3]["research_sources"] = json!(["b".repeat(64)]);
        let (host, address, worker) = Operator::http(&binary(slot), &grants, generation).await;
        assert!(address.ip().is_loopback() && address.port() != 0);
        assert!(TcpListener::bind(address).await.is_err());
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .timeout(WAIT * 6)
            .build()
            .unwrap();
        let agents = mcp::Agents::connect(address, &writer, &reader, &other, &restricted).await;
        (
            Self {
                slot,
                generation: generation.into(),
                worker,
                address,
                writer,
                reader,
                other,
                restricted,
                client,
                agents,
            },
            host,
        )
    }
    async fn call(&self, token: &str, path: &str, body: Option<&Value>, status: u16) -> Value {
        Self::request(&self.client, self.address, token, path, body, status).await
    }
    async fn request(
        client: &Client,
        address: SocketAddr,
        token: &str,
        path: &str,
        body: Option<&Value>,
        status: u16,
    ) -> Value {
        let url = format!("http://{address}/v1/{path}");
        let request = match body {
            Some(body) => client
                .post(&url)
                .header("Content-Type", "application/json")
                .body(encode_record(body, LIMIT).unwrap()),
            None => client.get(&url),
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
    async fn cli(&self, address: SocketAddr, token: &str, args: &[&str]) -> Output {
        Self::cli_for(self.slot, address, token, args).await
    }
    async fn cli_for(slot: &str, address: SocketAddr, token: &str, args: &[&str]) -> Output {
        let mut command = Command::new(binary(slot));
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
    async fn prepare_research(&self, fixture: &ResearchFixture) -> (Value, Value) {
        let mut record = fixture.request();
        let factor = json!({"parameters":record["parameters"],
            "factor_confirmation_command_id":record["factor_confirmation_command_id"],
            "factor_publication_command_id":record["factor_publication_command_id"]});
        let cert = self
            .call(&self.reader, "factors/validate", Some(&factor), 200)
            .await;
        assert_eq!(string(&cert["factor_revision_fingerprint"]).len(), 64);
        assert_eq!(record["parameters"], json!({}));
        assert_eq!(cert, fixture.ready);
        self.call(&self.other, "factors/validate", Some(&factor), 403)
            .await;
        let mut unbound = factor.clone();
        unbound["parameters"] = json!({"window":{"integer":"3"}});
        assert_eq!(
            self.call(&self.reader, "factors/validate", Some(&unbound), 400)
                .await,
            json!({"code":"INVALID"})
        );
        self.agents.reject_factor_parameters(&unbound).await;
        for key in ["observations_start_ns", "observations_end_ns"] {
            record[key] = record[key].to_string().into();
        }
        for source in record["sources"].as_array_mut().unwrap() {
            let scope = &mut source["source_scope"];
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
        other_scope["sources"][0]["source_revision_fingerprint"] = "b".repeat(64).into();
        assert_ne!(
            other_scope["sources"][0]["source_revision_fingerprint"],
            record["sources"][0]["source_revision_fingerprint"]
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
        self.agents
            .research_preparation(&factor, &cert, &record, &prepared, &recovered, &decision)
            .await;
        (record, prepared)
    }
    async fn research(
        &self,
        fixture: &ResearchFixture,
        installed: &Value,
        queue: &mut Queue,
    ) -> Study {
        let (record, prepared) = self.prepare_research(fixture).await;
        let receipt = self.admit_research_across_transports(&record).await;
        assert_eq!(receipt["command_id"], record["command_id"]);
        admitted("RESEARCH", &receipt);
        let run = string(&receipt["run_id"]);
        let path = format!("research/{run}");
        let status = self.published(&path).await;
        self.verify_attempt(queue, "RESEARCH", &receipt, &status, "SUCCEEDED")
            .await;
        self.call(
            &self.restricted,
            "research/cancellations",
            Some(&json!({"command_id":record["command_id"]})),
            403,
        )
        .await;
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
        let reader = self.reopen_publication(&receipt, &status).await;
        let wrong = "0".repeat(64);
        assert_ne!(pin, wrong);
        let wrong_url = format!("{path}/publications/{wrong}/statistics");
        assert_eq!(
            self.call(&self.reader, &wrong_url, None, 409).await,
            json!({"code":"MISMATCH"})
        );
        self.agents.reject_research_pin(&reader, run, &wrong).await;
        let mut members = json!({});
        let mut originals = BTreeMap::new();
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
            self.agents
                .research_member(&reader, run, pin, key, &member)
                .await;
            assert_eq!(member["run_id"], run);
            assert_eq!(member["kind"], "RESEARCH");
            assert_eq!(member["key"], key);
            assert_eq!(member["attempt_id"], status["attempt_id"]);
            assert_eq!(member["publication_fingerprint"], pin);
            let raw = string(&member["content"]);
            members[key] = parse_record(raw.as_bytes(), 16 << 20).unwrap();
            assert!(onlyalpha_json::compact_matches(
                &members[key],
                raw.as_bytes()
            ));
            originals.insert(key, member);
        }
        reader.close().await;
        if self.slot == "A" {
            // HTTP 和 MCP 已逐件核对原文。另以独立读者查回对外报告未展开的冻结绑定。
            let id = crate::CommandId::parse(run).unwrap();
            let publication =
                onlyalpha::publication::read(&crate::subject(), RunCommandKind::Research, &id)
                    .await
                    .unwrap();
            assert_eq!(publication.fingerprint(), pin);
            assert_eq!(
                publication.attempt().as_str(),
                string(&status["attempt_id"])
            );
            research_day::assert_day(
                fixture.day.as_ref().expect("缺少原市场的整日封存"),
                &publication,
                &members,
                &record,
                &prepared,
                &fixture.ready,
                installed,
            );
        }
        Study {
            record,
            prepared,
            receipt,
            status,
            members: originals,
        }
    }

    async fn verify_markets(&self, studies: &[Study]) {
        let [spot, usdm] = studies else {
            panic!("整日研究应分别发布现货和永续")
        };
        let spot_source = single_source(&spot.record);
        let usdm_source = single_source(&usdm.record);
        assert_eq!(spot_source["source_scope"]["market"], "SPOT");
        assert_eq!(usdm_source["source_scope"]["market"], "USDM");
        for key in [
            "factor_confirmation_command_id",
            "factor_publication_command_id",
            "parameters",
            "runtime_generation_fingerprint",
            "forecast_bars",
            "sampling",
            "observations_start_ns",
            "observations_end_ns",
        ] {
            assert_eq!(spot.record[key], usdm.record[key], "{key}");
        }
        for key in ["command_id", "preparation_command_id"] {
            assert_ne!(spot.record[key], usdm.record[key], "{key}");
        }
        assert_ne!(
            spot_source["source_revision_fingerprint"],
            usdm_source["source_revision_fingerprint"]
        );
        for key in ["dataset_snapshot_fingerprint", "dataset_axis_fingerprint"] {
            assert_ne!(spot.prepared[key], usdm.prepared[key], "{key}");
        }
        assert_ne!(spot.run(), usdm.run());
        for key in ["attempt_id", "publication_fingerprint"] {
            assert_ne!(spot.status[key], usdm.status[key], "{key}");
        }
        // 两个来源都已获权，仍不能在原准备与创建命令上交换市场。
        for (original, replacement) in [(spot, usdm), (usdm, spot)] {
            let mut swapped = original.record.clone();
            swapped["sources"] = replacement.record["sources"].clone();
            assert_eq!(
                self.call(&self.writer, "research", Some(&swapped), 409)
                    .await,
                json!({"code":"CONFLICT"})
            );
            self.agents.reject_research_conflict(&swapped).await;
            let mut window = original.record.clone();
            let start = string(&window["observations_start_ns"])
                .parse::<i64>()
                .unwrap();
            window["observations_start_ns"] = (start + 120_000_000_000).to_string().into();
            let mut factor = original.record.clone();
            factor["factor_publication_command_id"] = unique_command().as_str().into();
            for changed in [window, factor] {
                assert_eq!(
                    self.call(&self.writer, "research", Some(&changed), 409)
                        .await,
                    json!({"code":"CONFLICT"})
                );
                self.agents.reject_research_conflict(&changed).await;
            }
            assert_eq!(
                self.post("research", &original.record).await,
                original.receipt
            );
        }
    }

    // 与 HTTP 独立地核对宿主、冻结绑定、唯一尝试和实际发布，防止把准备或排队取消计为在途取消。
    async fn verify_attempt(
        &self,
        queue: &mut Queue,
        kind: &str,
        receipt: &Value,
        status: &Value,
        expected: &str,
    ) {
        self.verify_attempt_for(&self.worker, queue, kind, receipt, status, expected)
            .await;
    }

    async fn verify_attempt_for(
        &self,
        worker: &str,
        queue: &mut Queue,
        kind: &str,
        receipt: &Value,
        status: &Value,
        expected: &str,
    ) {
        let run = string(&receipt["run_id"]);
        assert_eq!(status["run_id"], run);
        assert_eq!(status["kind"], kind);
        assert_eq!(status["attempt_state"], expected);
        assert_eq!(status["attempt_number"], "1");
        let table = table_for(kind);
        let tx = queue.client.transaction().await.unwrap();
        tx.batch_execute("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
            .await
            .unwrap();
        let attempt = tx
            .query_one(
                &format!(
                    "SELECT a.attempt_id::text,a.worker_instance_id::text,a.attempt_number,a.state,
                a.finished_at IS NOT NULL,r.state,r.cancel_requested_at IS NOT NULL
             FROM public.{table} r JOIN public.{table}_attempt a USING(run_id)
             WHERE r.run_id=$1::text::uuid"
                ),
                &[&run],
            )
            .await
            .unwrap();
        assert_eq!(status["attempt_id"], attempt.get::<_, &str>(0));
        assert_eq!(worker, attempt.get::<_, &str>(1));
        assert_eq!(attempt.get::<_, i32>(2), 1);
        assert_eq!(attempt.get::<_, &str>(3), expected);
        assert_eq!(attempt.get::<_, bool>(4), expected != "ACTIVE");
        assert_eq!(status["state"], attempt.get::<_, &str>(5));
        assert_eq!(
            attempt.get::<_, bool>(6),
            matches!(expected, "CANCELLED" | "EXPIRED")
        );
        if expected == "EXPIRED" {
            assert_eq!(status["state"], "CANCELLED");
        }
        tx.batch_execute("SET LOCAL ROLE onlyalpha_job_reader")
            .await
            .unwrap();
        let binding=tx.query_one(
            "SELECT b.payload::jsonb->>'runtime_generation',b.specification_fingerprint,
                    p.publication_fingerprint,p.attempt_id::text,p.worker_id::text,
                    (SELECT count(*) FROM public.job_result_member m
                     WHERE m.job_kind=b.job_kind AND m.run_id=b.run_id AND m.block_index=0),
                    NOT EXISTS (
                        SELECT 1 FROM public.job_result_member m
                        WHERE m.job_kind=b.job_kind AND m.run_id=b.run_id
                        GROUP BY m.member_key
                        HAVING min(m.block_index)<>0 OR min(m.block_count)<>max(m.block_count)
                           OR max(m.block_index)<>max(m.block_count)
                           OR count(*)<>1::bigint+max(m.block_count)
                    )
             FROM public.job_frozen_binding b LEFT JOIN public.job_publication p USING(job_kind,run_id)
             WHERE b.job_kind=$1 AND b.run_id=$2::text::uuid",&[&kind,&run]).await.unwrap();
        tx.rollback().await.unwrap();
        // 0103 每个成员有且仅有一条 0 号记录。主键保证块序号唯一，还需逐件检查区间完整。
        assert!(binding.get::<_, bool>(6), "结果成员的分块目录或序号不完整");
        assert_eq!(self.generation, binding.get::<_, &str>(0));
        assert_eq!(
            receipt["specification_fingerprint"],
            binding.get::<_, &str>(1)
        );
        if expected == "SUCCEEDED" {
            assert_eq!(status["publication_fingerprint"], binding.get::<_, &str>(2));
            assert_eq!(status["attempt_id"], binding.get::<_, &str>(3));
            assert_eq!(worker, binding.get::<_, &str>(4));
            assert_eq!(binding.get::<_, i64>(5), 4);
        } else {
            assert!(status["publication_fingerprint"].is_null());
            assert!(binding.get::<_, Option<&str>>(2).is_none());
            assert_eq!(binding.get::<_, i64>(5), 0);
        }
    }

    async fn cancel_run(
        &self,
        host: &mut Operator,
        queue: &mut Queue,
        job: RunCommandKind,
        body: &Value,
    ) -> String {
        let (kind, base) = match job {
            RunCommandKind::Research => ("RESEARCH", "research"),
            RunCommandKind::Backtest => ("BACKTEST", "backtests"),
        };
        let submit = async {
            match job {
                RunCommandKind::Research => (self.post(base, body).await, None),
                RunCommandKind::Backtest => {
                    let pending = self.submit_mcp("admit_backtest", body).await;
                    let receipt = self.recover_mcp_backtest(&body["command_id"]).await;
                    (receipt, Some(pending))
                }
            }
        };
        // 在提交前开始观察计算子进程。只延迟其输入 EOF，不改写派发帧、不干预终态。
        let (held, (receipt, pending)) = tokio::join!(biased; host.hold_compute_eof(job), submit);
        admitted(kind, &receipt);
        assert_eq!(receipt["command_id"], body["command_id"]);
        let run = string(&receipt["run_id"]);
        let path = format!("{base}/{run}");
        let active = self.get(&path).await;
        assert_eq!(active["state"], "RUNNING");
        assert_eq!(active["terminal"], false);
        assert_eq!(active["cancel_requested"], false);
        let route = format!("{base}/cancellations");
        let cancel = json!({"command_id":receipt["command_id"]});
        self.call(&self.reader, &route, Some(&cancel), 403).await;
        self.call(&self.other, &route, Some(&cancel), 403).await;
        if job == RunCommandKind::Research {
            self.call(&self.restricted, &route, Some(&cancel), 403)
                .await;
            assert_eq!(self.get(&path).await, active);
        }
        self.verify_attempt(queue, kind, &receipt, &active, "ACTIVE")
            .await;
        let pending = match pending {
            Some(initial) => initial,
            None => self.submit_mcp("admit_research", body).await,
        };
        self.abandon_mcp_reply(pending, job, &receipt, &active)
            .await;
        if job == RunCommandKind::Backtest {
            assert_eq!(self.post(base, body).await, receipt);
        }
        assert_eq!(self.get(&path).await, active);
        self.verify_attempt(queue, kind, &receipt, &active, "ACTIVE")
            .await;

        let reply = self.post(&route, &cancel).await;
        assert_eq!(
            reply,
            json!({"command_id":receipt["command_id"],"cancellation_recorded":true})
        );
        drop(held);
        let final_status = timeout(WAIT, async {
            loop {
                let status = self.get(&path).await;
                assert_eq!(status["attempt_id"], active["attempt_id"]);
                assert_eq!(status["cancel_requested"], true);
                assert!(status["publication_fingerprint"].is_null());
                if status["terminal"] == true {
                    assert_eq!(status["state"], "CANCELLED");
                    break status;
                }
                assert_eq!(status["state"], "CANCEL_REQUESTED");
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .expect("已接收的在途取消未收敛");
        assert_eq!(self.post(&route, &cancel).await, reply);
        assert_eq!(self.get(&path).await, final_status);
        self.agents.cancelled(job, &final_status).await;
        let lookup = format!("{base}/submissions/{}", string(&receipt["command_id"]));
        assert_eq!(self.get(&lookup).await["receipt"], receipt);
        let member = format!("{path}/publications/{}/statistics", "0".repeat(64));
        assert_eq!(
            self.call(&self.reader, &member, None, 409).await["code"],
            "MISSING_EVIDENCE"
        );
        if job == RunCommandKind::Backtest {
            failed(
                &self
                    .cli(self.address, &self.reader, &["--run-id", run])
                    .await,
                run,
                "CANCELLED",
            );
        }
        self.verify_attempt(queue, kind, &receipt, &final_status, "CANCELLED")
            .await;
        run.to_owned()
    }

    async fn submit_cli(&self, body: &Value) -> Output {
        let id = string(&body["command_id"]);
        let mut data = body.clone();
        data.as_object_mut().unwrap().remove("command_id").unwrap();
        let file = std::env::temp_dir().join(format!("onlyalpha-confirm-{id}.json"));
        std::fs::File::create_new(&file)
            .unwrap()
            .write_all(&encode_record(&data, LIMIT).unwrap())
            .unwrap();
        let out = self
            .cli(
                self.address,
                &self.writer,
                &["--request", file.to_str().unwrap(), "--submission-id", id],
            )
            .await;
        std::fs::remove_file(file).unwrap();
        out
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
            tokio::join!(self.cli(addr, &self.writer, &args), proxy)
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
        assert_eq!(
            out.stderr,
            format!("OUTCOME_UNKNOWN 提交 ID {id:?}\n").as_bytes()
        );
        receipt
    }

    async fn ready_backtest(&self, prep: &Value) -> Value {
        let start = self.post("backtests/preparations", prep).await;
        assert_eq!(start["state"], "ACCEPTED");
        self.agents.prepare_backtest(prep, &start).await;
        let ready = self.post("backtests/preparations/advance", prep).await;
        assert_eq!(ready["state"], "READY");
        self.agents.ready_backtest(prep, &ready).await;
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
        assert_eq!(self.post("backtests/preparations", prep).await, ready);
        let mut body = json!({"market":prep["market"],"command_id":prep["command_id"],"preparation_command_id":prep["preparation_command_id"],"preparation_fingerprint":ready["preparation_fingerprint"]});
        if let Some(profile) = prep.get("profile") {
            body["profile"] = profile.clone();
        }
        body
    }

    async fn backtest(&self, prep: &Value, queue: &mut Queue, research: &[Study]) -> String {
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
        let mut body = self.ready_backtest(prep).await;
        let mut expected = research
            .iter()
            .map(|study| ("RESEARCH", study.run(), "COMPLETED"))
            .collect::<Vec<_>>();
        queue.verify_all(&expected).await;
        let args = ["--lookup-submission-id", id];
        let lookup = || self.cli(self.address, &self.reader, &args);
        let (mut client, driver) = crate::isolated_config()
            .connect(tokio_postgres::NoTls)
            .await
            .unwrap();
        let driver = tokio::spawn(driver);
        let tx = client.transaction().await.unwrap();
        tx.query_one("SELECT pg_advisory_xact_lock(hashtextextended('onlyalpha.product-command:' || $1::text, 0))",&[&id]).await.unwrap();
        failed(&lookup().await, id, "UNRESOLVED");
        self.agents.submission_state(id, "UNRESOLVED").await;
        tx.rollback().await.unwrap();
        drop(client);
        driver.await.unwrap().unwrap();
        failed(&lookup().await, id, "NOT_ACCEPTED");
        self.agents.submission_state(id, "NOT_ACCEPTED").await;
        failed(
            &self.cli(self.address, &self.other, &args).await,
            id,
            "DENIED",
        );
        let mut data = body.clone();
        data.as_object_mut().unwrap().remove("command_id").unwrap();
        self.call(&self.reader, "backtests", Some(&body), 403).await;
        self.call(&self.other, "backtests", Some(&body), 403).await;
        self.agents.reject_confirmation(&body).await;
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
        self.agents.recover_reply(id, &receipt).await;
        let outsider = self.cli(self.address, &self.other, &args).await;
        failed(&outsider, id, "DENIED");
        assert_eq!(
            outsider.stderr,
            format!("DENIED 提交 ID {id:?}\n").as_bytes()
        );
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
        let confirmed = self.submit_cli(&body).await;
        assert_eq!(confirmed.status.code(), Some(0));
        assert_eq!(self.post("backtests", &body).await, receipt);
        self.agents.confirm(&body, &receipt).await;
        body["preparation_fingerprint"] = "e".repeat(64).into();
        self.call(&self.writer, "backtests", Some(&body), 409).await;
        self.agents.reject_conflict(&body).await;
        let state = self.published(&url).await;
        self.verify_attempt(queue, "BACKTEST", &receipt, &state, "SUCCEEDED")
            .await;
        self.reject_late_cancel("backtests/cancellations", &prep["command_id"])
            .await;
        let pin = string(&state["publication_fingerprint"]);
        let path = format!("{url}/publications/{pin}/statistics");
        self.call(&self.other, &path, None, 403).await;
        self.call(&self.other, &original, None, 403).await;
        self.call(&self.reader, &path.replace(pin, &"0".repeat(64)), None, 409)
            .await;
        let result = self.get(&path).await;
        let reader = self.reopen_publication(&receipt, &state).await;
        self.agents.statistics(&reader, run, pin, &result).await;
        reader.close().await;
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
            self.cli(self.address, &self.reader, &["--run-id", run])
                .await,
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
        expected.push(("BACKTEST", run, "COMPLETED"));
        queue.verify_all(&expected).await;
        run.into()
    }
}

struct MinuteRun {
    receipt: Value,
    status: Value,
    statistics: Value,
    members: BTreeMap<&'static str, String>,
}

impl MinuteRun {
    fn run(&self) -> &str {
        string(&self.receipt["run_id"])
    }

    async fn publication(&self) -> onlyalpha::publication::Published {
        let id = crate::CommandId::parse(self.run()).unwrap();
        let publication =
            onlyalpha::publication::read(&crate::subject(), RunCommandKind::Backtest, &id)
                .await
                .unwrap();
        assert_eq!(
            publication.fingerprint(),
            string(&self.status["publication_fingerprint"])
        );
        assert_eq!(
            publication.attempt().as_str(),
            string(&self.status["attempt_id"])
        );
        assert_eq!(publication.binding()["scope"]["run_id"], self.run());
        assert_eq!(
            publication.binding()["command_id"],
            self.receipt["command_id"]
        );
        publication
    }

    fn digests(publication: &onlyalpha::publication::Published) -> BTreeMap<&'static str, String> {
        [
            "causal_evidence",
            "close_curve",
            "economic_result",
            "execution_facts",
        ]
        .into_iter()
        .map(|key| (key, sha256(publication.member(key).unwrap().as_bytes())))
        .collect()
    }
}

impl Api {
    fn minute_request(&self, origin: &Value, perpetual: bool) -> Value {
        let active = preparation_fixture();
        let mut source = active["sources"][if perpetual {
            "recorded_usdm"
        } else {
            "recorded_a"
        }]
        .clone();
        for key in ["kind", "bar_semantic"] {
            source.as_object_mut().unwrap().remove(key).unwrap();
        }
        for key in ["start_ns", "end_ns"] {
            source[key] = source[key].to_string().into();
        }
        let (market, profile, release) = if perpetual {
            (
                "BINANCE_USDM",
                "BTC_USDM_MINUTE_BACKTEST_V1",
                "release_minute_usdm",
            )
        } else {
            (
                "BINANCE_SPOT",
                "BTC_SPOT_MINUTE_BACKTEST_V1",
                "release_minute_spot",
            )
        };
        json!({"preparation_command_id":unique_command().as_str(),"command_id":unique_command().as_str(),
            "market":market,"profile":profile,"strategy_id":origin["strategy_id"],
            "strategy_revision_fingerprint":origin["strategy_revision_fingerprint"],"source":source,
            "release_manifest_fingerprint":active[release],"expected_active_generation":self.generation})
    }
    // 两个市场都用本人同一份 $close 发布。先核对研究，随后仍按原准备显式受理。
    async fn check_strategy_research(&self, prep: &Value, study: &Study, ready: &Value) {
        let strategy = json!({"strategy_id":prep["strategy_id"],
            "strategy_revision_fingerprint":prep["strategy_revision_fingerprint"]});
        let inspect = "strategies/inspect";
        self.call(&self.other, inspect, Some(&strategy), 403).await;
        let detail = self.call(&self.reader, inspect, Some(&strategy), 200).await;
        assert!(detail["parent_revision_fingerprint"].is_null());
        assert_eq!(detail["factors"].as_array().unwrap().len(), 1);
        let close = &detail["factors"][0];
        assert_eq!(close["alias"], "close");
        assert_eq!(close["effective_parameters_json"], "{}");
        assert_eq!(close["warmup_rows"], 0);
        for field in [
            "factor_id",
            "factor_revision_fingerprint",
            "parameters_fingerprint",
            "expression_sha256",
        ] {
            assert_eq!(close[field], ready[field], "{field}");
        }
        let mut query = strategy.clone();
        query["research"] = json!([{"alias":"close","run_id":study.run(),
            "publication_fingerprint":study.status["publication_fingerprint"]}]);
        let compare = "strategies/compare-research";
        let mut wrong = query.clone();
        wrong["research"][0]["publication_fingerprint"] = json!("0".repeat(64));
        assert_eq!(
            self.call(&self.reader, compare, Some(&wrong), 409).await,
            json!({"code":"MISMATCH"})
        );
        for token in [&self.other, &self.restricted] {
            assert_eq!(
                self.call(token, compare, Some(&query), 403).await,
                json!({"code":"DENIED"})
            );
        }
        let mut expected = strategy.clone();
        expected["all_matched"] = json!(true);
        expected["comparisons"] = json!([{"alias":"close","run_id":study.run(),
            "publication_fingerprint":study.status["publication_fingerprint"],
            "same_factor":true,"same_parameters":true,"same_graph":true}]);
        assert_eq!(
            self.call(&self.reader, compare, Some(&query), 200).await,
            expected
        );
        self.agents
            .strategy_research(&strategy, &detail, &query, &wrong, &expected)
            .await;
    }

    async fn minute(
        &self,
        origin: &Value,
        other_market: &Value,
        fixture: &ResearchFixture,
        study: &Study,
        queue: &mut Queue,
        perpetual: bool,
    ) -> [MinuteRun; 2] {
        let prep = self.minute_request(origin, perpetual);
        self.check_strategy_research(&prep, study, &fixture.ready)
            .await;
        assert!(!queue.consumed(&prep).await);
        if perpetual {
            // 三个参考角色都已授权，且与成交柱共用同一 Integration。
            // 只替换来源身份，保留所有其他字段及本轮随后要成功使用的命令对。
            assert_eq!(prep["source"]["source_id"], "binance.usdm.contract.archive");
            assert!(!queue.consumed(&prep).await);
            let before = queue.ledger().await;
            for role in ["mark", "index", "funding"] {
                let mut wrong = prep.clone();
                wrong["source"]["source_id"] = format!("binance.usdm.{role}.archive").into();
                assert_eq!(
                    self.call(&self.writer, "backtests/preparations", Some(&wrong), 400)
                        .await,
                    json!({"code":"INVALID"}),
                    "{role} 不能代替成交柱"
                );
                assert!(!queue.consumed(&prep).await);
            }
            assert_eq!(queue.ledger().await, before, "错角色请求改变了账本");
        }
        // 两份修订都已正式发布。错市场不得消耗准备与创建命令，原命令仍能成功。
        let mut wrong = prep.clone();
        for key in ["strategy_id", "strategy_revision_fingerprint"] {
            wrong[key] = other_market[key].clone();
        }
        self.call(&self.writer, "backtests/preparations", Some(&wrong), 409)
            .await;
        let (first, original) = Box::pin(self.minute_run(&prep, fixture, study, queue, true)).await;
        let mut next = prep.clone();
        next["preparation_command_id"] = unique_command().as_str().into();
        next["command_id"] = unique_command().as_str().into();
        let (second, repeated) =
            Box::pin(self.minute_run(&next, fixture, study, queue, false)).await;
        assert_ne!(first.run(), second.run());
        assert_ne!(first.status["attempt_id"], second.status["attempt_id"]);
        assert_ne!(
            first.status["publication_fingerprint"],
            second.status["publication_fingerprint"]
        );
        assert_eq!(original, repeated, "新身份复跑改变了冻结输入或经济事实");
        let compare = |run: &MinuteRun| {
            let mut stats = run.statistics.clone();
            for key in [
                "run_id",
                "attempt_id",
                "publication_fingerprint",
                "specification_fingerprint",
            ] {
                stats.as_object_mut().unwrap().remove(key).unwrap();
            }
            stats
        };
        assert_eq!(compare(&first), compare(&second));
        [first, second]
    }

    async fn minute_run(
        &self,
        prep: &Value,
        fixture: &ResearchFixture,
        study: &Study,
        queue: &mut Queue,
        replay: bool,
    ) -> (MinuteRun, minute_economics::Economics) {
        let source = &prep["source"];
        let market = string(&prep["market"]);
        let profile = string(&prep["profile"]);
        let perpetual = market == "BINANCE_USDM";
        let id = string(&prep["command_id"]);
        let original = format!("backtests/submissions/{id}");
        let body = self.ready_backtest(prep).await;
        self.call(&self.reader, "backtests", Some(&body), 403).await;
        self.call(&self.other, "backtests", Some(&body), 403).await;
        let mut swapped = body.clone();
        swapped["market"] = json!(if perpetual {
            "BINANCE_SPOT"
        } else {
            "BINANCE_USDM"
        });
        swapped["profile"] = json!(if perpetual {
            "BTC_SPOT_MINUTE_BACKTEST_V1"
        } else {
            "BTC_USDM_MINUTE_BACKTEST_V1"
        });
        self.call(&self.writer, "backtests", Some(&swapped), 409)
            .await;
        // 首次受理只能来自真实 CLI。查回成功之前不发任何有效的 HTTP/MCP 确认。
        assert_eq!(self.get(&original).await["state"], "NOT_ACCEPTED");
        let confirmed = self.submit_cli(&body).await;
        assert_eq!(
            confirmed.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&confirmed.stderr)
        );
        assert!(confirmed.stderr.is_empty());
        let found = self.get(&original).await;
        assert_eq!(found["state"], "ACCEPTED");
        let receipt = found["receipt"].clone();
        assert_eq!(receipt["command_id"], id);
        admitted("BACKTEST", &receipt);
        let run = string(&receipt["run_id"]);
        let path = format!("backtests/{run}");
        let status = self.published(&path).await;
        self.verify_attempt(queue, "BACKTEST", &receipt, &status, "SUCCEEDED")
            .await;
        let pin = string(&status["publication_fingerprint"]);
        let url = format!("{path}/publications/{pin}/statistics");
        self.call(&self.other, &url, None, 403).await;
        let result = self.get(&url).await;
        let bytes = format!("{}\n", compact_text(&result));
        assert_eq!(confirmed.stdout, bytes.as_bytes());
        assert_eq!(result["run_id"], run);
        assert_eq!(result["attempt_id"], status["attempt_id"]);
        assert_eq!(result["publication_fingerprint"], pin);
        assert_eq!(
            result["specification_fingerprint"],
            receipt["specification_fingerprint"]
        );
        if replay {
            self.agents.recover_reply(id, &receipt).await;
            assert_eq!(self.post("backtests", &body).await, receipt);
            self.agents.confirm(&body, &receipt).await;
            self.agents.reject_conflict(&swapped).await;
            let reader = self.reopen_publication(&receipt, &status).await;
            self.agents.statistics(&reader, run, pin, &result).await;
            reader.close().await;
            let mut changed = body.clone();
            changed["preparation_fingerprint"] = "e".repeat(64).into();
            let conflict = self.submit_cli(&changed).await;
            failed(&conflict, id, "CONFLICT");
            for output in [
                self.submit_cli(&body).await,
                self.cli(self.address, &self.reader, &["--lookup-submission-id", id])
                    .await,
                self.cli(self.address, &self.reader, &["--run-id", run])
                    .await,
            ] {
                assert_eq!(
                    output.status.code(),
                    Some(0),
                    "{}",
                    String::from_utf8_lossy(&output.stderr)
                );
                assert!(output.stderr.is_empty());
                assert_eq!(output.stdout, bytes.as_bytes());
            }
            assert_eq!(self.get(&original).await, found);
            assert_eq!(self.get(&path).await, status);
            self.verify_attempt(queue, "BACKTEST", &receipt, &status, "SUCCEEDED")
                .await;
        }
        for key in ["instrument_id", "start_ns", "end_ns"] {
            assert_eq!(result[key], source[key]);
        }
        assert_eq!(result["currency"], "USDT");
        assert_eq!(result["profile"], profile);
        assert_eq!(result["market"], market);
        assert_eq!(result["trade_count"], "2");
        assert_eq!(result["closed_cycles"], "1");
        assert_eq!(result["bar_count"], "1440");
        assert_eq!(
            result["strategy_revision_fingerprint"],
            prep["strategy_revision_fingerprint"]
        );
        assert_eq!(
            result["market_data_revision_fingerprint"],
            source["market_data_revision_fingerprint"]
        );
        assert_eq!(
            result["release_manifest_fingerprint"],
            prep["release_manifest_fingerprint"]
        );
        assert_eq!(result["initial_cash"], "1000.00000000");
        assert_eq!(result["initial_equity"], "1000.00000000");
        assert_eq!(
            result["final_cash"],
            if perpetual {
                "999.88698960"
            } else {
                "1000.02000000"
            }
        );
        assert_eq!(result["final_equity"], result["final_cash"]);
        assert_eq!(
            result["fees"]["USDT"],
            if perpetual {
                "0.12211000"
            } else {
                "0.00000000"
            }
        );
        assert_eq!(
            result["net_pnl"],
            if perpetual {
                "-0.11301040"
            } else {
                "0.02000000"
            }
        );
        assert_eq!(
            result["maximum_drawdown"],
            if perpetual {
                "-0.00018600"
            } else {
                "-0.00016218"
            }
        );
        assert_eq!(
            result["funding"],
            if perpetual {
                "-0.01090040"
            } else {
                "NOT_APPLICABLE"
            }
        );
        assert_eq!(
            result["margin"],
            if perpetual {
                "0.00000000"
            } else {
                "NOT_APPLICABLE"
            }
        );
        if perpetual {
            assert_eq!(result["peak_margin"], "12.21000000");
            assert_eq!(result["maintenance_required"], "0.00000000");
        }
        // 首根成交柱开盘价和末根现货收盘价或永续 MARK 来自仓内已认证原列。
        let benchmark = if perpetual {
            json!({"kind":"ANALYTICAL_ESTIMATE","quantity":"0.002","entry_price":"59586.8",
                "initial_cash":"1000.00000000","opening_fee":"0.05958680","funding":"-0.02240341",
                "valuation_kind":"MARK","valuation_price":"59672.90000000",
                "final_cash":"999.91800979","final_equity":"1000.09020979"})
        } else {
            json!({"kind":"ANALYTICAL_ESTIMATE","quantity":"0.00200","entry_price":"59612.77",
                "initial_cash":"1000.00000000","opening_fee":"0.00000000","funding":"NOT_APPLICABLE",
                "valuation_kind":"CLOSE","valuation_price":"59696.32",
                "final_cash":"880.77446000","final_equity":"1000.16710000"})
        };
        assert_eq!(result["benchmark"], benchmark);
        let mut run = MinuteRun {
            receipt,
            status,
            statistics: result,
            members: BTreeMap::new(),
        };
        let publication = run.publication().await;
        assert_eq!(
            publication.binding()["preparation_command_id"],
            prep["preparation_command_id"]
        );
        let cause = publication.member("causal_evidence").unwrap();
        let record = parse_record(cause.as_bytes(), 128 << 20).unwrap();
        research_binding::check(queue, study, fixture, &publication, &record).await;
        let economics = minute_economics::check(&publication, &record, &run.statistics);
        run.members = MinuteRun::digests(&publication);
        (run, economics)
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

// 上一宿主已退出。新宿主只签入同一主体的两份只读凭据，各自只覆盖一个原行情修订。
async fn cold_read_days(
    client: &Client,
    previous_worker: &str,
    generation: &str,
    studies: &[Study],
    backtest: &str,
    minutes: &[[MinuteRun; 2]],
    queue: &Queue,
) {
    let [spot, usdm] = studies else {
        panic!("缺少两市场的发布原件")
    };
    assert_eq!(minutes.len(), studies.len());
    let mut expected = vec![
        ("RESEARCH", spot.run(), "COMPLETED"),
        ("RESEARCH", usdm.run(), "COMPLETED"),
        ("BACKTEST", backtest, "COMPLETED"),
    ];
    expected.extend(
        minutes
            .iter()
            .flatten()
            .map(|v| ("BACKTEST", v.run(), "COMPLETED")),
    );
    let before = queue.controls(&expected).await;
    let tokens = [unique_command(), unique_command()];
    let grants = tokens.iter().zip(studies).map(|(token, study)| {
        let sources = research_pins(&study.record).collect::<Vec<_>>();
        json!({"token_sha256":sha256(token.as_str().as_bytes()),"subject":OWNER,"access":"observe",
            "research_sources":sources,"mcp":true})
    }).collect::<Vec<_>>();
    queue.writer(0).await;
    let (host, address, worker) = Operator::http(&binary("A"), &json!(grants), generation).await;
    assert_ne!(worker, previous_worker);
    let writer = queue.writer_sessions().await;
    assert_eq!(writer.len(), 1);
    let children = host.compute_snapshot();
    assert_eq!(children, [0; 4], "冷读宿主启动时执行了计算");
    let readers = [
        mcp::Agent::connect(address, tokens[0].as_str()).await,
        mcp::Agent::connect(address, tokens[1].as_str()).await,
    ];
    for (i, study) in studies.iter().enumerate() {
        let command = string(&study.receipt["command_id"]);
        let run = study.run();
        let pin = string(&study.status["publication_fingerprint"]);
        let submission = json!({"state":"ACCEPTED","receipt":study.receipt});
        let mut reads = vec![
            (
                format!("research/submissions/{command}"),
                "research_receipt",
                json!({"command_id":command}),
                &submission,
            ),
            (
                format!("research/{run}"),
                "research_run",
                json!({"run_id":run}),
                &study.status,
            ),
        ];
        assert_eq!(study.members.len(), 4);
        for (key, member) in &study.members {
            reads.push((
                format!("research/{run}/publications/{pin}/{key}"),
                "research_member",
                json!({"run_id":run,"fingerprint":pin,"key":key}),
                member,
            ));
        }
        for (path, tool, args, original) in reads {
            let read = Api::request(client, address, tokens[i].as_str(), &path, None, 200).await;
            assert!(&read == original, "冷读原件不一致 {path}");
            readers[i].check(tool, &args, original).await;
            assert_eq!(
                Api::request(client, address, tokens[1 - i].as_str(), &path, None, 403).await,
                json!({"code":"DENIED"})
            );
            readers[1 - i].reject(tool, &args, "DENIED").await;
        }
    }
    // 故意交错市场和复跑次序，防止按位置、相同输入或最新结果误取兄弟 Run。
    for (i, j) in [(0, 1), (1, 0), (0, 0), (1, 1)] {
        let original = &minutes[i][j];
        let other = &minutes[i][1 - j];
        let token = tokens[i].as_str();
        let run = original.run();
        let command = string(&original.receipt["command_id"]);
        let pin = string(&original.status["publication_fingerprint"]);
        let wrong = string(&other.status["publication_fingerprint"]);
        let accepted = json!({"state":"ACCEPTED","receipt":original.receipt});
        for (path, tool, args, expected) in [
            (
                format!("backtests/submissions/{command}"),
                "backtest_receipt",
                json!({"command_id":command}),
                &accepted,
            ),
            (
                format!("backtests/{run}"),
                "backtest_run",
                json!({"run_id":run}),
                &original.status,
            ),
            (
                format!("backtests/{run}/publications/{pin}/statistics"),
                "statistics",
                json!({"run_id":run,"fingerprint":pin}),
                &original.statistics,
            ),
        ] {
            let read = Api::request(client, address, token, &path, None, 200).await;
            assert_eq!(&read, expected);
            readers[i].check(tool, &args, expected).await;
        }
        let path = format!("backtests/{run}/publications/{wrong}/statistics");
        assert_eq!(
            Api::request(client, address, token, &path, None, 409).await,
            json!({"code":"MISMATCH"})
        );
        readers[i]
            .reject(
                "statistics",
                &json!({"run_id":run,"fingerprint":wrong}),
                "MISMATCH",
            )
            .await;
        for args in [["--lookup-submission-id", command], ["--run-id", run]] {
            let out = Api::cli_for("A", address, token, &args).await;
            assert!(out.status.success() && out.stderr.is_empty());
            assert_eq!(
                out.stdout,
                format!("{}\n", compact_text(&original.statistics)).as_bytes()
            );
        }
        assert_eq!(
            MinuteRun::digests(&original.publication().await),
            original.members
        );
    }
    for reader in readers {
        reader.close().await;
    }
    assert_eq!(host.compute_snapshot(), children, "冷读期间有计算进程活动");
    assert_eq!(queue.writer_sessions().await, writer);
    host.shutdown_http().await;
    queue.writer(0).await;
    assert_eq!(
        queue.controls(&expected).await,
        before,
        "冷读改变了原作业或尝试"
    );
}

async fn run_pair(slot: &'static str, installed: &Value, release: &Value, cancel: bool) {
    let generation = string(&installed["runtime_generation_fingerprint"]);
    let mut queue = Queue::open().await;
    let fixture = preparation_fixture();
    if !cancel {
        let before = queue.ledger().await;
        crate::market_rule_fixture::assert_minute_release_boundaries(
            &mut queue.client,
            slot,
            &binary(slot),
            OWNER,
            installed,
            &fixture,
        )
        .await;
        assert_eq!(queue.ledger().await, before, "查验分钟清单改变了账本");
    }
    let mut source = fixture["sources"]["recorded_a"].clone();
    let research = if slot == "A" {
        Vec::from(
            ResearchFixture::for_days(binary(slot), generation.to_owned(), &fixture["sources"])
                .await,
        )
    } else {
        vec![ResearchFixture::for_artifact(binary(slot), generation.to_owned()).await]
    };
    let origin = backtest_preparation::private_strategy(&binary(slot), OWNER).await;
    // 发布必须在常驻 HTTP 写宿主获得控制权前完成。
    let mut minute_origins = Vec::new();
    if slot == "A" {
        for fixture in &research {
            minute_origins.push(Box::pin(crate::minute_strategy::publish(fixture)).await);
        }
    }
    for key in ["kind", "bar_semantic"] {
        source.as_object_mut().unwrap().remove(key).unwrap();
    }
    for key in ["start_ns", "end_ns"] {
        source[key] = source[key].to_string().into();
    }
    let request = json!({"preparation_command_id":unique_command().as_str(),"command_id":unique_command().as_str(),
        "market":"BINANCE_SPOT","strategy_id":origin["strategy_id"],"strategy_revision_fingerprint":origin["strategy_revision_fingerprint"],
        "source":source,"release_manifest_fingerprint":release,
        "expected_active_generation":generation});
    let (api, mut host) = Api::serve(slot, generation, &research).await;
    let _stage = Stage::start(if cancel { "cancel" } else { "verify" });
    let cold = if cancel {
        let (prepared, _) = api.prepare_research(&research[0]).await;
        let r = api
            .cancel_run(&mut host, &mut queue, RunCommandKind::Research, &prepared)
            .await;
        let body = api.ready_backtest(&request).await;
        let b = api
            .cancel_run(&mut host, &mut queue, RunCommandKind::Backtest, &body)
            .await;
        queue
            .verify_all(&[("RESEARCH", &r, "CANCELLED"), ("BACKTEST", &b, "CANCELLED")])
            .await;
        None
    } else {
        let mut studies = Vec::with_capacity(research.len());
        for fixture in &research {
            studies.push(api.research(fixture, installed, &mut queue).await);
        }
        if slot == "A" {
            api.verify_markets(&studies).await;
        }
        for minute_origin in &minute_origins {
            let mut wrong = request.clone();
            for key in ["strategy_id", "strategy_revision_fingerprint"] {
                wrong[key] = minute_origin[key].clone();
            }
            api.call(&api.writer, "backtests/preparations", Some(&wrong), 409)
                .await;
        }
        let backtest = api.backtest(&request, &mut queue, &studies).await;
        let mut minutes = vec![];
        if slot == "A" {
            for (i, fixture) in research.iter().enumerate() {
                minutes.push(
                    Box::pin(api.minute(
                        &minute_origins[i],
                        &minute_origins[1 - i],
                        fixture,
                        &studies[i],
                        &mut queue,
                        i == 1,
                    ))
                    .await,
                );
            }
        }
        (slot == "A").then_some((studies, backtest, minutes))
    };
    api.agents.close().await;
    host.shutdown_http().await;
    if let Some((studies, backtest, minutes)) = cold {
        Box::pin(cold_read_days(
            &api.client,
            &api.worker,
            generation,
            &studies,
            &backtest,
            &minutes,
            &queue,
        ))
        .await;
    }
    queue.close().await;
    if slot == "A" {
        // 已核对的七个终态作业成为新观察窗口的基线。只准新增这一笔在途回测。
        let mut queue = Queue::open().await;
        let (api, host) = Api::serve(slot, generation, &research).await;
        let prep = api.minute_request(&minute_origins[0], false);
        Box::pin(restart::interrupt(api, host, &mut queue, &prep, &research)).await;
        queue.close().await;
    }
}

/// 只在独立开发配对运行。签发密钥和登录由外层单独交付给签发进程。
#[tokio::test]
async fn storage_http_minute_mean() {
    use crate::{deployment_issuance::Pending, runtime_generation::deployment};
    let a = binary("A");
    let id = required("ONLYALPHA_POSTGRES_SEMANTIC_STORE_ID");
    let scope = descriptor(&a);
    let generation = string(&scope["runtime_generation_fingerprint"]);
    assert_eq!(
        scope["build_handoff"]["source"]["build_profile"],
        format!("dev-single-{id}-strip-none")
    );
    assert_eq!(
        generation,
        required("ONLYALPHA_STORAGE_TEST_RUNTIME_GENERATION")
    );
    // 复验必须由外层指定原命令，只用正式查证回执提供前序。激活仍检查实际当前代际。
    let previous = match std::env::var("ONLYALPHA_TEST_PREVIOUS_ACTIVATION") {
        Ok(command) => {
            let observed =
                deployment(&a, &["runtime-generation", "observe-activation", &command]).unwrap();
            assert_eq!(observed["actor"], OWNER);
            assert_eq!(observed["kind"], "GenerationActivated");
            // 已有扩展的重复命令按原记录重新核对全部手工资格，包括更早的代际。
            // 此处在安装新映像前执行，不能以新签发或新策略代替旧证据。
            let verified = deployment(&a, &["runtime-generation", "extend-manual-backtest"])
                .unwrap_or_else(|e| panic!("recheck-manual {e}"));
            assert_eq!(verified["semantic_store_id"], id);
            assert_eq!(
                verified["owner_extension"],
                "ONLYALPHA_STRATEGY_RESEARCH_OWNER_EXTENSION_V2"
            );
            crate::report(format_args!("minute_previous_qualifications_verified"));
            string(&observed["generation_fingerprint"]).to_owned()
        }
        Err(std::env::VarError::NotPresent) => {
            for action in [
                "initialize-deployment",
                "extend-strategy-research",
                "extend-manual-backtest",
            ] {
                let reply = deployment(&a, &["runtime-generation", action])
                    .unwrap_or_else(|e| panic!("{action} {e}"));
                assert_eq!(reply["semantic_store_id"], id);
            }
            "none".to_string()
        }
        Err(e) => panic!("无效的激活命令 {e}"),
    };
    let installed = deployment(&a, &["runtime-generation", "install"])
        .unwrap_or_else(|e| panic!("install {e}"));
    assert_eq!(installed["runtime_generation_fingerprint"], generation);
    if previous != generation {
        let activate = unique_command();
        let reply = deployment(
            &a,
            &[
                "runtime-generation",
                "activate",
                activate.as_str(),
                generation,
                &previous,
            ],
        )
        .unwrap();
        assert_eq!(reply["generation_fingerprint"], generation);
        crate::report(format_args!("minute_activation {}", activate.as_str()));
    }
    let issue = |args: &[&str]| {
        let mut pending = Pending::ready("issuer", args);
        pending.start();
        pending.success()
    };
    let authorize = |source: &Value| {
        let grant = issue(&[
            "grant-backtest-source",
            unique_command().as_str(),
            OWNER,
            string(&source["integration_id"]),
            string(&source["integration_revision_fingerprint"]),
            string(&source["source_id"]),
            string(&source["environment"]),
            string(&source["instrument_id"]),
        ]);
        assert_eq!(grant["authorized"], true);
        for field in [
            "integration_id",
            "integration_revision_fingerprint",
            "source_id",
            "environment",
            "instrument_id",
        ] {
            assert_eq!(grant[field], source[field]);
        }
    };
    crate::postgres_fixture::check_test_databases().unwrap();
    let (mut first, mut range, five) = crate::research_dataset::minute_sources(false, authorize);
    const MINUTE: i64 = 60_000_000_000;
    first["end_ns"] = json!(first["start_ns"].as_i64().unwrap() + 132 * MINUTE);
    let boundary = range["parts"][0]["end_ns"].as_i64().unwrap();
    range["start_ns"] = json!(boundary - 66 * MINUTE);
    range["end_ns"] = json!(boundary + 66 * MINUTE);
    range["parts"][0]["start_ns"] = range["start_ns"].clone();
    range["parts"][1]["end_ns"] = range["end_ns"].clone();
    let release = issue(&[
        "issue-backtest-release",
        generation,
        "BTC_SPOT_MINUTE_BACKTEST_V1",
    ]);
    let (strategy, checks) = Box::pin(crate::minute_strategy::publish_mean(&first)).await;
    Box::pin(verify_minute_http(
        "spot", generation, first, &strategy, &release, checks,
    ))
    .await;
    Box::pin(verify_minute_http(
        "spot_range",
        generation,
        range,
        &strategy,
        &release,
        vec![],
    ))
    .await;
    Box::pin(verify_minute_http(
        "spot_five",
        generation,
        five,
        &strategy,
        &release,
        vec![],
    ))
    .await;
    let (first, range, five) = crate::research_dataset::minute_sources(true, authorize);
    let release = issue(&[
        "issue-backtest-release",
        generation,
        "BTC_USDM_MINUTE_BACKTEST_V1",
    ]);
    let [strategy, overnight] =
        Box::pin(crate::minute_strategy::publish_perpetual(&first, &five)).await;
    Box::pin(verify_minute_http(
        "usdm",
        generation,
        range,
        &strategy,
        &release,
        vec![],
    ))
    .await;
    Box::pin(verify_minute_http(
        "usdm_five",
        generation,
        five,
        &overnight,
        &release,
        vec![],
    ))
    .await;
}

// 正式读取已复核四件原文。只展开本次核算需要的子项，避免再复制整条券商轨迹和参考序列。
fn check_five_days(
    publication: &onlyalpha::publication::Published,
    source: &Value,
    perpetual: bool,
) {
    use onlyalpha_domain::execution_history::economic_page_rows;
    use onlyalpha_json::record_fields;
    const START: i64 = 1_796_083_200_000_000_000;
    const MINUTE: i64 = 60_000_000_000;
    let parse = |raw: &str| parse_record(raw.as_bytes(), raw.len()).unwrap();
    let cause = record_fields(publication.member("causal_evidence").unwrap(), 5).unwrap();
    let body = record_fields(cause["body"], 3).unwrap();
    let input = record_fields(body["input"], 16).unwrap();
    let minute = record_fields(input["minute"], 4).unwrap();
    let dataset = parse(minute["dataset"]);
    assert_eq!(dataset["selection"], *source);
    assert_eq!(dataset["bar_count"], 7200);
    assert_eq!(source["parts"].as_array().unwrap().len(), 5);
    assert_eq!(source["parts"][3]["end_ns"], START + 5760 * MINUTE);
    assert_eq!(source["parts"][4]["start_ns"], START + 5760 * MINUTE);

    // 第 45 页末与下一页首分属两个修订。永续此时持多，现货同一卖单仍未触价。
    let proof = record_fields(body["evidence"], 4).unwrap();
    let mut observed = json!({"schema_version":2,"count":7200});
    observed["pages"] = parse(proof["observations"]);
    let mut sell = Value::Null;
    for (i, row) in economic_page_rows(&observed, 7200).unwrap().enumerate() {
        let row = row.unwrap();
        let n = i + 1;
        assert_eq!(row["timestamp_ns"], START + n as i64 * MINUTE);
        if perpetual {
            let positions = row["account"]["positions"].as_array().unwrap();
            assert_eq!(positions.len(), usize::from((5756..5766).contains(&n)));
            if let Some(position) = positions.first() {
                assert_eq!(position["quantity"], "0.002");
            }
        } else {
            match n {
                3195 => {
                    assert_eq!(row["intent"]["side"], "SELL");
                    sell = row["intent"]["reason"].clone();
                }
                5760 => assert_eq!(
                    row["factors"],
                    json!({"fast":"45329.324","slow":"45471.6005"})
                ),
                5761 => assert_eq!(
                    row["factors"],
                    json!({"fast":"45445.108","slow":"45480.067"})
                ),
                _ => {}
            }
            if n > 3195 {
                assert!(row["intent"].is_null());
                assert_eq!(row["open_orders"].as_array().unwrap().len(), 1);
                assert_eq!(row["open_orders"][0]["request_id"], sell);
            }
        }
    }
    if !perpetual {
        let result = record_fields(publication.member("economic_result").unwrap(), 32).unwrap();
        let account = parse(result["final_account"]);
        let btc = &account["asset_balances"]["BTC"];
        assert_eq!(btc["available"], "0.00300000");
        assert_eq!(btc["frozen"], "0.00000000");
        return;
    }

    let seals = dataset["reference_seals"].as_array().unwrap();
    assert_eq!(seals.len(), 5);
    for (day, seal) in seals.iter().enumerate() {
        for (role, count) in [("MARK", 1440), ("INDEX", 1440), ("FUNDING", 3)] {
            let evidence = &seal[role]["evidence"];
            assert_eq!(evidence["role"], role);
            assert_eq!(evidence["count"], count);
            assert_eq!(
                evidence["contract_revision"],
                source["parts"][day]["market_data_revision_fingerprint"]
            );
        }
    }
    let refs = parse(minute["references"]);
    let rows =
        onlyalpha_domain::execution_history::economic_page_range(&refs, 14_415, 14_400..14_415)
            .unwrap()
            .map(|row| row.unwrap())
            .collect::<Vec<_>>();
    let facts = record_fields(publication.member("execution_facts").unwrap(), 6).unwrap();
    let flows = parse(facts["funding"]);
    assert_eq!(rows.len(), 15);
    assert_eq!(flows.as_object().unwrap().len(), 15);
    for (i, row) in rows.iter().enumerate() {
        let slot = START + i as i64 * 480 * MINUTE;
        assert_eq!(row["funding_timing"]["slot_ns"], slot);
        let flow = &flows[string(&row["facts"][1]["fact_id"])];
        assert_eq!(flow["applied_at"], slot + MINUTE);
        assert_eq!(
            flow["cashflow"]["amount"],
            if i == 12 { "-0.00118577" } else { "0.00000000" }
        );
    }
    // 第五日首槽实际迟 3 毫秒，按该条结算 MARK 与费率扣费。
    assert_eq!(
        rows[12]["funding_timing"]["cutoff_ns"],
        START + 5760 * MINUTE + 3_000_000
    );
    assert_eq!(rows[12]["facts"][0]["value"]["value"], "45466.80000000");
    assert_eq!(rows[12]["facts"][1]["rate"], "0.00001304");
}

async fn verify_minute_http(
    label: &str,
    generation: &str,
    mut source: Value,
    strategy: &Value,
    release: &Value,
    checks: Vec<(Value, Value)>,
) {
    // 两个现货窗口独立按原始 CSV 以整数比较 MA5 与 MA20。跨修订窗口的第 60 根买入，第 87 根才卖出。
    // 两日永续在首日第 956、966 根成交，五日永续跨第四个零点持仓。
    let (bars, trades, cycles, cash) = match label {
        "spot" | "spot_range" => ("132", "11", "5", "2307.05000000"),
        "spot_five" => ("7200", "131", "65", "2145.05000000"),
        "usdm" => ("2880", "2", "1", "999.88698960"),
        "usdm_five" => ("7200", "2", "1", "999.70851423"),
        _ => unreachable!(),
    };
    let perpetual = matches!(label, "usdm" | "usdm_five");
    let five_days = (bars == "7200").then(|| source.clone());
    let (market, profile, initial) = if perpetual {
        ("BINANCE_USDM", "BTC_USDM_MINUTE_BACKTEST_V1", "1000")
    } else {
        ("BINANCE_SPOT", "BTC_SPOT_MINUTE_BACKTEST_V1", "2500.25")
    };
    assert_eq!(release["profile"], profile);
    let revision = if source["kind"] == "RECORDED_RANGE" {
        sha256(&onlyalpha_json::compact_bytes(&json!([
            "ONLYALPHA_RECORDED_RANGE_V1",
            source
        ])))
    } else {
        string(&source["market_data_revision_fingerprint"]).to_owned()
    };
    for key in ["kind", "bar_semantic"] {
        source.as_object_mut().unwrap().remove(key).unwrap();
    }
    for key in ["start_ns", "end_ns"] {
        source[key] = json!(source[key].to_string());
        if let Some(parts) = source.get_mut("parts").and_then(Value::as_array_mut) {
            for part in parts {
                part[key] = json!(part[key].to_string());
            }
        }
    }
    let prep = json!({"preparation_command_id":unique_command().as_str(),"command_id":unique_command().as_str(),
        "market":market,"profile":profile,"strategy_id":strategy["strategy_id"],
        "strategy_revision_fingerprint":strategy["strategy_revision_fingerprint"],"initial_cash":initial,
        "source":source,"release_manifest_fingerprint":release["release_manifest_fingerprint"],
        "expected_active_generation":generation});
    crate::report(format_args!("minute_start {label}"));
    let mut queue = Queue::open().await;
    let (api, host) = Api::serve("A", generation, &[]).await;
    for (request, expected) in checks {
        let actual = api
            .call(&api.reader, "factors/validate", Some(&request), 200)
            .await;
        assert_eq!(actual, expected);
    }
    api.call(&api.reader, "backtests/preparations", Some(&prep), 403)
        .await;
    assert!(!queue.consumed(&prep).await);
    assert_eq!(
        api.post("backtests/preparations", &prep).await["state"],
        "ACCEPTED"
    );
    let ready = api.post("backtests/preparations/advance", &prep).await;
    assert_eq!(ready["state"], "READY");
    let body = json!({"market":prep["market"],"profile":profile,"command_id":prep["command_id"],
        "preparation_command_id":prep["preparation_command_id"],"preparation_fingerprint":ready["preparation_fingerprint"]});
    let receipt = api.post("backtests", &body).await;
    admitted("BACKTEST", &receipt);
    assert_eq!(api.post("backtests", &body).await, receipt);
    let path = format!("backtests/{}", string(&receipt["run_id"]));
    let status = api.published(&path).await;
    api.verify_attempt(&mut queue, "BACKTEST", &receipt, &status, "SUCCEEDED")
        .await;
    let url = format!(
        "{path}/publications/{}/statistics",
        string(&status["publication_fingerprint"])
    );
    api.call(&api.other, &url, None, 403).await;
    let stats = api.get(&url).await;
    assert_eq!(
        stats["strategy_revision_fingerprint"],
        strategy["strategy_revision_fingerprint"]
    );
    assert_eq!(stats["market_data_revision_fingerprint"], revision);
    assert_eq!(
        stats["release_manifest_fingerprint"],
        release["release_manifest_fingerprint"]
    );
    assert_eq!(stats["attempt_id"], status["attempt_id"]);
    assert_eq!(stats["run_id"], receipt["run_id"]);
    assert_eq!(
        stats["publication_fingerprint"],
        status["publication_fingerprint"]
    );
    assert_eq!(stats["bar_count"], bars);
    assert_eq!(stats["trade_count"], trades);
    assert_eq!(stats["closed_cycles"], cycles);
    assert_eq!(
        stats["initial_cash"],
        if perpetual {
            "1000.00000000"
        } else {
            "2500.25000000"
        }
    );
    assert_eq!(stats["final_cash"], cash);
    if perpetual {
        if five_days.is_some() {
            assert_eq!(stats["fees"]["USDT"], "0.09030000");
            assert_eq!(stats["funding"], "-0.00118577");
            assert_eq!(stats["benchmark"]["funding"], "-0.06711290");
        } else {
            assert_eq!(stats["funding"], "-0.01090040");
        }
        assert_eq!(stats["final_equity"], cash);
    } else if five_days.is_some() {
        // 65 次价差各亏 2.70，末笔买入后仍持 0.003 BTC，按末柱 43078.71 估值。
        assert_eq!(stats["fees"]["USDT"], "0.00000000");
        assert_eq!(stats["benchmark"]["valuation_price"], "43078.71");
        assert_eq!(stats["final_equity"], "2274.28613000");
    }
    let run = MinuteRun {
        receipt,
        status,
        statistics: stats,
        members: BTreeMap::new(),
    };
    let digests = {
        let publication = run.publication().await;
        if let Some(source) = &five_days {
            check_five_days(&publication, source, perpetual);
        }
        MinuteRun::digests(&publication)
    };
    let worker = api.worker.clone();
    drop(api);
    host.shutdown_http().await;
    let (cold, host) = Api::serve("A", generation, &[]).await;
    assert_ne!(cold.worker, worker);
    assert_eq!(cold.get(&url).await, run.statistics);
    assert_eq!(MinuteRun::digests(&run.publication().await), digests);
    assert_eq!(host.compute_snapshot(), [0; 4], "冷读重跑了计算");
    cold.verify_attempt_for(
        &worker,
        &mut queue,
        "BACKTEST",
        &run.receipt,
        &run.status,
        "SUCCEEDED",
    )
    .await;
    drop(cold);
    host.shutdown_http().await;
    queue.close().await;
    crate::report(format_args!(
        "minute_mean {label} run={} attempt={} publication={} bars={bars} trades={trades} cycles={cycles} cash={cash} cold_members=4",
        run.run(),
        string(&run.status["attempt_id"]),
        string(&run.status["publication_fingerprint"])
    ));
}

#[tokio::test]
async fn storage_http_research_and_backtest() {
    let a = binary("A");
    let b = binary("B");
    let ga = required("ONLYALPHA_STORAGE_TEST_RUNTIME_GENERATION");
    let gb = required("ONLYALPHA_STORAGE_TEST_RUNTIME_GENERATION_B");
    let installed_a = descriptor(&a);
    let installed_b = descriptor(&b);
    assert_eq!(installed_a["runtime_generation_fingerprint"], ga);
    assert_eq!(installed_b["runtime_generation_fingerprint"], gb);
    assert_ne!(ga, gb);
    assert_ne!(
        installed_a["loaded_image"]["artifact_sha256"],
        installed_b["loaded_image"]["artifact_sha256"]
    );
    let fixture = preparation_fixture();
    let release_b = &fixture["release_generation_b"];
    assert_ne!(&fixture["release_a"], release_b);
    Box::pin(run_pair("A", &installed_a, &fixture["release_a"], false)).await;
    let mut selection = GenerationRestore::new(&a, &ga, &gb, unique_command().as_str());
    selection.switch_to(&b);
    Box::pin(run_pair("B", &installed_b, release_b, false)).await;
    Box::pin(run_pair("B", &installed_b, release_b, true)).await;
    assert_eq!(selection.restore().unwrap()["generation_fingerprint"], ga);
}
