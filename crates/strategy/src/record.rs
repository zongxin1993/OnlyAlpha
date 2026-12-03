use serde_json::Value;
use sha2::{Digest, Sha256};

pub fn record_fingerprint(v: &Value) -> String {
    content_fingerprint(&onlyalpha_json::compact_bytes(v))
}
pub(crate) fn content_fingerprint(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
