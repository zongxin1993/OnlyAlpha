use crate::{JsonError, JsonLimits, Number, Value, parse_value};
// The compact persistence formats read by a Serde Value reader admit at most
// 127 nested containers. The scalar inside the innermost one is not a container.
pub(crate) const MAX_RECORD_CONTAINERS: usize = 127;

/// Check that an internal compact persistence record can be re-read unchanged.
/// This admits exact Numbers and rejects objects whose first key was reserved
/// by the original record reader. General JSON documents use `parse_value`.
pub fn validate_record(record: &Value) -> Result<(), JsonError> {
    validate_record_at(record, 0)
}

pub(crate) fn validate_record_at(record: &Value, depth: usize) -> Result<(), JsonError> {
    if depth > MAX_RECORD_CONTAINERS {
        return Err(JsonError::ResourceLimit);
    }
    check_record(record, depth, true)
}

pub(crate) fn check_first_key(key: &str) -> Result<(), JsonError> {
    match key {
        "$serde_json::private::Number" | "$serde_json::private::RawValue" => Err(JsonError::Syntax),
        _ => Ok(()),
    }
}

fn check_record(value: &Value, depth: usize, check_numbers: bool) -> Result<(), JsonError> {
    match value {
        Value::Number(number) if check_numbers => {
            if !number
                .as_str()
                .parse::<Number>()
                .is_ok_and(|parsed| &parsed == number)
            {
                return Err(JsonError::Syntax);
            }
        }
        Value::Array(_) | Value::Object(_) if depth == MAX_RECORD_CONTAINERS => {
            return Err(JsonError::ResourceLimit);
        }
        Value::Array(items) => {
            for item in items {
                check_record(item, depth + 1, check_numbers)?;
            }
        }
        Value::Object(fields) => {
            if let Some(key) = fields.keys().next() {
                check_first_key(key)?;
            }
            for value in fields.values() {
                check_record(value, depth + 1, check_numbers)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Read a persisted record with the original compact record representation rules.
/// The owning boundary determines byte equality, record shape and provenance.
pub fn parse_record(bytes: &[u8], max_bytes: usize) -> Result<Value, JsonError> {
    let value = parse_value(
        bytes,
        &JsonLimits {
            max_input_bytes: max_bytes,
            max_output_bytes: max_bytes,
            max_depth: MAX_RECORD_CONTAINERS,
            max_nodes: max_bytes,
            max_object_members: max_bytes,
            max_errors: 1,
            max_number_bytes: max_bytes,
            max_abs_exponent: None,
        },
    )?;
    check_record(&value, 0, false)?;
    Ok(value)
}

/// 只接受逐字节等于紧凑编码的持久化记录。普通文档仍用 parse_value。
/// 键有序且唯一、数字保真和完全消费均由重编码逐字比较确认。
pub fn parse_compact_record(bytes: &[u8], max_bytes: usize) -> Result<Value, JsonError> {
    if bytes.len() > max_bytes {
        return Err(JsonError::ResourceLimit);
    }
    // Serde 的 Value 读者会重解释两个保留键。含 '$' 或转义的输入走通用
    // 记录读者，避免在比较原文前就重解释伪装的 RawValue 或精确数字。
    let value = if bytes.contains(&b'$') || bytes.contains(&b'\\') {
        parse_record(bytes, max_bytes)?
    } else {
        // 此处的节点、对象成员和数字长度上限均等于字节预算。每个都至少
        // 占一个输入字节；容器深度仍由 Serde 及持久化记录规则核实。
        let value = serde_json::from_slice(bytes).map_err(|_| JsonError::Syntax)?;
        check_record(&value, 0, false)?;
        value
    };
    if !crate::compact_matches(&value, bytes) {
        return Err(JsonError::Syntax);
    }
    Ok(value)
}
