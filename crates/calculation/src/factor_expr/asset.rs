//! Factor JSON import shared by standalone assets and group members.

use super::{
    FactorExpr, MAX_DAG_NODES, MAX_EXPR_BYTES, MAX_IDENT_LEN,
    composition::{self, Composition},
    group::GROUP_PRECISION,
};
use crate::{
    Result,
    record::{LIMIT, err, hash},
};
use onlyalpha_metadata_json::object_fields;
use onlyalpha_operators::registry::{NUMERIC_POLICY, SEMANTIC_VERSION};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

pub(super) const MAX_JSON_BYTES: usize = 1024 * 1024;

/// A standalone factor asset with exactly one expression source.
#[derive(Clone, Debug)]
pub struct FactorAsset {
    factor_set: String,
    factor_set_version: String,
    pub(super) name: String,
    pub(super) expression: String,
    pub(super) description: Option<String>,
    pub(super) composition: Option<Composition>,
}

/// One parameterized factor with a frozen source, effective parameters and output.
#[derive(Clone, Debug)]
pub struct BoundFactorAsset {
    name: String,
    record: Value,
    expr: FactorExpr,
}

impl FactorAsset {
    /// Reads a standalone factor from its file basename and JSON document.
    /// Use `compile` or `compile_with_allowed_fields` to validate its formula.
    pub fn from_json(file_name: &str, source: &str) -> Result<Self> {
        let fields = parse_fields(source)?;
        let mut expected = vec!["factor_set", "factor_set_version", "name", "expression"];
        if fields.contains_key("description") {
            expected.push("description");
        }
        if fields.contains_key("precision") {
            expected.push("precision");
            expected.extend(
                ["parameters", "definitions", "imports"]
                    .into_iter()
                    .filter(|field| fields.contains_key(*field)),
            );
        }
        exact_fields(&fields, &expected)?;
        let mut asset = Self::read(file_name, &fields)?;
        if let Some(precision) = fields.get("precision") {
            if read_string(precision, LIMIT)? != GROUP_PRECISION {
                return Err(err("FACTOR_GROUP_PRECISION_UNSUPPORTED"));
            }
            if asset
                .description
                .as_ref()
                .is_none_or(|description| description.trim().is_empty())
            {
                return Err(err("FACTOR_ASSET_DESCRIPTION_REQUIRED"));
            }
            asset.composition = Some(Composition::read(&fields)?);
        }
        Ok(asset)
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
        match &self.composition {
            Some(_) => Ok(self.bind_inner(None, &[], None)?.expr),
            None => FactorExpr::compile(&self.expression),
        }
    }

    pub fn compile_with_allowed_fields(&self, allowed: &BTreeSet<String>) -> Result<FactorExpr> {
        match &self.composition {
            Some(_) => Ok(self.bind_inner(None, &[], Some(allowed))?.expr),
            None => FactorExpr::compile_with_allowed_fields(&self.expression, allowed),
        }
    }

    /// Binds a q28 asset using a named parameter request and caller-supplied dependency documents.
    pub fn bind(&self, request: &str, dependencies: &[(&str, &str)]) -> Result<BoundFactorAsset> {
        self.bind_request(request, dependencies, None)
    }

    pub fn bind_with_allowed_fields(
        &self,
        request: &str,
        dependencies: &[(&str, &str)],
        allowed: &BTreeSet<String>,
    ) -> Result<BoundFactorAsset> {
        self.bind_request(request, dependencies, Some(allowed))
    }

    fn bind_request(
        &self,
        request: &str,
        dependencies: &[(&str, &str)],
        allowed: Option<&BTreeSet<String>>,
    ) -> Result<BoundFactorAsset> {
        let mut fields = parse_fields(request)?;
        let overrides = fields.remove("parameters");
        exact_fields(&fields, &["factor_set", "factor_set_version", "name"])?;
        if name(fields["factor_set"])? != self.factor_set
            || name(fields["factor_set_version"])? != self.factor_set_version
            || name(fields["name"])? != self.name
        {
            return Err(err("FACTOR_ASSET_IDENTITY_MISMATCH"));
        }
        self.bind_inner(overrides, dependencies, allowed)
    }

    fn bind_inner(
        &self,
        overrides: Option<&str>,
        dependencies: &[(&str, &str)],
        allowed: Option<&BTreeSet<String>>,
    ) -> Result<BoundFactorAsset> {
        let composition = self
            .composition
            .as_ref()
            .ok_or_else(|| err("FACTOR_ASSET_COMPOSITION_REQUIRED"))?;
        let mut bound = composition::bind(
            (&self.factor_set, &self.factor_set_version),
            composition,
            &[(&self.name, &self.expression)],
            overrides,
            dependencies,
            allowed,
        )?;
        let (mut dag, imports) = bound.outputs.pop().expect("single root");
        let record = json!({
            "domain": "onlyalpha.factor_expr.asset",
            "schema_version": 1,
            "factor_set": self.factor_set,
            "factor_set_version": self.factor_set_version,
            "name": self.name,
            "precision": GROUP_PRECISION,
            "numeric_policy": NUMERIC_POLICY,
            "operator_semantic_version": SEMANTIC_VERSION,
            "parameters": bound.parameters,
            "source_fingerprint": bound.source_fingerprint,
            "expression_fingerprint": dag.fingerprint,
            "imports": imports
        });
        dag.fingerprint = hash(&record);
        Ok(BoundFactorAsset {
            name: self.name.clone(),
            record,
            expr: FactorExpr { dag: Arc::new(dag) },
        })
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
            composition: None,
        })
    }
}

impl BoundFactorAsset {
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn record(&self) -> &Value {
        &self.record
    }

    pub fn fingerprint(&self) -> &str {
        self.expr.fingerprint()
    }

    pub fn expr(&self) -> &FactorExpr {
        &self.expr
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
