//! 与 HTTP 和 CLI 在同一宿主、同一队列下验证正式 MCP 工具及发布。
use super::{Api, LIMIT, RunCommandKind, SocketAddr, Value, encode_record, json, unique_command};

#[path = "../support/mcp.rs"]
mod client;
pub(super) use client::Agent;

pub(super) struct Agents {
    writer: Agent,
    reader: Agent,
    other: Agent,
    restricted: Agent,
}

pub(super) struct Pending {
    rpc_id: String,
    response: reqwest::Response,
}

impl Agent {
    pub(super) async fn reject(&self, tool: &'static str, args: &Value, code: &str) {
        // 拒绝时不得附带其他主体的命令、Run 或发布内容。
        assert_eq!(
            self.result(tool, args, true).await,
            json!({"code":code}),
            "{tool}"
        );
    }

    pub(super) async fn check(&self, tool: &'static str, args: &Value, expected: &Value) {
        assert!(
            self.result(tool, args, false).await == *expected,
            "{tool} 与原结果不一致"
        );
    }

    async fn accepted(&self, tool: &'static str, id: &Value, receipt: &Value) {
        self.check(tool, id, &json!({"state":"ACCEPTED","receipt":receipt}))
            .await;
    }
}

impl Agents {
    pub(super) async fn connect(
        address: SocketAddr,
        writer: &str,
        reader: &str,
        other: &str,
        restricted: &str,
    ) -> Self {
        Self {
            writer: Agent::connect(address, writer).await,
            reader: Agent::connect(address, reader).await,
            other: Agent::connect(address, other).await,
            restricted: Agent::connect(address, restricted).await,
        }
    }

    pub(super) async fn close(self) {
        self.writer.close().await;
        self.reader.close().await;
        self.other.close().await;
        self.restricted.close().await;
    }

    pub(super) async fn reject_factor_parameters(&self, factor: &Value) {
        self.reader
            .reject("validate_factor", factor, "INVALID")
            .await;
    }

    pub(super) async fn reject_research_conflict(&self, request: &Value) {
        self.writer
            .reject("admit_research", request, "CONFLICT")
            .await;
    }

    pub(super) async fn reject_research_pin(&self, reader: &Agent, run: &str, pin: &str) {
        let args = json!({"run_id":run,"fingerprint":pin,"key":"statistics"});
        reader.reject("research_member", &args, "MISMATCH").await;
    }

    pub(super) async fn research_preparation(
        &self,
        factor: &Value,
        certificate: &Value,
        record: &Value,
        prepared: &Value,
        recovered: &Value,
        decision: &Value,
    ) {
        self.reader
            .check("validate_factor", factor, certificate)
            .await;
        self.other.reject("validate_factor", factor, "DENIED").await;
        self.writer
            .check("prepare_research", record, prepared)
            .await;
        let id = json!({"preparation_command_id":record["preparation_command_id"]});
        self.reader
            .check("research_preparation", &id, recovered)
            .await;
        self.restricted
            .reject("research_preparation", &id, "DENIED")
            .await;
        self.writer.check("issue_novelty", record, decision).await;
        self.reader.check("observe_novelty", record, decision).await;
        self.reader.reject("admit_research", record, "DENIED").await;
        for name in [
            "prepare_research",
            "observe_novelty",
            "issue_novelty",
            "admit_research",
        ] {
            self.restricted.reject(name, record, "DENIED").await;
        }
    }

    pub(super) async fn research_member(
        &self,
        reader: &Agent,
        run: &str,
        pin: &str,
        key: &str,
        member: &Value,
    ) {
        let args = json!({"run_id":run,"fingerprint":pin,"key":key});
        self.other.reject("research_member", &args, "DENIED").await;
        self.restricted
            .reject("research_member", &args, "DENIED")
            .await;
        reader.check("research_member", &args, member).await;
    }

