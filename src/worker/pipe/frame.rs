//! 有界规范帧和研究末帧。读取最后一帧时同时核对 EOF。
use onlyalpha_json::{Value, encode_record, json, parse_record};
use std::io::{self, Read, Write};

pub(crate) const INPUT: usize = 1024 * 1024;
// 研究末帧含全窗特征、标签、统计及证明，父子两端共用此界限。
pub(super) const OUTPUT: usize = 8 * 1024 * 1024;
pub(super) const VERSION: &str = "ONLYALPHA_TIME_SERIES_PIPE_V1";

pub(crate) fn encode(value: &Value, limit: usize) -> io::Result<Vec<u8>> {
    encode_record(value, limit).map_err(|_| invalid())
}

pub(super) fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

pub(super) fn write_frame(out: &mut impl Write, bytes: &[u8]) -> io::Result<()> {
    let size = u32::try_from(bytes.len()).map_err(|_| invalid())?;
    out.write_all(&size.to_be_bytes())?;
    out.write_all(bytes)?;
    out.flush()
}

pub(crate) fn read_frame(input: &mut impl Read, limit: usize, last: bool) -> io::Result<Value> {
    let mut length = [0; 4];
    input.read_exact(&mut length)?;
    let length = u32::from_be_bytes(length) as usize;
    if length == 0 || length > limit {
        return Err(invalid());
    }
    let mut data = Vec::new();
    data.try_reserve_exact(length)
        .map_err(|_| io::Error::from(io::ErrorKind::OutOfMemory))?;
    data.resize(length, 0);
    input.read_exact(&mut data)?;
    if last && input.read(&mut [0])? != 0 {
        return Err(invalid());
    }
    let value = parse_record(&data, limit).map_err(|_| invalid())?;
    if encode(&value, limit)? != data {
        return Err(invalid());
    }
    Ok(value)
}

pub(super) fn response(digest: &str, members: Value) -> Value {
    json!({"protocol":VERSION,"request_sha256":digest,"members":members,"end":true})
}

pub(super) fn rejected(digest: &str) -> Value {
    json!({"protocol":VERSION,"request_sha256":digest,"error":"RESEARCH_EXECUTION_REJECTED","end":true})
}

pub(super) fn write_research_result<E>(
    out: &mut impl Write,
    digest: &str,
    members: Result<Value, E>,
) -> io::Result<()> {
    let Ok(members) = members else {
        write_frame(out, &encode(&rejected(digest), OUTPUT)?)?;
        return Err(invalid());
    };
    write_frame(out, &encode(&response(digest, members), OUTPUT)?)
}
