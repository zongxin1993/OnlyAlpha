use super::{OnlyEvent, OnlyEventError, OnlyEventPayload, payload_record};
use onlyalpha_json::{JsonError, JsonLimits, Number, Value, check_encoding_limits, encode, json};

pub(super) const EVENT_LIMITS: JsonLimits = JsonLimits {
    max_input_bytes: 8 * 1024 * 1024,
    max_output_bytes: 8 * 1024 * 1024,
    max_depth: 64,
    max_nodes: 262_144,
    max_object_members: 65_536,
    max_errors: 4,
    max_number_bytes: 4096,
    max_abs_exponent: Some(4096),
};

fn record_error(error: impl std::fmt::Display) -> OnlyEventError {
    OnlyEventError::Record(error.to_string())
}

pub(super) fn read(input: &str, limits: &JsonLimits) -> Result<OnlyEvent, OnlyEventError> {
    let event = decode(input, limits)?;
    // 以领域构造后的实际记录计量，读取成功后仍可在相同限额内写出。
    let normalized = bounded_record(&event, limits)?;
    check_encoding_limits(&normalized, limits).map_err(record_error)?;
    Ok(event)
}

#[cfg(not(target_arch = "wasm32"))]
fn decode(input: &str, limits: &JsonLimits) -> Result<OnlyEvent, OnlyEventError> {
    use onlyalpha_json::{SchemaCatalog, SchemaLimits, SchemaResource};
    use std::sync::OnceLock;

    const EVENT: SchemaResource<'_> = SchemaResource {
        id: "urn:onlyalpha:json:event:2",
        json: include_str!("../../../contracts/json/event/event.schema.json"),
    };
    const BAR: SchemaResource<'_> = SchemaResource {
        id: "urn:onlyalpha:json:domain:bar:1",
        json: include_str!("../../../contracts/json/domain/bar.schema.json"),
    };
    const SCHEMA_LIMITS: SchemaLimits = SchemaLimits {
        document: JsonLimits {
            max_input_bytes: 32 * 1024,
            ..EVENT_LIMITS
        },
        max_resources: 2,
        max_total_bytes: 64 * 1024,
        max_regex_bytes: 64 * 1024,
        max_regex_backtracks: 10_000,
    };
    static CATALOG: OnceLock<Result<SchemaCatalog, JsonError>> = OnceLock::new();

    let document = CATALOG
        .get_or_init(|| SchemaCatalog::compile(&[EVENT, BAR], &SCHEMA_LIMITS))
        .as_ref()
        .map_err(record_error)?
        .parse_and_validate(EVENT.id, input.as_bytes(), limits)
        .map_err(record_error)?;
    OnlyEvent::from_record(document.value())
}

#[cfg(target_arch = "wasm32")]
fn decode(input: &str, limits: &JsonLimits) -> Result<OnlyEvent, OnlyEventError> {
    let record = onlyalpha_json::parse_value(input.as_bytes(), limits).map_err(record_error)?;
    OnlyEvent::from_record(&record)
}

pub(super) fn write(event: &OnlyEvent, limits: &JsonLimits) -> Result<String, OnlyEventError> {
    let record = bounded_record(event, limits)?;
    let bytes = encode(&record, limits).map_err(record_error)?;
    String::from_utf8(bytes).map_err(|_| record_error(JsonError::Unavailable))
}

fn bounded_record(event: &OnlyEvent, limits: &JsonLimits) -> Result<Value, OnlyEventError> {
    let budget = payload_limits(event, limits).map_err(record_error)?;
    let payload = match event.payload() {
        OnlyEventPayload::Bar(bar) => payload_record(
            "OnlyBar",
            bar.to_record_with_limits(&budget).map_err(record_error)?,
        ),
        OnlyEventPayload::Mapping(value) => {
            check_encoding_limits(value, &budget).map_err(record_error)?;
            payload_record("mapping", json!(value))
        }
        OnlyEventPayload::Scalar(value) => {
            check_encoding_limits(value, &budget).map_err(record_error)?;
            if value
                .as_number()
                .is_some_and(|n| n.as_str().parse::<Number>().is_err())
            {
                return Err(record_error("invalid JSON numeric token"));
            }
            payload_record("scalar", json!(value))
        }
    };
    Ok(event.record_with_payload(payload))
}

pub(super) fn payload_limits(
    event: &OnlyEvent,
    limits: &JsonLimits,
) -> Result<JsonLimits, JsonError> {
    let sequence_digits = usize::try_from(event.sequence().bits().div_ceil(4).max(1))
        .map_err(|_| JsonError::ResourceLimit)?;
    let metadata = event.metadata();
    if sequence_digits > limits.max_number_bytes || metadata.len() > limits.max_object_members {
        return Err(JsonError::ResourceLimit);
    }
    // 先扣除确定占用的字节。转义、对象外壳和序列的实际长度由最终编码核对。
    let remaining = [
        sequence_digits,
        event.event_type().value().len(),
        event.source().value().len(),
    ]
    .into_iter()
    .chain(
        metadata
            .iter()
            .flat_map(|(key, value)| [key.len(), value.len()]),
    )
    .try_fold(limits.max_output_bytes, usize::checked_sub)
    .ok_or(JsonError::ResourceLimit)?;

    Ok(JsonLimits {
        max_output_bytes: remaining,
        max_depth: limits
            .max_depth
            .checked_sub(2)
            .ok_or(JsonError::ResourceLimit)?,
        ..limits.clone()
    })
}