    pub(super) async fn strategy_research(
        &self,
        strategy: &Value,
        detail: &Value,
        query: &Value,
        wrong: &Value,
        expected: &Value,
    ) {
        self.other
            .reject("inspect_strategy", strategy, "DENIED")
            .await;
        self.reader
            .check("inspect_strategy", strategy, detail)
            .await;
        let tool = "compare_strategy_research";
        self.restricted.reject(tool, query, "DENIED").await;
        self.other.reject(tool, query, "DENIED").await;
        self.reader.reject(tool, wrong, "MISMATCH").await;
        self.reader.check(tool, query, expected).await;
    }

    pub(super) async fn prepare_backtest(&self, prep: &Value, start: &Value) {
        self.writer.check("prepare_backtest", prep, start).await;
        self.reader.check("read_preparation", prep, start).await;
    }

    pub(super) async fn ready_backtest(&self, prep: &Value, ready: &Value) {
        self.writer.check("advance_backtest", prep, ready).await;
        self.reader.check("read_preparation", prep, ready).await;
    }

    pub(super) async fn submission_state(&self, id: &str, state: &str) {
        let args = json!({"command_id":id});
        let observed = self.reader.result("backtest_receipt", &args, false).await;
        assert_eq!(observed["state"], state);
        assert!(observed.get("receipt").is_none());
    }

    pub(super) async fn reject_confirmation(&self, body: &Value) {
        self.reader.reject("admit_backtest", body, "DENIED").await;
        self.other.reject("admit_backtest", body, "DENIED").await;
    }

    pub(super) async fn recover_reply(&self, id: &str, receipt: &Value) {
        let command = json!({"command_id":id});
        self.other
            .reject("backtest_receipt", &command, "DENIED")
            .await;
        self.reader
            .accepted("backtest_receipt", &command, receipt)
            .await;
    }

    pub(super) async fn confirm(&self, body: &Value, receipt: &Value) {
        self.writer.check("admit_backtest", body, receipt).await;
    }

    pub(super) async fn reject_conflict(&self, body: &Value) {
        self.writer.reject("admit_backtest", body, "CONFLICT").await;
    }

    pub(super) async fn statistics(&self, reader: &Agent, run: &str, pin: &str, result: &Value) {
        let args = json!({"run_id":run,"fingerprint":pin});
        self.other.reject("statistics", &args, "DENIED").await;
        let wrong = json!({"run_id":run,"fingerprint":"0".repeat(64)});
        reader.reject("statistics", &wrong, "MISMATCH").await;
        reader.check("statistics", &args, result).await;
    }

    pub(super) async fn cancelled(&self, job: RunCommandKind, status: &Value) {
        let run = json!({"run_id":status["run_id"]});
        let mut missing = json!({"run_id":status["run_id"],"fingerprint":"0".repeat(64)});
        let (read, result) = match job {
            RunCommandKind::Research => {
                missing["key"] = "statistics".into();
                ("research_run", "research_member")
            }
            RunCommandKind::Backtest => ("backtest_run", "statistics"),
        };
        self.reader.check(read, &run, status).await;
        self.reader
            .reject(result, &missing, "MISSING_EVIDENCE")
            .await;
    }
}

impl Api {
    pub(super) async fn admit_research_across_transports(&self, record: &Value) -> Value {
        let writer = &self.agents.writer;
        let receipt = match self.slot {
            "A" => {
                let receipt = self.post("research", record).await;
                writer.check("admit_research", record, &receipt).await;
                receipt
            }
            "B" => {
                let receipt = writer.result("admit_research", record, false).await;
                assert_eq!(self.post("research", record).await, receipt);
                receipt
            }
            _ => unreachable!(),
        };
        let mut conflict = record.clone();
        conflict["preparation_command_id"] = unique_command().as_str().into();
        writer.reject("admit_research", &conflict, "CONFLICT").await;
        receipt
    }

