//! Factor JSON import shared by standalone assets and group members.

use super::{
    FactorBindingRequest, FactorBindingTarget, FactorExpr, FactorParameter, MAX_EXPR_BYTES,
    MAX_IDENT_LEN,
    composition::{self, Composition},
    group::GROUP_PRECISION,
    json_contract::{self, ASSET, Fields, fields, parse_value},
};
use crate::{
    Result,
    record::{LIMIT, err, hash},
};
use onlyalpha_json::{Value, json};
use onlyalpha_operators::registry::{NUMERIC_POLICY, SEMANTIC_VERSION};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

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
        let document = json_contract::read(source, ASSET)?;
        let fields = fields(&document)?;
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
            Some(_) => Ok(self.bind_inner(&BTreeMap::new(), &[], None)?.expr),
            None => FactorExpr::compile(&self.expression),
        }
    }

    pub fn compile_with_allowed_fields(&self, allowed: &BTreeSet<String>) -> Result<FactorExpr> {
        match &self.composition {
            Some(_) => Ok(self.bind_inner(&BTreeMap::new(), &[], Some(allowed))?.expr),
            None => FactorExpr::compile_with_allowed_fields(&self.expression, allowed),
        }
    }

    /// Binds a q28 asset using a named parameter request and caller-supplied dependency documents.
    pub fn bind(
        &self,
        request: &FactorBindingRequest<'_>,
        dependencies: &[(&str, &str)],
    ) -> Result<BoundFactorAsset> {
        self.bind_request(request, dependencies, None)
    }

    pub fn bind_with_allowed_fields(
        &self,
        request: &FactorBindingRequest<'_>,
        dependencies: &[(&str, &str)],
        allowed: &BTreeSet<String>,
    ) -> Result<BoundFactorAsset> {
        self.bind_request(request, dependencies, Some(allowed))
    }

    fn bind_request(
        &self,
        request: &FactorBindingRequest<'_>,
        dependencies: &[(&str, &str)],
        allowed: Option<&BTreeSet<String>>,
    ) -> Result<BoundFactorAsset> {
        if request.factor_set != self.factor_set
            || request.factor_set_version != self.factor_set_version
            || request.target != FactorBindingTarget::Asset(&self.name)
        {
            return Err(err("FACTOR_ASSET_IDENTITY_MISMATCH"));
        }
        self.bind_inner(&request.parameters, dependencies, allowed)
    }

    fn bind_inner(
        &self,
        overrides: &BTreeMap<String, FactorParameter>,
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
    /// 组内单个标量保留完整组指纹、成员名与生效参数，不能凭原公式冒充组内绑定。
    pub fn from_group_member(group: &super::BoundFactorGroup, name: &str) -> Result<Self> {
        let expr = group
            .members()
            .iter()
            .find(|m| m.name() == name)
            .ok_or_else(|| err("FACTOR_GROUP_MEMBER_SET_MISMATCH"))?
            .expr();
        let record = json!({"domain":"onlyalpha.factor_expr.group_member","schema_version":1,
            "group_fingerprint":group.fingerprint(),"name":name,"parameters":group.record()["parameters"],"expression_fingerprint":expr.fingerprint()});
        let mut dag = (*expr.dag).clone();
        dag.fingerprint = hash(&record);
        Ok(Self {
            name: name.to_owned(),
            record,
            expr: FactorExpr { dag: Arc::new(dag) },
        })
    }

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

pub(super) fn read_string(text: &str, max_bytes: usize) -> Result<String> {
    let document = parse_value(text)?;
    let value = document
        .value()
        .as_str()
        .ok_or_else(|| err("FACTOR_JSON_TEXT_REQUIRED"))?;
    if value.len() > max_bytes {
        return Err(err("FACTOR_JSON_TEXT_BUDGET"));
    }
    Ok(value.to_owned())
}

pub(super) fn read_strings(value: &Value, error: &str) -> Result<Vec<String>> {
    value
        .as_array()
        .ok_or_else(|| err(error))?
        .iter()
        .map(|item| item.as_str().map(str::to_owned).ok_or_else(|| err(error)))
        .collect()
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
