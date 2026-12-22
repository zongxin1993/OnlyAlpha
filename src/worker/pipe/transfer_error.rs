use super::Failure;
use std::io;

// 本机缺证既不能证明对端违规，也不能证明原进程丢失。只有前一种枚举分支能写入失败事实。
pub(crate) enum TransferError {
    Confirmed(Failure),
    Unverified(String),
}

impl From<Failure> for TransferError {
    fn from(error: Failure) -> Self {
        Self::Confirmed(error)
    }
}

pub(super) fn transport(error: io::Error) -> TransferError {
    match error.kind() {
        io::ErrorKind::OutOfMemory => TransferError::Unverified("FRAME_ALLOCATION".into()),
        io::ErrorKind::InvalidData => Failure::Protocol.into(),
        _ => Failure::Process.into(),
    }
}
