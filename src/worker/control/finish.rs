use super::{Stopped, TransferError};

// 外层错误要求隔离原槽。只有确证的终态才能排入 Finish。
pub(super) fn decide<T>(
    joined_on_cancel: bool,
    outcome: Result<T, TransferError>,
) -> Result<Result<T, Stopped>, String> {
    match outcome {
        Err(TransferError::Unverified(reason)) => Err(reason),
        _ if joined_on_cancel => Ok(Err(Stopped::Cancelled)),
        Err(TransferError::Confirmed(failure)) => Ok(Err(Stopped::Failed(failure))),
        Ok(done) => Ok(Ok(done)),
    }
}
