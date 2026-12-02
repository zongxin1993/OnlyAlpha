use super::{PipelineResult, bad, digest_bytes, validate_digest};
use onlyalpha_json::{Document, JsonError, JsonLimits, Value, encode};

const MAX_CHECKPOINT_BYTES: usize = 64 * 1024 * 1024;
pub(super) const CHECKPOINT_LIMITS: JsonLimits = JsonLimits {
    max_input_bytes: MAX_CHECKPOINT_BYTES,
    max_output_bytes: MAX_CHECKPOINT_BYTES,
    max_depth: 127,
    max_nodes: MAX_CHECKPOINT_BYTES,
    max_object_members: MAX_CHECKPOINT_BYTES,
    max_errors: 4,
    max_number_bytes: 4096,
    max_abs_exponent: Some(4096),
};

pub(super) fn bound_component(
    value: Value,
    limits: &JsonLimits,
    depth: usize,
    remaining: &mut usize,
) -> PipelineResult<Value> {
    let size = limits.max_depth.checked_sub(depth).and_then(|max_depth| {
        let component_limits = JsonLimits {
            max_depth,
            max_output_bytes: *remaining,
            ..limits.clone()
        };
        encode(&value, &component_limits)
            .ok()
            .map(|bytes| bytes.len())
    });
    if let Some(size) = size {
        *remaining -= size;
        Ok(value)
    } else {
        discard_tree(value);
        Err(bad())
    }
}

fn discard_tree(value: Value) {
    // 拒绝的端口值可能超过深度限制，拆开容器再析构。
    let mut pending = vec![value];
    while let Some(value) = pending.pop() {
        match value {
            Value::Array(values) => pending.extend(values),
            Value::Object(fields) => pending.extend(fields.into_iter().map(|(_, value)| value)),
            _ => {}
        }
    }
}

pub(super) fn read(
    bytes: &[u8],
    expected_digest: &str,
    limits: &JsonLimits,
) -> PipelineResult<Document> {
    validate_digest(expected_digest)?;
    if bytes.len() > limits.max_input_bytes || digest_bytes(bytes) != expected_digest {
        return Err(bad());
    }
    let document = parse_checkpoint(bytes, limits).map_err(|_| bad())?;
    if encode(document.value(), limits).map_err(|_| bad())? != bytes {
        return Err(bad());
    }
    Ok(document)
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn parse_checkpoint(bytes: &[u8], limits: &JsonLimits) -> Result<Document, JsonError> {
    use onlyalpha_json::{SchemaCatalog, SchemaLimits, SchemaResource};
    use std::sync::OnceLock;

    const CHECKPOINT: SchemaResource<'_> = SchemaResource {
        id: "urn:onlyalpha:json:market-data:pipeline-checkpoint:3",
        json: include_str!("../../../contracts/json/market-data/pipeline-checkpoint.schema.json"),
    };
    const BAR: SchemaResource<'_> = SchemaResource {
        id: "urn:onlyalpha:json:domain:bar:1",
        json: include_str!("../../../contracts/json/domain/bar.schema.json"),
    };
    const SCHEMA_LIMITS: SchemaLimits = SchemaLimits {
        document: JsonLimits {
            max_input_bytes: 32 * 1024,
            ..CHECKPOINT_LIMITS
        },
        max_resources: 2,
        max_total_bytes: 64 * 1024,
        max_regex_bytes: 64 * 1024,
        max_regex_backtracks: 10_000,
    };
    static CATALOG: OnceLock<Result<SchemaCatalog, JsonError>> = OnceLock::new();

    CATALOG
        .get_or_init(|| SchemaCatalog::compile(&[CHECKPOINT, BAR], &SCHEMA_LIMITS))
        .as_ref()
        .map_err(Clone::clone)?
        .parse_and_validate(CHECKPOINT.id, bytes, limits)
}

#[cfg(target_arch = "wasm32")]
fn parse_checkpoint(bytes: &[u8], limits: &JsonLimits) -> Result<Document, JsonError> {
    onlyalpha_json::parse(bytes, limits)
}
