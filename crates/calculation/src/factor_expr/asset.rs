//! Factor JSON import shared by standalone assets and group members.

use super::{FactorExpr, MAX_DAG_NODES, MAX_EXPR_BYTES, MAX_IDENT_LEN};
use crate::{
    Result,
    record::{LIMIT, err},
};
use onlyalpha_metadata_json::object_fields;
use std::collections::{BTreeMap, BTreeSet};

const MAX_JSON_BYTES: usize = 1024 * 1024;

/// A standalone factor asset with exactly one expression source.
#[derive(Clone, Debug)]
pub struct FactorAsset {
    factor_set: String,
    factor_set_version: String,
    pub(super) name: String,
    pub(super) expression: String,
    pub(super) description: Option<String>,
}

impl FactorAsset {
    /// Reads a standalone factor from its file basename and JSON document.
    /// Use `compile` or `compile_with_allowed_fields` to validate its formula.
    pub fn from_json(file_name: &str, source: &str) -> Result<Self> {
        let fields = parse_fields(source)?;
        if fields.contains_key("description") {
            exact_fields(
                &fields,
                &[
                    "factor_set",
                    "factor_set_version",
                    "name",
                    "expression",
                    "description",
                ],
            )?;
        } else {
            exact_fields(
                &fields,
                &["factor_set", "factor_set_version", "name", "expression"],
            )?;
        }
        Self::read(file_name, &fields)
    }

    pub fn factor_set(&self) -> &str {
        &self.factor_set
    }

    pub fn factor_set_version(&self) -> &str {
        &self.factor_set_version
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn description(&self) -> Option<&str> {
        self.description.as_deref()
    }

    pub fn compile(&self) -> Result<FactorExpr> {
        FactorExpr::compile(&self.expression)
    }

    pub fn compile_with_allowed_fields(&self, allowed: &BTreeSet<String>) -> Result<FactorExpr> {
        FactorExpr::compile_with_allowed_fields(&self.expression, allowed)
    }

    // The caller has checked the exact fields for the standalone or member role.
    pub(super) fn read(file_name: &str, fields: &Fields<'_>) -> Result<Self> {
        let asset_name = identifier(name(fields["name"])?)?;
        if file_name != format!("{asset_name}.json") {
            return Err(err("FACTOR_ASSET_FILE_NAME_MISMATCH"));
        }
        let expression = read_string(fields["expression"], MAX_EXPR_BYTES)?;
        if expression.trim().is_empty() {
            return Err(err("FACTOR_ASSET_EXPRESSION_REQUIRED"));
        }
        let description = fields
            .get("description")
            .map(|source| read_string(source, LIMIT))
            .transpose()?;
        Ok(Self {
            factor_set: name(fields["factor_set"])?,
            factor_set_version: name(fields["factor_set_version"])?,
            name: asset_name,
            expression,
            description,
        })
    }
}

pub(super) type Fields<'a> = BTreeMap<String, &'a str>;

pub(super) fn parse_fields(input: &str) -> Result<Fields<'_>> {
    if input.len() > MAX_JSON_BYTES {
        return Err(err("FACTOR_JSON_BUDGET"));
    }
    let fields = object_fields(input).map_err(|_| err("FACTOR_JSON_OBJECT_INVALID"))?;
    if fields.len() > MAX_DAG_NODES {
        return Err(err("FACTOR_JSON_BUDGET"));
    }
    Ok(fields
        .into_iter()
        .map(|(name, value)| (name, value.get()))
        .collect())
}

pub(super) fn exact_fields(fields: &Fields<'_>, expected: &[&str]) -> Result<()> {
    if fields.len() != expected.len() || expected.iter().any(|field| !fields.contains_key(*field)) {
        return Err(err("FACTOR_JSON_FIELDS_INVALID"));
    }
    Ok(())
}

pub(super) fn read_string(text: &str, max_bytes: usize) -> Result<String> {
    let value: String = serde_json::from_str(text).map_err(|_| err("FACTOR_JSON_TEXT_REQUIRED"))?;
    if value.len() > max_bytes {
        return Err(err("FACTOR_JSON_TEXT_BUDGET"));
    }
    Ok(value)
}

pub(super) fn name(text: &str) -> Result<String> {
    let value = read_string(text, LIMIT)?;
    if value.is_empty() || value.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(err("FACTOR_JSON_NAME_INVALID"));
    }
    Ok(value)
}

pub(super) fn identifier(value: String) -> Result<String> {
    let mut bytes = value.bytes();
    if value.len() > MAX_IDENT_LEN
        || !bytes
            .next()
            .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
        || !bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        return Err(err("FACTOR_JSON_IDENTIFIER_INVALID"));
    }
    Ok(value)
}
