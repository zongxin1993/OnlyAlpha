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

#[derive(Default)]
struct ActiveRequests {
    ordinary: BTreeSet<String>,
    preparation_cancel: Option<String>,
}

impl ActiveRequests {
    fn begin(
        &mut self,
        id: &str,
        operation: Operation,
        cancelling: Option<&str>,
    ) -> Result<(), AdmissionError> {
        if self.ordinary.contains(id)
            || self.preparation_cancel.as_deref() == Some(id)
            || cancelling == Some(id)
        {
            return Err(AdmissionError::Conflict);
        }
        if operation == Operation::Cancel {
            return Ok(());
        }
        // 准备取消保留一个在途位置，实际写事务仍共用原来的普通写位。
        if operation == Operation::CancelPreparation {
            if self.preparation_cancel.is_some() {
                return Err(AdmissionError::Unavailable);
            }
            self.preparation_cancel = Some(id.to_owned());
            return Ok(());
        }
        if self.ordinary.len() >= ACTIVE_LIMIT {
            return Err(AdmissionError::Unavailable);
        }
        self.ordinary.insert(id.to_owned());
        Ok(())
    }

    fn finish(&mut self, id: &str) {
        if self.preparation_cancel.as_deref() == Some(id) {
            self.preparation_cancel = None;
        } else {
            self.ordinary.remove(id);
        }
    }
}

type Reply = (String, Frame, bool);

pub(super) enum Event {
    Write(WriteTurn),
    Cancel(crate::http::CancelCall),
    Recheck,
    Completed,
}

enum Service {
    Pipe(Arc<Application>),
    Http(crate::http::Endpoint),
}

pub(super) struct Server {
    service: Service,
    writable: bool,
    active: ActiveRequests,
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
            service: Service::Pipe(Arc::new(application)),
            active: ActiveRequests::default(),
            requests: JoinSet::new(),
            turns,
        })
    }

    pub async fn http() -> Result<(Self, std::net::SocketAddr), String> {
        let (writer, turns) = ControlWriter::scheduled();
        let http = crate::http::Endpoint::open(Arc::new(writer)).await?;
        let address = http.address;
        Ok((
            Self {
                writable: false,
                service: Service::Http(http),
                active: ActiveRequests::default(),
                requests: JoinSet::new(),
                turns,
            },
            address,
        ))
    }

    pub fn pending(&self) -> bool {
        !self.requests.is_empty() || matches!(&self.service,Service::Http(e) if e.pending())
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
        if let Err(error) = self.active.begin(&request.id, operation, cancelling) {
            reject(error);
        } else if operation == Operation::Cancel {
            return Some(request);
        } else {
            let Service::Pipe(app) = &self.service else {
                reject(AdmissionError::Denied);
                return None;
            };
            let app = app.clone();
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
        if let Service::Http(endpoint) = &mut self.service {
            use crate::http::Progress;
            return tokio::select! {
                Some(turn)=self.turns.recv()=>Ok(Event::Write(turn)),
                update=endpoint.next(output.is_draining())=>Ok(match update?{
                    Progress::Done=>Event::Completed,
                    Progress::Rescan=>Event::Recheck,
                    Progress::Cancel(call)=>Event::Cancel(call),
                })
            };
        }
        tokio::select! {
            Some(turn) = self.turns.recv() => Ok(Event::Write(turn)),
            Some(result) = self.requests.join_next() => {
                let (id, frame, recheck) = result.map_err(|_| "应用调用异常结束，请按原身份查证。")?;
                self.active.finish(&id);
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
        match self.service {
            Service::Pipe(app) => app.close().await.map_err(|e| e.to_string())?,
            Service::Http(endpoint) => endpoint.close().await?,
        }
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
        publication::report_frame()
    } else {
        OperatorRequest::FRAME_LIMIT
    };
    let mut bytes = encode_record(&envelope, limit).unwrap_or_else(|_| {
        let error = if matches!(operation, Operation::Update | Operation::CancelPreparation) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preparation_cancel_keeps_its_own_slot_without_bypassing_request_identity() {
        let cancel = Operation::parse("cancel_backtest_preparation", true).unwrap();
        let mut active = ActiveRequests::default();
        for index in 0..8 {
            active
                .begin(&index.to_string(), Operation::Snapshot, None)
                .unwrap();
        }
        assert_eq!(
            active.begin("9", Operation::Update, None),
            Err(AdmissionError::Unavailable)
        );
        assert_eq!(
            active.begin("0", cancel, None),
            Err(AdmissionError::Conflict)
        );
        active.begin("cancel", cancel, None).unwrap();
        assert_eq!(
            active.begin("cancel", Operation::Cancel, None),
            Err(AdmissionError::Conflict)
        );
        assert_eq!(
            active.begin("next", cancel, None),
            Err(AdmissionError::Unavailable)
        );
        active.finish("0");
        assert_eq!(
            active.begin("next", cancel, None),
            Err(AdmissionError::Unavailable)
        );
        active.begin("9", Operation::Update, None).unwrap();
        active.begin("run", Operation::Cancel, None).unwrap();
        active.finish("cancel");
        assert_eq!(
            active.begin("run", cancel, Some("run")),
            Err(AdmissionError::Conflict)
        );
        active.begin("next", cancel, Some("run")).unwrap();
    }
}
