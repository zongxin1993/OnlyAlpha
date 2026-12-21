//! 只在原子进程已回收、收发任务已汇合后，联合判定退出证明和复核结果。
use std::process::ExitStatus;

pub(super) enum Decision<T, E> {
    Candidate(T),
    Execution,
    Protocol,
    Process,
    Unverified,
    Failed(E),
}

pub(super) fn classify<T, E>(
    status: ExitStatus,
    operation: Option<Result<Option<T>, E>>,
) -> Decision<T, E> {
    match operation {
        Some(Ok(Some(response))) if status.success() => Decision::Candidate(response),
        Some(Ok(None)) if status.code() == Some(1) => Decision::Execution,
        Some(Ok(None)) if status.success() => Decision::Protocol,
        Some(Err(error)) => Decision::Failed(error),
        None if status.success() => Decision::Unverified,
        _ => Decision::Process,
    }
}
