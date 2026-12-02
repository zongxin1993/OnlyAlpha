use super::{OnlyMarketDataSnapshot, OnlyMarketDataStateError, invalid};
use onlyalpha_json::{Document, JsonError, JsonLimits, check_encoding_limits, encode};

const MAX_SNAPSHOT_BYTES: usize = 64 * 1024 * 1024;
pub(super) const SNAPSHOT_LIMITS: JsonLimits = JsonLimits {
    max_input_bytes: MAX_SNAPSHOT_BYTES,
    max_output_bytes: MAX_SNAPSHOT_BYTES,
    max_depth: 127,
    max_nodes: MAX_SNAPSHOT_BYTES,
    max_object_members: MAX_SNAPSHOT_BYTES,
    max_errors: 4,
    max_number_bytes: 4096,
    max_abs_exponent: Some(4096),
};

pub(super) fn read(
    input: &str,
    limits: &JsonLimits,
) -> Result<OnlyMarketDataSnapshot, OnlyMarketDataStateError> {
    let snapshot = {
        let document = parse_snapshot(input.as_bytes(), limits).map_err(invalid)?;
        OnlyMarketDataSnapshot::from_record(document.value())?
    };
    // 时间等字段可能在领域构造时展开，按实际写出的记录核对预算。
    check_encoding_limits(&snapshot.to_record(), limits).map_err(invalid)?;
    Ok(snapshot)
}

pub(super) fn write(
    snapshot: &OnlyMarketDataSnapshot,
    limits: &JsonLimits,
) -> Result<String, OnlyMarketDataStateError> {
    let bytes = encode(&snapshot.to_record(), limits).map_err(invalid)?;
    String::from_utf8(bytes).map_err(|_| invalid(JsonError::Unavailable))
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn parse_snapshot(input: &[u8], limits: &JsonLimits) -> Result<Document, JsonError> {
    use onlyalpha_json::{SchemaCatalog, SchemaLimits, SchemaResource};
    use std::sync::OnceLock;

    const SNAPSHOT: SchemaResource<'_> = SchemaResource {
        id: "urn:onlyalpha:json:market-data:snapshot:2",
        json: include_str!("../../../../contracts/json/market-data/snapshot.schema.json"),
    };
    const BAR: SchemaResource<'_> = SchemaResource {
        id: "urn:onlyalpha:json:domain:bar:1",
        json: include_str!("../../../../contracts/json/domain/bar.schema.json"),
    };
    const SCHEMA_LIMITS: SchemaLimits = SchemaLimits {
        document: JsonLimits {
            max_input_bytes: 32 * 1024,
            ..SNAPSHOT_LIMITS
        },
        max_resources: 2,
        max_total_bytes: 64 * 1024,
        max_regex_bytes: 64 * 1024,
        max_regex_backtracks: 10_000,
    };
    static CATALOG: OnceLock<Result<SchemaCatalog, JsonError>> = OnceLock::new();

    CATALOG
        .get_or_init(|| SchemaCatalog::compile(&[SNAPSHOT, BAR], &SCHEMA_LIMITS))
        .as_ref()
        .map_err(Clone::clone)?
        .parse_and_validate(SNAPSHOT.id, input, limits)
}

#[cfg(target_arch = "wasm32")]
pub(super) fn parse_snapshot(input: &[u8], limits: &JsonLimits) -> Result<Document, JsonError> {
    onlyalpha_json::parse(input, limits)
}
