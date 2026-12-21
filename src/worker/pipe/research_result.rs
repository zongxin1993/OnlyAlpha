//! 先核对原请求，再由父端独立复算。即使研究内容相同，也不能复用另一尝试的末帧。
use super::frame::{OUTPUT, VERSION, encode, invalid, rejected};
use onlyalpha_json::Value;
use onlyalpha_runtime::research::time_series::Completion;
use std::io;

pub(super) fn verify<E>(
    digest: &str,
    reply: &Value,
    replay: impl FnOnce() -> Result<Completion, E>,
) -> io::Result<Option<Vec<u8>>> {
    let fields = reply.as_object().ok_or_else(invalid)?;
    if fields.len() != 4
        || reply["protocol"] != VERSION
        || reply["request_sha256"] != digest
        || reply["end"] != true
    {
        return Err(invalid());
    }
    if let Some(members) = fields.get("members") {
        let expected = replay().map_err(|_| invalid())?;
        expected.verify_members(members).map_err(|_| invalid())?;
        return encode(&expected.into_members(), OUTPUT).map(Some);
    }
    if reply == &rejected(digest) && replay().is_err() {
        return Ok(None);
    }
    Err(invalid())
}
