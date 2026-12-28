//! 只负责有界规范传输。拒绝内容还须由持有原件的父端独立复算。
use super::{
    frame::{INPUT, encode, invalid, read_frame, write_frame},
    sha256_hex,
};
use onlyalpha_json::{Value, json};
use onlyalpha_wasm_host::is_valid_sha256_hex;
use std::io::{self, Read, Write};

pub(super) const PROTOCOL: &str = "ONLYALPHA_SPOT_PIPE_V2";
pub(super) const META: usize = 16 * 1024;
pub(super) const BINDING: usize = 256 * 1024;
// One byte for the part index and four for the chunk index, inside the frame.
pub(super) const CHUNK: usize = INPUT - 5;
pub(super) fn purpose(validation: bool) -> &'static str {
    if validation {
        "BACKTEST_PREPARATION_VALIDATION"
    } else {
        "BACKTEST_EXECUTION"
    }
}

pub(super) fn descriptor((name, limit): (&str, usize), data: &[u8]) -> io::Result<Value> {
    if data.is_empty() || data.len() > limit {
        return Err(invalid());
    }
    Ok(json!({"name":name,"length":data.len(),"sha256":sha256_hex(data)}))
}

pub(super) fn lengths<const N: usize>(
    spec: &[(&str, usize); N],
    parts: &Value,
) -> io::Result<[usize; N]> {
    let list = parts
        .as_array()
        .filter(|list| list.len() == N)
        .ok_or_else(invalid)?;
    let mut result = [0; N];
    let mut total = 0usize;
    for (i, (&(name, limit), part)) in spec.iter().zip(list).enumerate() {
        let length = part["length"]
            .as_u64()
            .and_then(|x| usize::try_from(x).ok())
            .filter(|&x| x > 0 && x <= limit)
            .ok_or_else(invalid)?;
        let digest = part["sha256"]
            .as_str()
            .filter(|s| is_valid_sha256_hex(s))
            .ok_or_else(invalid)?;
        if part != &json!({"name":name,"length":length,"sha256":digest}) {
            return Err(invalid());
        }
        total = total.checked_add(length).ok_or_else(invalid)?;
        result[i] = length;
    }
    Ok(result)
}

fn chunk_prefix(part: u8, index: usize, len: usize) -> io::Result<[u8; 9]> {
    if !(1..=CHUNK).contains(&len) {
        return Err(invalid());
    }
    let mut prefix = [0; 9];
    prefix[..4].copy_from_slice(&u32::try_from(len + 5).map_err(|_| invalid())?.to_be_bytes());
    prefix[4] = part;
    prefix[5..].copy_from_slice(&u32::try_from(index).map_err(|_| invalid())?.to_be_bytes());
    Ok(prefix)
}

fn read_prefix(input: &mut impl Read, part: u8, index: usize, len: usize) -> io::Result<()> {
    let expected = chunk_prefix(part, index, len)?;
    let mut prefix = [0; 9];
    input.read_exact(&mut prefix)?;
    if prefix != expected {
        return Err(invalid());
    }
    Ok(())
}

pub(super) fn send_chunk(
    out: &mut impl Write,
    part: u8,
    index: usize,
    chunk: &[u8],
) -> io::Result<()> {
    out.write_all(&chunk_prefix(part, index, chunk.len())?)?;
    out.write_all(chunk)
}

pub(super) fn send(out: &mut impl Write, part: u8, data: &[u8]) -> io::Result<()> {
    for (index, chunk) in data.chunks(CHUNK).enumerate() {
        send_chunk(out, part, index, chunk)?;
    }
    out.flush()
}

pub(super) fn receive<const N: usize>(
    input: &mut impl Read,
    spec: &[(&str, usize); N],
    parts: &Value,
) -> io::Result<[Vec<u8>; N]> {
    let objects = receive_parts(input, spec, parts)?;
    eof(input)?;
    Ok(objects)
}

pub(super) fn receive_parts<const N: usize>(
    input: &mut impl Read,
    spec: &[(&str, usize); N],
    parts: &Value,
) -> io::Result<[Vec<u8>; N]> {
    let sizes = lengths(spec, parts)?;
    let mut objects: [Vec<u8>; N] = std::array::from_fn(|_| Vec::new());
    for (object, size) in objects.iter_mut().zip(sizes) {
        object
            .try_reserve_exact(size)
            .map_err(|_| io::Error::from(io::ErrorKind::OutOfMemory))?;
        object.resize(size, 0);
    }
    for (part, object) in objects.iter_mut().enumerate() {
        for (index, chunk) in object.chunks_mut(CHUNK).enumerate() {
            read_prefix(
                input,
                u8::try_from(part).map_err(|_| invalid())?,
                index,
                chunk.len(),
            )?;
            input.read_exact(chunk)?;
        }
        if parts[part]["sha256"] != sha256_hex(object) {
            return Err(invalid());
        }
    }
    Ok(objects)
}

pub(super) fn eof(input: &mut impl Read) -> io::Result<()> {
    if input.read(&mut [0])? != 0 {
        return Err(invalid());
    }
    Ok(())
}

pub(super) fn response_header(digest: &str, validation: bool, parts: Value) -> Value {
    json!({"protocol":PROTOCOL,"purpose":purpose(validation),"request_sha256":digest,
        "parts":parts,"end":true})
}

