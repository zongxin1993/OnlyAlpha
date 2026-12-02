use super::{MAX_DAG_NODES, MAX_EXPR_DEPTH};
use crate::{Result, record::err};
use onlyalpha_json::{
    Document, JsonError, JsonLimits, SchemaCatalog, SchemaLimits, SchemaResource,
};
use std::{collections::BTreeMap, sync::OnceLock};

pub(super) const ASSET: SchemaResource<'static> = SchemaResource {
    id: "urn:onlyalpha:json:factor-asset:1",
    json: include_str!("../../../../contracts/json/factor/asset.schema.json"),
};
pub(super) const GROUP: SchemaResource<'static> = SchemaResource {
    id: "urn:onlyalpha:json:factor-group:1",
    json: include_str!("../../../../contracts/json/factor/group.schema.json"),
};
pub(super) const MEMBER: SchemaResource<'static> = SchemaResource {
    id: "urn:onlyalpha:json:factor-member:1",
    json: include_str!("../../../../contracts/json/factor/member.schema.json"),
};
pub(super) const REQUEST: SchemaResource<'static> = SchemaResource {
    id: "urn:onlyalpha:json:factor-request:1",
    json: include_str!("../../../../contracts/json/factor/request.schema.json"),
};

pub(super) const MAX_JSON_BYTES: usize = 1024 * 1024;
const INPUT_LIMITS: JsonLimits = JsonLimits {
    max_input_bytes: MAX_JSON_BYTES,
    max_output_bytes: MAX_JSON_BYTES,
    max_depth: MAX_EXPR_DEPTH,
    max_nodes: MAX_JSON_BYTES,
    max_object_members: MAX_DAG_NODES,
    max_errors: 8,
    max_number_bytes: 4096,
    max_abs_exponent: Some(4096),
};
const SCHEMA_LIMITS: SchemaLimits = SchemaLimits {
    document: JsonLimits {
        max_input_bytes: 16 * 1024,
        max_nodes: 1024,
        ..INPUT_LIMITS
    },
    max_resources: 4,
    max_total_bytes: 64 * 1024,
    max_regex_bytes: 64 * 1024,
    max_regex_backtracks: 10_000,
};

static CATALOG: OnceLock<std::result::Result<SchemaCatalog, JsonError>> = OnceLock::new();

pub(super) fn read(input: &str, resource: SchemaResource<'_>) -> Result<Document> {
    let catalog = CATALOG
        .get_or_init(|| SchemaCatalog::compile(&[ASSET, GROUP, MEMBER, REQUEST], &SCHEMA_LIMITS))
        .as_ref()
        .map_err(|_| err("FACTOR_JSON_SCHEMA_UNAVAILABLE"))?;
    catalog
        .parse_and_validate(resource.id, input.as_bytes(), &INPUT_LIMITS)
        .map_err(|error| json_error(error, Some(resource.id)))
}

pub(super) fn parse_value(input: &str) -> Result<Document> {
    onlyalpha_json::parse(input.as_bytes(), &INPUT_LIMITS).map_err(|error| json_error(error, None))
}

pub(super) type Fields<'a> = BTreeMap<String, &'a str>;

pub(super) fn fields(document: &Document) -> Result<Fields<'_>> {
    document
        .object_fields()
        .map_err(|error| json_error(error, None))
}

fn json_error(error: JsonError, schema_id: Option<&str>) -> crate::CalculationError {
    let code = match error {
        JsonError::Syntax | JsonError::DuplicateKey => "FACTOR_JSON_OBJECT_INVALID",
        JsonError::ResourceLimit => "FACTOR_JSON_BUDGET",
        JsonError::SchemaInvalid | JsonError::SchemaMissing | JsonError::Unavailable => {
            "FACTOR_JSON_SCHEMA_UNAVAILABLE"
        }
        JsonError::SchemaViolation { issues, .. } => {
            let issue = issues.first();
            let instance = issue.map_or("", |issue| issue.instance_path.as_str());
            let schema = issue.map_or("", |issue| issue.schema_path.as_str());
            if schema == "/then/required" {
                "FACTOR_ASSET_DESCRIPTION_REQUIRED"
            } else if instance == "/members"
                && (schema.ends_with("/minItems") || schema.ends_with("/uniqueItems"))
            {
                "FACTOR_GROUP_MEMBER_SET_MISMATCH"
            } else if schema.ends_with("/type") {
                let path = instance.split('/').skip(1).collect::<Vec<_>>();
                match path.as_slice() {
                    ["parameters", _] if schema_id == Some(REQUEST.id) => {
                        "FACTOR_JSON_FIELDS_INVALID"
                    }
                    ["parameters", _, "default" | "minimum" | "maximum"] => {
                        "FACTOR_JSON_FIELDS_INVALID"
                    }
                    []
                    | ["parameters"]
                    | ["parameters", _]
                    | ["definitions"]
                    | ["definitions", _, "cases"] => "FACTOR_JSON_OBJECT_INVALID",
                    ["members", ..] => "FACTOR_GROUP_MEMBERS_INVALID",
                    ["imports", ..] => "FACTOR_COMPOSITION_IMPORTS_INVALID",
                    _ => "FACTOR_JSON_TEXT_REQUIRED",
                }
            } else {
                "FACTOR_JSON_FIELDS_INVALID"
            }
        }
    };
    err(code)
}
