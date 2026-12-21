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
