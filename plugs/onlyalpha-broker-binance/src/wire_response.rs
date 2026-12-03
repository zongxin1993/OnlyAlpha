use crate::{Result, err};
use onlyalpha_broker::DispatchResult;
use onlyalpha_json::JsonLimits;
use serde_json::Value;
pub fn error_outcome(status: u16, code: Option<i64>) -> DispatchResult {
    match (status, code) {
        // 明确的签名、时钟、权限或参数拦截；未知 code、重复 client 和代理错误保留原操作。
        (
            400 | 401 | 403,
            Some(
                -1021 | -1022 | -1100 | -1101 | -1102 | -1103 | -1104 | -1105 | -1106 | -1111
                | -1114 | -1115 | -1116 | -1117 | -1121 | -1130 | -2014 | -2015,
            ),
        ) => DispatchResult::Rejected,
        _ => DispatchResult::Unknown,
    }
}
pub fn wire_json(bytes: &[u8]) -> Result<Value> {
    const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
    if bytes.is_empty() || bytes.len() > MAX_RESPONSE_BYTES {
        return Err(err("BINANCE_RESPONSE_SIZE"));
    }
    std::str::from_utf8(bytes).map_err(|_| err("BINANCE_RESPONSE_UTF8"))?;
    let limits = JsonLimits {
        max_input_bytes: MAX_RESPONSE_BYTES,
        max_output_bytes: MAX_RESPONSE_BYTES,
        max_depth: 127,
        max_nodes: bytes.len(),
        max_object_members: bytes.len(),
        max_errors: 1,
        max_number_bytes: bytes.len(),
        // 精确读取数字，有限下溢仍可用于响应证据。
        max_abs_exponent: None,
    };
    let decoded =
        onlyalpha_json::parse_value_with_work_limit(bytes, &limits, bytes.len().saturating_mul(16))
            .map_err(|_| err("BINANCE_RESPONSE_AMBIGUOUS"))?;
    // 已发送操作的结果必须先满足整份正文的证据准入条件。
    if has_nonfinite_decimal(&decoded) {
        return Err(err("BINANCE_RESPONSE_AMBIGUOUS"));
    }
    let admitted: Value =
        serde_json::from_slice(bytes).map_err(|_| err("BINANCE_RESPONSE_JSON"))?;
    if decoded != admitted {
        return Err(err("BINANCE_RESPONSE_AMBIGUOUS"));
    }
    Ok(decoded)
}

fn has_nonfinite_decimal(value: &Value) -> bool {
    match value {
        Value::Number(n) => {
            n.as_str().contains(['.', 'e', 'E']) && n.as_f64().is_none_or(|n| !n.is_finite())
        }
        Value::Array(items) => items.iter().any(has_nonfinite_decimal),
        Value::Object(fields) => fields.values().any(has_nonfinite_decimal),
        _ => false,
    }
}
