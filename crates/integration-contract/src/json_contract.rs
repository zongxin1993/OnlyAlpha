use crate::Error;
use onlyalpha_json::{
    Document, JsonError, JsonLimits, SchemaCatalog, SchemaLimits, SchemaResource, Value,
};
use std::sync::OnceLock;

const MANIFEST_ID: &str = "urn:onlyalpha:json:plugin-manifest:1";
const RESOURCES: [SchemaResource<'static>; 3] = [
    SchemaResource {
        id: MANIFEST_ID,
        json: include_str!("../../../contracts/json/plugin/manifest.schema.json"),
    },
    SchemaResource {
        id: "urn:onlyalpha:json:plugin-configuration:1",
        json: include_str!("../../../contracts/json/plugin/configuration.schema.json"),
    },
    SchemaResource {
        id: "urn:onlyalpha:json:plugin-probe:1",
        json: include_str!("../../../contracts/json/plugin/probe.schema.json"),
    },
];

pub(super) const fn limits(work: usize) -> JsonLimits {
    JsonLimits {
        max_input_bytes: work,
        max_output_bytes: work,
        max_depth: 64,
        max_nodes: work,
        max_object_members: work,
        max_errors: 8,
        max_number_bytes: work,
        max_abs_exponent: Some(4096),
    }
}

const SCHEMA_LIMITS: SchemaLimits = SchemaLimits {
    document: limits(16 * 1024),
    max_resources: RESOURCES.len(),
    max_total_bytes: 48 * 1024,
    max_regex_bytes: 64 * 1024,
    max_regex_backtracks: 10_000,
};

static CATALOG: OnceLock<Result<SchemaCatalog, JsonError>> = OnceLock::new();

pub(super) fn manifest(input: &str, work: usize) -> Result<Document, Error> {
    let schema_limits = limits(work);
    let read_limits = JsonLimits {
        max_abs_exponent: None,
        ..schema_limits.clone()
    };
    let document = onlyalpha_json::parse_with_work_limit(input.as_bytes(), &read_limits, work)
        .map_err(|error| parse_error(error, Error::Type))?;
    // 声明准入先核对原 SPI 的二进制浮点边界，再进入 Schema 的精确数值计算。
    if has_nonfinite_decimal(document.value()) {
        return Err(Error::Type);
    }
    let catalog = CATALOG
        .get_or_init(|| SchemaCatalog::compile(&RESOURCES, &SCHEMA_LIMITS))
        .as_ref()
        .map_err(|_| Error::Unavailable)?;
    catalog
        .validate(MANIFEST_ID, document.value(), &schema_limits)
        .map_err(|error| {
            if let JsonError::SchemaViolation { issues, .. } = &error {
                match issues
                    .first()
                    .and_then(|issue| issue.instance_path.split('/').nth(1))
                {
                    Some("configuration_contract") => return Error::Configuration,
                    Some("probe_contract") => return Error::Probe,
                    _ => {}
                }
            }
            parse_error(error, Error::Type)
        })?;
    Ok(document)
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

pub(super) fn parse_error(error: JsonError, invalid: Error) -> Error {
    match error {
        JsonError::ResourceLimit
        | JsonError::Unavailable
        | JsonError::SchemaInvalid
        | JsonError::SchemaMissing => Error::Unavailable,
        JsonError::Syntax | JsonError::DuplicateKey | JsonError::SchemaViolation { .. } => invalid,
    }
}
