//! Declarative factor group import, parameter binding and calculation identity.

use super::{
    FactorAsset, FactorExpr, MAX_EXPR_BYTES,
    asset::{Fields, exact_fields, identifier, name, parse_fields, read_string},
    compile::compile_group,
    composition::{self, Composition},
};
use crate::{
    Result,
    record::{LIMIT, err, hash},
};
use onlyalpha_operators::{
    algebra::MAX_WINDOW,
    registry::{NUMERIC_POLICY, SEMANTIC_VERSION},
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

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
    definition: GroupDefinition,
    members: Vec<MemberSource>,
}

#[derive(Clone, Debug)]
enum GroupDefinition {
    Legacy {
        parameters: BTreeMap<String, ParameterRule>,
        definitions: BTreeMap<String, String>,
    },
    Composition(Composition),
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
    /// Imports `<group>.group.json` by basename and its `(file_name, JSON)` members.
    /// At least two distinct member assets are required, in manifest order.
    pub fn from_json(file_name: &str, definition: &str, members: &[(&str, &str)]) -> Result<Self> {
        let fields = parse_fields(definition)?;
        let mut expected = vec![
            "factor_set",
            "factor_set_version",
            "group",
            "precision",
            "members",
            "parameters",
            "definitions",
        ];
        if fields.contains_key("imports") {
            expected.push("imports");
        }
        exact_fields(&fields, &expected)?;
        let identity = GroupIdentity::read(&fields)?;
        if file_name != format!("{}.group.json", identity.group) {
            return Err(err("FACTOR_GROUP_FILE_NAME_MISMATCH"));
        }
        if read_string(fields["precision"], LIMIT)? != GROUP_PRECISION {
            return Err(err("FACTOR_GROUP_PRECISION_UNSUPPORTED"));
        }

        let member_names: Vec<String> = serde_json::from_str(fields["members"])
            .map_err(|_| err("FACTOR_GROUP_MEMBERS_INVALID"))?;
        let count = member_names.len();
        if count < 2 || count > super::MAX_DAG_NODES || count != members.len() {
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

        let definition = if fields.contains_key("imports") {
            if identity.group == "macd" {
                return Err(err("FACTOR_GROUP_MACD_PERIOD_SCHEMA_INVALID"));
            }
            GroupDefinition::Composition(Composition::read(&fields)?)
        } else {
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
            GroupDefinition::Legacy {
                parameters,
                definitions,
            }
        };
        Ok(Self {
            identity,
            definition,
            members,
        })
    }

    /// Resolves defaults and named overrides, then compiles the entire causal group.
    pub fn bind(&self, request: &str) -> Result<BoundFactorGroup> {
        self.bind_with_dependencies(request, &[], None)
    }

    /// Binds the group using the caller's authorized market-data fields.
    pub fn bind_with_allowed_fields(
        &self,
        request: &str,
        allowed: &BTreeSet<String>,
    ) -> Result<BoundFactorGroup> {
        self.bind_with_dependencies(request, &[], Some(allowed))
    }

    /// Binds the group with the exact, same-set standalone sources it declares.
    pub fn bind_with_dependencies(
        &self,
        request: &str,
        dependencies: &[(&str, &str)],
        allowed: Option<&BTreeSet<String>>,
    ) -> Result<BoundFactorGroup> {
        let mut fields = parse_fields(request)?;
        let overrides = fields.remove("parameters");
        exact_fields(&fields, IDENTITY_FIELDS)?;
        if GroupIdentity::read(&fields)? != self.identity {
            return Err(err("FACTOR_GROUP_IDENTITY_MISMATCH"));
        }
        let (rules, definitions) = match &self.definition {
            GroupDefinition::Composition(composition) => {
                return self.bind_composition(composition, overrides, dependencies, allowed);
            }
            GroupDefinition::Legacy {
                parameters,
                definitions,
            } => (parameters, definitions),
        };
        if !dependencies.is_empty() {
            return Err(err("FACTOR_COMPOSITION_IMPORT_SET"));
        }
        let parameters = self.effective_parameters(rules, overrides)?;
        let members = self
            .members
            .iter()
            .map(|member| {
                let dag = compile_group(&member.expression, definitions, &parameters, allowed)?;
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

    fn bind_composition(
        &self,
        composition: &Composition,
        overrides: Option<&str>,
        dependencies: &[(&str, &str)],
        allowed: Option<&BTreeSet<String>>,
    ) -> Result<BoundFactorGroup> {
        let identity = &self.identity;
        let roots = self
            .members
            .iter()
            .map(|member| (member.name.as_str(), member.expression.as_str()))
            .collect::<Vec<_>>();
        let bound = composition::bind(
            (&identity.factor_set, &identity.factor_set_version),
            composition,
            &roots,
            overrides,
            dependencies,
            allowed,
        )?;
        let record = json!({
            "domain": "onlyalpha.factor_expr.group",
            "schema_version": 2,
            "factor_set": identity.factor_set,
            "factor_set_version": identity.factor_set_version,
            "group": identity.group,
            "operator_semantic_version": SEMANTIC_VERSION,
            "numeric_policy": NUMERIC_POLICY,
            "precision": GROUP_PRECISION,
            "parameters": bound.parameters,
            "source_fingerprint": bound.source_fingerprint,
            "members": self.members.iter().zip(&bound.outputs).map(|(member, (dag, imports))| json!({
                "name": member.name,
                "expression_fingerprint": dag.fingerprint,
                "imports": imports
            })).collect::<Vec<_>>(),
        });
        let fingerprint = hash(&record);
        let members = self
            .members
            .iter()
            .zip(bound.outputs)
            .map(|(member, (mut dag, _))| {
                dag.fingerprint = hash(&json!({
                    "domain": "onlyalpha.factor_expr.group_member",
                    "group_fingerprint": fingerprint,
                    "name": member.name,
                    "expression_fingerprint": dag.fingerprint
                }));
                BoundFactorMember {
                    name: member.name.clone(),
                    description: member.description.clone(),
                    expr: FactorExpr { dag: Arc::new(dag) },
                }
            })
            .collect();
        Ok(BoundFactorGroup {
            parameters: bound.integer_parameters,
            members,
            record,
            fingerprint,
        })
    }

    fn effective_parameters(
        &self,
        rules: &BTreeMap<String, ParameterRule>,
        overrides: Option<&str>,
    ) -> Result<BTreeMap<String, u64>> {
        let mut parameters = rules
            .iter()
            .map(|(name, rule)| (name.clone(), rule.default))
            .collect::<BTreeMap<_, _>>();
        if let Some(overrides) = overrides {
            for (name, value) in parse_fields(overrides)? {
                let rule = rules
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
    /// Integer parameter projection. The record contains all effective values, including decimals.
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
        let asset = FactorAsset::read(file_name, &fields)?;
        if asset.factor_set() != identity.factor_set
            || asset.factor_set_version() != identity.factor_set_version
            || identifier(name(fields["group"])?)? != identity.group
        {
            return Err(err("FACTOR_GROUP_MEMBER_IDENTITY_MISMATCH"));
        }
        let description = asset
            .description
            .filter(|description| !description.trim().is_empty())
            .ok_or_else(|| err("FACTOR_GROUP_MEMBER_DESCRIPTION_REQUIRED"))?;
        Ok(Self {
            name: asset.name,
            description,
            expression: asset.expression,
        })
    }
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
