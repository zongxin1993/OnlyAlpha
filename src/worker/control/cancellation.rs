//! 普通控制位只保留一个取消请求。请求身份持续保留到答复或排空。
use super::{AdmissionError, CommandId, RunCommandKind};

pub(super) struct Cancellation {
    request: String,
    command: CommandId,
    kind: RunCommandKind,
    started: bool,
}

impl Cancellation {
    pub(super) fn request_id(&self) -> &str {
        &self.request
    }

    pub(super) fn new(request: String, command: CommandId, kind: RunCommandKind) -> Self {
        Self {
            request,
            command,
            kind,
            started: false,
        }
    }

    pub(super) async fn submit<T>(
        pending: &mut Option<Self>,
        write: impl AsyncFnOnce(&CommandId, RunCommandKind) -> T,
    ) -> Result<(String, CommandId, T), &'static str> {
        let cancel = pending.as_mut().ok_or("取消请求缺失。")?;
        if cancel.started {
            return Err("取消结果未明，禁止重发。");
        }
        // 外层时隙超时会丢弃整个 Future。首次轮询后把在途标记留在原控制位，
        // 直到写会话返回明确答复，排空时才能区分未开始和结果未知。
        cancel.started = true;
        let result = write(&cancel.command, cancel.kind).await;
        let cancel = pending.take().ok_or("取消请求缺失。")?;
        Ok((cancel.request, cancel.command, result))
    }

    pub(super) fn interrupted(self) -> (String, AdmissionError) {
        let error = if self.started {
            AdmissionError::OutcomeUnknown
        } else {
            AdmissionError::Unavailable
        };
        (self.request, error)
    }
}
