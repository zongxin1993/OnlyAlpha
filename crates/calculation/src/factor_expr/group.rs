//! Declarative factor group import, parameter binding and calculation identity.

use super::{
    FactorExpr,
    compile::compile_group,
    parser::{MAX_EXPR_BYTES, MAX_IDENT_LEN},
};
use crate::{
    Result,
    record::{LIMIT, err, hash},
};
use onlyalpha_metadata_json::object_fields;
use onlyalpha_operators::{
    algebra::MAX_WINDOW,
    registry::{NUMERIC_POLICY, SEMANTIC_VERSION},
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

const MAX_GROUP_JSON_BYTES: usize = 1024 * 1024;
pub(super) const GROUP_PRECISION: &str = "q28";
const IDENTITY_FIELDS: &[&str] = &["factor_set", "factor_set_version", "group"];
const MACD_PERIOD_MINIMUMS: [(&str, u64); 3] =
    [("fast_period", 2), ("slow_period", 2), ("signal_period", 1)];

#[derive(Clone, Debug, PartialEq, Eq)]
struct GroupIdentity {
    factor_set: String,
    factor_set_version: String,
    group: String,
}

impl GroupIdentity {
    fn read(fields: &Fields<'_>) -> Result<Self> {
        Ok(Self {
            factor_set: name(fields["factor_set"])?,
            factor_set_version: name(fields["factor_set_version"])?,
            group: identifier(name(fields["group"])?)?,
        })
    }
}

#[derive(Clone, Debug)]
struct ParameterRule {
    default: u64,
    minimum: u64,
}

#[derive(Clone, Debug)]
struct MemberSource {
    name: String,
    description: String,
    expression: String,
}

/// A declaration with all of its named member sources present in manifest order.
#[derive(Clone, Debug)]
pub struct FactorGroup {
    identity: GroupIdentity,
    parameters: BTreeMap<String, ParameterRule>,
    definitions: BTreeMap<String, String>,
    members: Vec<MemberSource>,
}

/// An immutable calculation binding with exact effective parameters and compiled members.
#[derive(Clone, Debug)]
pub struct BoundFactorGroup {
    parameters: BTreeMap<String, u64>,
    members: Vec<BoundFactorMember>,
    record: Value,
    fingerprint: String,
}

/// One named scalar output of the bound group and its display metadata.
#[derive(Clone, Debug)]
pub struct BoundFactorMember {
    name: String,
    description: String,
    expr: FactorExpr,
}

impl FactorGroup {
    /// Imports the group manifest and `(file_name, JSON)` pairs, using manifest member order.
    pub fn from_json(definition: &str, members: &[(&str, &str)]) -> Result<Self> {
        let fields = parse_fields(definition)?;
        exact_fields(
            &fields,
            &[
                "factor_set",
                "factor_set_version",
                "group",
                "precision",
                "members",
                "parameters",
                "definitions",
            ],
        )?;
        let identity = GroupIdentity::read(&fields)?;
        if read_string(fields["precision"], LIMIT)? != GROUP_PRECISION {
            return Err(err("FACTOR_GROUP_PRECISION_UNSUPPORTED"));
        }

        let member_names: Vec<String> = serde_json::from_str(fields["members"])
            .map_err(|_| err("FACTOR_GROUP_MEMBERS_INVALID"))?;
        let count = member_names.len();
        if count == 0 || count > super::MAX_DAG_NODES || count != members.len() {
            return Err(err("FACTOR_GROUP_MEMBER_SET_MISMATCH"));
        }
        let mut by_name = BTreeMap::new();
        for &(file_name, source) in members {
            let asset = MemberSource::read(&identity, file_name, source)?;
            if by_name.insert(asset.name.clone(), asset).is_some() {
                return Err(err("FACTOR_GROUP_MEMBER_DUPLICATE"));
            }
        }
        let members = member_names
            .into_iter()
            .map(|name| {
                by_name
                    .remove(&name)
                    .ok_or_else(|| err("FACTOR_GROUP_MEMBER_SET_MISMATCH"))
            })
            .collect::<Result<Vec<_>>>()?;

        let parameters = parameter_rules(fields["parameters"])?;
        if identity.group == "macd"
            && (parameters.len() != MACD_PERIOD_MINIMUMS.len()
                || MACD_PERIOD_MINIMUMS.iter().any(|(name, minimum)| {
                    parameters
                        .get(*name)
                        .is_none_or(|rule| rule.minimum != *minimum)
                }))
        {
            return Err(err("FACTOR_GROUP_MACD_PERIOD_SCHEMA_INVALID"));
        }
        let definitions = parse_fields(fields["definitions"])?
            .into_iter()
            .map(|(name, source)| Ok((identifier(name)?, read_string(source, MAX_EXPR_BYTES)?)))
            .collect::<Result<_>>()?;
        Ok(Self {
            identity,
            parameters,
            definitions,
            members,
        })
    }

    /// Resolves defaults and named overrides, then compiles the entire causal group.
    pub fn bind(&self, request: &str) -> Result<BoundFactorGroup> {
        self.bind_inner(request, None)
    }

    /// Binds the group using the caller's authorized market-data fields.
    pub fn bind_with_allowed_fields(
        &self,
        request: &str,
        allowed: &BTreeSet<String>,
    ) -> Result<BoundFactorGroup> {
        self.bind_inner(request, Some(allowed))
    }

    fn bind_inner(
        &self,
        request: &str,
        allowed: Option<&BTreeSet<String>>,
    ) -> Result<BoundFactorGroup> {
        let mut fields = parse_fields(request)?;
        let overrides = fields.remove("parameters");
        exact_fields(&fields, IDENTITY_FIELDS)?;
        if GroupIdentity::read(&fields)? != self.identity {
            return Err(err("FACTOR_GROUP_IDENTITY_MISMATCH"));
        }
        let parameters = self.effective_parameters(overrides)?;
        let members = self
            .members
            .iter()
            .map(|member| {
                let dag =
                    compile_group(&member.expression, &self.definitions, &parameters, allowed)?;
                Ok(BoundFactorMember {
                    name: member.name.clone(),
                    description: member.description.clone(),
                    expr: FactorExpr { dag: Arc::new(dag) },
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let record = json!({
            "domain": "onlyalpha.factor_expr.group",
            "schema_version": 1,
            "factor_set": self.identity.factor_set,
            "factor_set_version": self.identity.factor_set_version,
            "group": self.identity.group,
            "operator_semantic_version": SEMANTIC_VERSION,
            "numeric_policy": NUMERIC_POLICY,
            "precision": GROUP_PRECISION,
            "parameters": parameters,
            "members": members.iter().map(|member| json!({
                "name": member.name,
                "expression_fingerprint": member.expr.fingerprint(),
            })).collect::<Vec<_>>(),
        });
        let fingerprint = hash(&record);
        Ok(BoundFactorGroup {
            parameters,
            members,
            record,
            fingerprint,
        })
    }

    fn effective_parameters(&self, overrides: Option<&str>) -> Result<BTreeMap<String, u64>> {
        let mut parameters = self
            .parameters
            .iter()
            .map(|(name, rule)| (name.clone(), rule.default))
            .collect::<BTreeMap<_, _>>();
        if let Some(overrides) = overrides {
            for (name, value) in parse_fields(overrides)? {
                let rule = self
                    .parameters
                    .get(&name)
                    .ok_or_else(|| err("FACTOR_GROUP_PARAMETER_UNKNOWN"))?;
                parameters.insert(name, period(value, rule.minimum)?);
            }
        }
        if self.identity.group == "macd" {
            // Sort the periods only after both pass their independent bounds.
            let (fast, slow) = (parameters["fast_period"], parameters["slow_period"]);
            if fast > slow {
                parameters.insert("fast_period".into(), slow);
                parameters.insert("slow_period".into(), fast);
            }
        }
        Ok(parameters)
    }
}

impl BoundFactorGroup {
    pub fn parameters(&self) -> &BTreeMap<String, u64> {
        &self.parameters
    }

    pub fn members(&self) -> &[BoundFactorMember] {
        &self.members
    }

    /// Canonical calculation record, including the ordered member fingerprints.
    pub fn record(&self) -> &Value {
        &self.record
    }

    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }
}

impl BoundFactorMember {
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn description(&self) -> &str {
        &self.description
    }

    pub fn expr(&self) -> &FactorExpr {
        &self.expr
    }
}

impl MemberSource {
    fn read(identity: &GroupIdentity, file_name: &str, source: &str) -> Result<Self> {
        let fields = parse_fields(source)?;
        exact_fields(
            &fields,
            &[
                "factor_set",
                "factor_set_version",
                "group",
                "name",
                "description",
                "expression",
            ],
        )?;
        if GroupIdentity::read(&fields)? != *identity {
            return Err(err("FACTOR_GROUP_MEMBER_IDENTITY_MISMATCH"));
        }
        let name = identifier(name(fields["name"])?)?;
        if file_name != format!("{name}.json") {
            return Err(err("FACTOR_GROUP_MEMBER_FILE_NAME_MISMATCH"));
        }
        let description = read_string(fields["description"], LIMIT)?;
        if description.trim().is_empty() {
            return Err(err("FACTOR_GROUP_MEMBER_DESCRIPTION_REQUIRED"));
        }
        let expression = read_string(fields["expression"], MAX_EXPR_BYTES)?;
        Ok(Self {
            name,
            description,
            expression,
        })
    }
}

type Fields<'a> = BTreeMap<String, &'a str>;

fn parse_fields(input: &str) -> Result<Fields<'_>> {
    if input.len() > MAX_GROUP_JSON_BYTES {
        return Err(err("FACTOR_GROUP_JSON_BUDGET"));
    }
    let fields = object_fields(input).map_err(|_| err("FACTOR_GROUP_JSON_OBJECT_INVALID"))?;
    if fields.len() > super::MAX_DAG_NODES {
        return Err(err("FACTOR_GROUP_JSON_BUDGET"));
    }
    Ok(fields
        .into_iter()
        .map(|(name, value)| (name, value.get()))
        .collect())
}

fn exact_fields(fields: &Fields<'_>, expected: &[&str]) -> Result<()> {
    if fields.len() != expected.len() || expected.iter().any(|field| !fields.contains_key(*field)) {
        return Err(err("FACTOR_GROUP_JSON_FIELDS_INVALID"));
    }
    Ok(())
}

fn read_string(text: &str, max_bytes: usize) -> Result<String> {
    let value: String =
        serde_json::from_str(text).map_err(|_| err("FACTOR_GROUP_TEXT_REQUIRED"))?;
    if value.len() > max_bytes {
        return Err(err("FACTOR_GROUP_TEXT_BUDGET"));
    }
    Ok(value)
}

fn name(text: &str) -> Result<String> {
    let value = read_string(text, LIMIT)?;
    if value.is_empty() || value.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(err("FACTOR_GROUP_NAME_INVALID"));
    }
    Ok(value)
}

fn identifier(value: String) -> Result<String> {
    let mut bytes = value.bytes();
    if value.len() > MAX_IDENT_LEN
        || !bytes
            .next()
            .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
        || !bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        return Err(err("FACTOR_GROUP_IDENTIFIER_INVALID"));
    }
    Ok(value)
}

fn parameter_rules(raw_rules: &str) -> Result<BTreeMap<String, ParameterRule>> {
    parse_fields(raw_rules)?
        .into_iter()
        .map(|(name, value)| {
            let fields = parse_fields(value)?;
            exact_fields(&fields, &["type", "default", "minimum"])?;
            if read_string(fields["type"], LIMIT)? != "integer" {
                return Err(err("FACTOR_GROUP_PARAMETER_TYPE_UNSUPPORTED"));
            }
            let minimum = period(fields["minimum"], 1)?;
            let default = period(fields["default"], minimum)?;
            Ok((identifier(name)?, ParameterRule { default, minimum }))
        })
        .collect()
}

fn period(value: &str, minimum: u64) -> Result<u64> {
    value
        .parse::<u64>()
        .ok()
        .filter(|value| (minimum..=MAX_WINDOW as u64).contains(value))
        .ok_or_else(|| err("FACTOR_GROUP_PARAMETER_PERIOD_INVALID"))
}
