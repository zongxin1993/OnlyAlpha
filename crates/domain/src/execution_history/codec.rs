//! 分钟原件的独立压缩页。正文摘要始终取自未压缩的规范 JSON。
use super::HistoryError;
use base64::{Engine, engine::general_purpose::STANDARD};
use flate2::{Compression, Decompress, FlushDecompress, Status, write::ZlibEncoder};
use serde_json::{Value, json};
use std::io::Write;

pub fn encode_page_body(raw: &[u8]) -> Value {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(raw).expect("in-memory page");
    let data = encoder.finish().expect("in-memory page");
    let mut out = json!({"encoding":"ZLIB_BASE64_V1","bytes":raw.len()});
    out["data"] = Value::String(STANDARD.encode(data));
    out
}

/// 根据所属契约给出单页上限。要求完整的唯一 zlib 流，校验输出长度并拒绝尾随字节。
pub fn decode_page_body(body: &Value, maximum: usize) -> Result<Vec<u8>, HistoryError> {
    let invalid = HistoryError::InvalidRecord;
    if body.as_object().map(|v| v.len()) != Some(3) || body["encoding"] != "ZLIB_BASE64_V1" {
        return Err(invalid);
    }
    let size = body["bytes"]
        .as_u64()
        .and_then(|v| usize::try_from(v).ok())
        .filter(|n| *n > 0 && *n <= maximum)
        .ok_or(invalid)?;
    let encoded = body["data"]
        .as_str()
        .filter(|s| s.len() <= size.saturating_mul(2).saturating_add(128))
        .ok_or(invalid)?;
    let data = STANDARD.decode(encoded).map_err(|_| invalid)?;
    let mut raw = Vec::new();
    let capacity = size.checked_add(1).ok_or(invalid)?;
    raw.try_reserve_exact(capacity)
        .map_err(|_| HistoryError::Allocation)?;
    raw.resize(capacity, 0);
    let mut decoder = Decompress::new(true);
    let done = decoder
        .decompress(&data, &mut raw, FlushDecompress::Finish)
        .map_err(|_| invalid)?;
    if done != Status::StreamEnd
        || decoder.total_in() != data.len() as u64
        || decoder.total_out() != size as u64
    {
        return Err(invalid);
    }
    raw.truncate(size);
    Ok(raw)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn page_codec_requires_exact_length_and_one_complete_stream() {
        let raw = vec![b'x'; 1 << 18];
        let page = encode_page_body(&raw);
        assert_eq!(decode_page_body(&page, raw.len()).unwrap(), raw);
        assert!(decode_page_body(&page, raw.len() - 1).is_err());
        for size in [1, raw.len() - 1, raw.len() + 1, usize::MAX] {
            let mut bad = page.clone();
            bad["bytes"] = json!(size);
            assert!(decode_page_body(&bad, raw.len() + 1).is_err());
        }
        let bytes = STANDARD.decode(page["data"].as_str().unwrap()).unwrap();
        for changed in [
            &bytes[..bytes.len() - 1],
            &[bytes.as_slice(), bytes.as_slice()].concat(),
            &[bytes.as_slice(), &[0]].concat(),
        ] {
            let mut bad = page.clone();
            bad["data"] = json!(STANDARD.encode(changed));
            assert!(decode_page_body(&bad, raw.len()).is_err());
        }
    }
}
