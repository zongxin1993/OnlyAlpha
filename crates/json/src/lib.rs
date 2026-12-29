//! 严格 JSON 读写与宿主侧标准结构校验；业务语义归所属模块。

#[cfg(all(target_arch = "wasm32", feature = "schema"))]
compile_error!("WASM 客体使用 onlyalpha-json 时必须关闭默认 schema feature");

pub use serde_json::{Map, Number, Value, json};
mod encode;
mod parse;
mod record;
pub use encode::{
    check_encoding_limits, compact_array, compact_bytes, compact_len, compact_matches,
    compact_text, compact_without_root_member, encode, encode_record, encode_record_at,
    encode_string_map_at, encode_without_root_member, measure, write_record,
};
pub use parse::{
    parse, parse_value, parse_value_with_work_limit, parse_with_work_limit, raw_object_fields,
    record_fields,
};
pub use record::{parse_compact_record, parse_record, validate_record};
#[cfg(all(feature = "schema", not(target_arch = "wasm32")))]
mod schema;
#[cfg(all(feature = "schema", not(target_arch = "wasm32")))]
pub use schema::SchemaCatalog;

#[derive(Clone, Debug)]
pub struct JsonLimits {
    pub max_input_bytes: usize,
    pub max_output_bytes: usize,
    pub max_depth: usize,
    pub max_nodes: usize,
    pub max_object_members: usize,
    pub max_errors: usize,
    pub max_number_bytes: usize,
    /// 只读取或编码数字字面量时可以用 None，由字节限额约束。Schema 校验须指定上限。
    pub max_abs_exponent: Option<usize>,
}

#[derive(Clone, Debug)]
pub struct SchemaLimits {
    pub document: JsonLimits,
    pub max_resources: usize,
    pub max_total_bytes: usize,
    pub max_regex_bytes: usize,
    pub max_regex_backtracks: usize,
}

#[derive(Clone, Copy)]
pub struct SchemaResource<'a> {
    pub id: &'a str,
    pub json: &'a str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JsonError {
    Syntax,
    DuplicateKey,
    ResourceLimit,
    SchemaInvalid,
    SchemaMissing,
    SchemaViolation {
        issues: Vec<ValidationIssue>,
        truncated: bool,
    },
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationIssue {
    pub instance_path: String,
    pub schema_path: String,
}

impl std::fmt::Display for JsonError {
    fn fmt(&self, output: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        output.write_str(match self {
            Self::Syntax => "JSON_SYNTAX_INVALID",
            Self::DuplicateKey => "JSON_DUPLICATE_KEY",
            Self::ResourceLimit => "JSON_RESOURCE_LIMIT",
            Self::SchemaInvalid => "JSON_SCHEMA_INVALID",
            Self::SchemaMissing => "JSON_SCHEMA_MISSING",
            Self::SchemaViolation { .. } => "JSON_SCHEMA_VIOLATION",
            Self::Unavailable => "JSON_UNAVAILABLE",
        })
    }
}
impl std::error::Error for JsonError {}

pub struct Document {
    raw: String,
    value: Value,
}

impl Document {
    pub fn raw(&self) -> &str {
        &self.raw
    }
    pub fn value(&self) -> &Value {
        &self.value
    }
}

#[cfg(test)]
#[path = "tests/strict_json.rs"]
mod strict_json_tests;