// 只有本进程从已核验原件写出的块可以成为候选。传输帧的声明不能触发扩容。
#[derive(Default)]
pub(crate) struct Blocks {
    pub(super) parts: Vec<Vec<u8>>,
    pub(super) len: usize,
    // 仅父端复算记录，不进入传输协议。
    pub(super) tail: [usize; 3],
}
pub(super) struct BlockWriter<'a, F> {
    pub(super) blocks: &'a mut Blocks,
    pub(super) reserve: F,
}
impl Write for Blocks {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        BlockWriter {
            blocks: self,
            reserve: |_| Ok(()),
        }
        .write(bytes)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
impl<F: FnMut(usize) -> io::Result<()>> Write for BlockWriter<'_, F> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.is_empty() {
            return Ok(0);
        }
        let blocks = &mut *self.blocks;
        // 一次只写当前块。write_all 在下一次调用申请新块，失败不会掩盖已写前缀。
        let used = blocks.parts.last().map_or(0, Vec::len);
        let new_block = used == 0 || used == CHUNK;
        let written = bytes
            .len()
            .min(if new_block { CHUNK } else { CHUNK - used });
        let next = blocks.len.checked_add(written).ok_or_else(invalid)?;
        if new_block {
            u32::try_from(blocks.parts.len()).map_err(|_| invalid())?;
            (self.reserve)(CHUNK)?;
            blocks.parts.try_reserve(1).map_err(io::Error::other)?;
            let mut part = Vec::new();
            part.try_reserve_exact(CHUNK).map_err(io::Error::other)?;
            blocks.parts.push(part);
        }
        let part = blocks.parts.last_mut().ok_or_else(invalid)?;
        part.extend_from_slice(&bytes[..written]);
        blocks.len = next;
        Ok(written)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(crate) enum Members {
    Single(Vec<u8>),
    Spot(Blocks),
}
impl Members {
    #[cfg(test)]
    pub(super) fn check_meter(digest: &str, initial: usize, tail: &[u8]) -> io::Result<Value> {
        let mut blocks = Blocks {
            len: initial,
            ..Blocks::default()
        };
        blocks.write_all(tail)?;
        Self::Spot(blocks).header(digest, false)
    }

    pub(crate) fn len(&self) -> usize {
        match self {
            Self::Single(bytes) => bytes.len(),
            Self::Spot(body) => body.len,
        }
    }
    pub(crate) fn chunks(&self) -> impl Iterator<Item = &[u8]> {
        let (one, parts): (&[u8], &[Vec<u8>]) = match self {
            Self::Single(bytes) => (bytes, &[]),
            Self::Spot(body) => (&[], &body.parts),
        };
        one.chunks(CHUNK).chain(parts.iter().map(Vec::as_slice))
    }
    pub(crate) fn digest(&self) -> String {
        use sha2::{Digest, Sha256};
        let mut hash = Sha256::new();
        for part in self.chunks() {
            hash.update(part);
        }
        hash.finalize().iter().map(|b| format!("{b:02x}")).collect()
    }
    fn header(&self, digest: &str, validation: bool) -> io::Result<Value> {
        success_header(digest, validation, self.len(), self.digest())
    }
}

pub(super) fn success_header(
    digest: &str,
    validation: bool,
    length: usize,
    sha256: String,
) -> io::Result<Value> {
    if length == 0 || validation && length > BINDING {
        return Err(invalid());
    }
    let name = if validation {
        "validation"
    } else {
        "completion"
    };
    Ok(response_header(
        digest,
        validation,
        json!([{"name":name,"length":length,"sha256":sha256}]),
    ))
}

pub(super) fn success_body(
    output: &mut impl Read,
    header: &Value,
    digest: &str,
    validation: bool,
    expected: &Members,
) -> io::Result<()> {
    if *header != expected.header(digest, validation)? {
        return Err(invalid());
    }
    let mut scratch = [0; 16 * 1024];
    for (index, chunk) in expected.chunks().enumerate() {
        read_prefix(output, 0, index, chunk.len())?;
        for window in chunk.chunks(scratch.len()) {
            let buf = &mut scratch[..window.len()];
            output.read_exact(buf)?;
            if buf != window {
                return Err(invalid());
            }
        }
    }
    eof(output)
}

pub(super) fn write_success(
    out: &mut impl Write,
    digest: &str,
    validation: bool,
    body: &Members,
) -> io::Result<()> {
    write_frame(out, &encode(&body.header(digest, validation)?, META)?)?;
    for (index, chunk) in body.chunks().enumerate() {
        send_chunk(out, 0, index, chunk)?;
    }
    out.flush()
}

fn rejection_header(digest: &str, error: Value) -> Value {
    let mut header = response_header(digest, false, json!([]));
    header["error"] = error;
    header
}

pub(super) fn write_rejection(out: &mut impl Write, digest: &str, error: Value) -> io::Result<()> {
    write_frame(out, &encode(&rejection_header(digest, error), META)?)
}

// 读帧只证明封套与派发请求相符。有效拒绝还要逐字段匹配父端独立复算的错误。
pub(super) fn check_rejection(expected: Option<&Value>, received: &Value) -> io::Result<()> {
    if expected != Some(received) {
        return Err(invalid());
    }
    Ok(())
}

pub(super) fn read_response(
    input: &mut impl Read,
    digest: &str,
    validation: bool,
) -> io::Result<Result<Value, Value>> {
    let mut header = read_frame(input, META, false)?;
    if let Some(error) = header.get("error") {
        eof(input)?;
        if validation || !error.is_object() || header != rejection_header(digest, error.clone()) {
            return Err(invalid());
        }
        return Ok(Err(header["error"].take()));
    }
    if header != response_header(digest, validation, header["parts"].clone()) {
        return Err(invalid());
    }
    Ok(Ok(header))
}