    pub(super) async fn reopen_publication(&self, receipt: &Value, status: &Value) -> Agent {
        let (lookup, read) = match status["kind"].as_str().unwrap() {
            "RESEARCH" => ("research_receipt", "research_run"),
            "BACKTEST" => ("backtest_receipt", "backtest_run"),
            _ => unreachable!(),
        };
        let command = json!({"command_id":receipt["command_id"]});
        let run = json!({"run_id":receipt["run_id"]});
        self.agents.other.reject(lookup, &command, "DENIED").await;
        self.agents.other.reject(read, &run, "DENIED").await;
        if status["kind"] == "RESEARCH" {
            self.agents
                .restricted
                .reject(lookup, &command, "DENIED")
                .await;
            self.agents.restricted.reject(read, &run, "DENIED").await;
        }
        // 新建传输、重新认证，只用原提交身份找回 Run 和固定发布。
        let reader = Agent::connect(self.address, &self.reader).await;
        reader.accepted(lookup, &command, receipt).await;
        reader.check(read, &run, status).await;
        reader
    }

    async fn post_mcp(&self, frame: &Value) -> reqwest::Response {
        self.client
            .post(format!("http://{}/mcp", self.address))
            .bearer_auth(&self.writer)
            .header("MCP-Protocol-Version", "2025-06-18")
            .header("Accept", "application/json, text/event-stream")
            .header("Content-Type", "application/json")
            .header("Connection", "close")
            .body(encode_record(frame, LIMIT).unwrap())
            .send()
            .await
            .unwrap()
    }

    // 首次回测提交或明确重放研究提交，只接收响应头。MCP 200 无法证明工具受理成功。
    pub(super) async fn submit_mcp(&self, tool: &str, body: &Value) -> Pending {
        let rpc_id = unique_command().as_str().to_owned();
        assert_ne!(body["command_id"], rpc_id);
        let call = json!({"jsonrpc":"2.0","id":rpc_id,"method":"tools/call",
            "params":{"name":tool,"arguments":body}});
        let response = self.post_mcp(&call).await;
        assert_eq!(response.status(), 200);
        Pending { rpc_id, response }
    }

    // 未取得 Run ID，只允许按原业务命令查证。跨主体回执不能泄露原提交或 Run。
    pub(super) async fn recover_mcp_backtest(&self, command_id: &Value) -> Value {
        let command = json!({"command_id":command_id});
        let reader = Agent::connect(self.address, &self.reader).await;
        let observed = reader.result("backtest_receipt", &command, false).await;
        reader.close().await;
        assert_eq!(observed["state"], "ACCEPTED");
        let receipt = &observed["receipt"];
        assert_eq!(receipt["command_id"], *command_id);
        self.agents
            .other
            .reject("backtest_receipt", &command, "DENIED")
            .await;
        let run = json!({"run_id":receipt["run_id"]});
        self.agents
            .other
            .reject("backtest_run", &run, "DENIED")
            .await;
        receipt.clone()
    }

    pub(super) async fn abandon_mcp_reply(
        &self,
        pending: Pending,
        job: RunCommandKind,
        receipt: &Value,
        active: &Value,
    ) {
        let (lookup, read) = match job {
            RunCommandKind::Research => ("research_receipt", "research_run"),
            RunCommandKind::Backtest => ("backtest_receipt", "backtest_run"),
        };
        // 计算子进程仍在等待 EOF。取消引用原 RPC ID，放弃响应正文后重建客户端。
        let cancellation = json!({"jsonrpc":"2.0","method":"notifications/cancelled",
            "params":{"requestId":pending.rpc_id}});
        assert_eq!(self.post_mcp(&cancellation).await.status(), 202);
        drop(pending.response);
        let writer = Agent::connect(self.address, &self.writer).await;
        writer
            .accepted(
                lookup,
                &json!({"command_id":receipt["command_id"]}),
                receipt,
            )
            .await;
        writer
            .check(read, &json!({"run_id":receipt["run_id"]}), active)
            .await;
        writer.close().await;
    }
}
