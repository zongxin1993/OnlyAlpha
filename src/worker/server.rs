//! 常驻控制宿主的可信适配器。请求帧不携带授权，就绪信号和任务诊断不充当任务查询。
use super::channel::{Frame, Reporter};
use crate::{
    admission::{
        AdmissionError, AuthenticatedSubject, OperatorRequest, admission_error,
        application::{Application, Operation},
    },
    publication,
    storage::{ControlWriter, WriteTurn},
};
use onlyalpha_json::{encode_record, json};
use std::{collections::BTreeSet, sync::Arc};
use tokio::{sync::mpsc, task::JoinSet};

const ACTIVE_LIMIT: usize = 8;

type Reply = (String, Frame, bool);

pub(super) enum Event {
    Write(WriteTurn),
    Recheck,
    Completed,
}

pub(super) struct Server {
    application: Arc<Application>,
    writable: bool,
    active: BTreeSet<String>,
    requests: JoinSet<Reply>,
    turns: mpsc::Receiver<WriteTurn>,
}

impl Server {
    pub fn open(subject: &AuthenticatedSubject) -> Result<Self, String> {
        let writable = match std::env::var("ONLYALPHA_SERVE_ACCESS").as_deref() {
            Ok("operate") => true,
            Ok("observe") | Err(std::env::VarError::NotPresent) => false,
            _ => return Err("常驻管道授权范围无效。".into()),
        };
        let (writer, turns) = ControlWriter::scheduled();
        let application = Application::open(subject, writer).map_err(|e| e.to_string())?;
        Ok(Self {
            writable,
            application: Arc::new(application),
            active: BTreeSet::new(),
            requests: JoinSet::new(),
            turns,
        })
    }

    pub fn pending(&self) -> bool {
        !self.requests.is_empty()
    }

    /// 取消已受理的作业必须通知同一个监督循环，不能只写数据库。
    pub fn dispatch(
        &mut self,
        request: OperatorRequest,
        output: &Reporter,
        cancelling: Option<&str>,
    ) -> Option<OperatorRequest> {
        let reject = |error| {
            output.report(json!({
                "request_id":request.id, "error":admission_error(error)
            }))
        };
        let operation = match Operation::parse(&request.op, self.writable) {
            Ok(operation) => operation,
            Err(error) => {
                reject(error);
                return None;
            }
        };
        if self.active.contains(&request.id) || cancelling == Some(request.id.as_str()) {
            reject(AdmissionError::Conflict);
        } else if operation == Operation::Cancel {
            return Some(request);
        } else if self.active.len() >= ACTIVE_LIMIT {
            reject(AdmissionError::Unavailable);
        } else {
            self.active.insert(request.id.clone());
            let app = self.application.clone();
            let writable = self.writable;
            // 只把短写事务交回调度器。文件读取、CPU 校验和编码不在心跳线程执行。
            self.requests.spawn_blocking(move || {
                tokio::runtime::Handle::current()
                    .block_on(handle(&app, request, operation, writable))
            });
        }
        None
    }

    pub async fn next(&mut self, output: &Reporter) -> Result<Event, String> {
        tokio::select! {
            Some(turn) = self.turns.recv() => Ok(Event::Write(turn)),
            Some(result) = self.requests.join_next() => {
                let (id, frame, recheck) = result.map_err(|_| "应用调用异常结束，请按原身份查证。")?;
                self.active.remove(&id);
                output.reply(frame);
                Ok(if recheck { Event::Recheck } else { Event::Completed })
            }
        }
    }

    pub async fn close(mut self, output: &Reporter) -> Result<(), String> {
        self.turns.close();
        while self.turns.try_recv().is_ok() {}
        let mut ok = true;
        while let Some(result) = self.requests.join_next().await {
            match result {
                Ok((_, frame, _)) => output.reply(frame),
                Err(_) => ok = false,
            }
        }
        self.application.close().await.map_err(|e| e.to_string())?;
        if !ok {
            return Err("应用调用异常结束，请按原身份查证。".into());
        }
        Ok(())
    }
}

async fn handle(
    app: &Application,
    request: OperatorRequest,
    operation: Operation,
    writable: bool,
) -> Reply {
    let result = app.execute(&request.op, &request.body, writable).await;
    let recheck =
        result.is_ok() && matches!(request.op.as_str(), "admit_research" | "admit_backtest");
    let mut envelope = json!({"request_id":request.id});
    let mut hold = None;
    match result {
        Ok((value, reservation)) => {
            envelope["result"] = value;
            hold = reservation;
        }
        Err(error) => envelope["error"] = error,
    }
    let limit = if hold.is_some() {
        publication::REPORT_FRAME
    } else {
        OperatorRequest::FRAME_LIMIT
    };
    let mut bytes = encode_record(&envelope, limit).unwrap_or_else(|_| {
        let error = if operation == Operation::Update {
            AdmissionError::OutcomeUnknown
        } else {
            AdmissionError::Unavailable
        };
        encode_record(
            &json!({"request_id":request.id,"error":admission_error(error)}),
            2047,
        )
        .expect("请求身份和错误消息均有界")
    });
    bytes.push(b'\n');
    (request.id, Frame(bytes, hold), recheck)
}
