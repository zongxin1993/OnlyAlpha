//! Bind typed declarations and explicit, same-set formula dependencies.

pub(super) mod constants;
mod depth;
mod parameters;

pub use parameters::FactorParameter;
mod source;

use super::{
    FactorAsset, MAX_DAG_NODES, MAX_EXPR_BYTES, MAX_EXPR_DEPTH,
    asset::{identifier, read_string, read_strings},
    compile::{CompiledDag, Definition, compile_composition, validate_composition},
    json_contract::{self, Fields, MAX_JSON_BYTES, fields, parse_value},
};
use crate::{
    Result,
    record::{err, hash},
};
use onlyalpha_json::{Value, json};
use parameters::{Parameters, Rules};
use source::SourceGraph;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug)]
pub(super) struct Composition {
    rules: Rules,
    definitions: BTreeMap<String, Declaration>,
    imports: BTreeSet<String>,
}

#[derive(Clone, Debug)]
enum Declaration {
    Formula(String),
    Choice {
        parameter: String,
        cases: BTreeMap<u64, String>,
    },
}

impl Composition {
    pub(super) fn read(fields: &Fields<'_>) -> Result<Self> {
        let rules = parameters::rules(fields.get("parameters").copied().unwrap_or("{}"))?;
        let definitions = json_contract::fields(&parse_value(
            fields.get("definitions").copied().unwrap_or("{}"),
        )?)?
        .into_iter()
        .map(|(name, raw)| Ok((identifier(name)?, Declaration::read(raw, &rules)?)))
        .collect::<Result<BTreeMap<_, _>>>()?;
        let imports_document = parse_value(fields.get("imports").copied().unwrap_or("[]"))?;
        let names = read_strings(
            imports_document.value(),
            "FACTOR_COMPOSITION_IMPORTS_INVALID",
        )?;
        let mut imports = BTreeSet::new();
        for name in names {
            let name = identifier(name)?;
            if definitions.contains_key(&name) || !imports.insert(name) {
                return Err(err("FACTOR_COMPOSITION_DUPLICATE_DEFINITION"));
            }
        }
        if imports.len() > MAX_DAG_NODES {
            return Err(err("FACTOR_EXPR_NODE_BUDGET"));
        }
        Ok(Self {
            rules,
            definitions,
            imports,
        })
    }
}

impl Declaration {
    fn read(raw: &str, rules: &Rules) -> Result<Self> {
        if !raw.starts_with('{') {
            return Ok(Self::Formula(read_string(raw, MAX_EXPR_BYTES)?));
        }
        let document = parse_value(raw)?;
        let fields = fields(&document)?;
        let parameter = identifier(read_string(fields["parameter"], super::MAX_IDENT_LEN)?)?;
        let rule = rules
            .get(&parameter)
            .ok_or_else(|| err("FACTOR_COMPOSITION_PARAMETER_UNKNOWN"))?;
        let cases = json_contract::fields(&parse_value(fields["cases"])?)?
            .into_iter()
            .map(|(key, value)| {
                let index = key
                    .parse::<u64>()
                    .ok()
                    .filter(|index| index.to_string() == key)
                    .ok_or_else(|| err("FACTOR_EXPR_SELECTOR_INVALID"))?;
                Ok((index, read_string(value, MAX_EXPR_BYTES)?))
            })
            .collect::<Result<BTreeMap<_, _>>>()?;
        if !cases.keys().copied().eq(rule.integer_range()?) {
            return Err(err("FACTOR_EXPR_SELECTOR_INVALID"));
        }
        Ok(Self::Choice { parameter, cases })
    }
}

pub(super) struct BoundComposition {
    pub parameters: Value,
    pub integer_parameters: BTreeMap<String, u64>,
    pub source_fingerprint: String,
    pub outputs: Vec<(CompiledDag, BTreeMap<String, String>)>,
}

struct ResolvedImport {
    parameters: Parameters,
    height: usize,
}

pub(super) fn bind(
    set: (&str, &str),
    composition: &Composition,
    roots: &[(&str, &str)],
    overrides: &Parameters,
    dependencies: &[(&str, &str)],
    allowed: Option<&BTreeSet<String>>,
) -> Result<BoundComposition> {
    if dependencies.len() > MAX_DAG_NODES
        || dependencies
            .iter()
            .fold(0usize, |sum, (_, source)| sum.saturating_add(source.len()))
            > MAX_JSON_BYTES
    {
        return Err(err("FACTOR_JSON_BUDGET"));
    }
    let mut supplied = BTreeMap::new();
    for &(file, source) in dependencies {
        let asset = FactorAsset::from_json(file, source)?;
        if (asset.factor_set(), asset.factor_set_version()) != set || asset.composition.is_none() {
            return Err(err("FACTOR_COMPOSITION_IMPORT_IDENTITY"));
        }
        if roots.iter().any(|(name, _)| *name == asset.name()) {
            return Err(err("FACTOR_COMPOSITION_IMPORT_CYCLE"));
        }
        if supplied.insert(asset.name.clone(), asset).is_some() {
            return Err(err("FACTOR_COMPOSITION_DUPLICATE_IMPORT"));
        }
    }
    let effective = parameters::resolve(&composition.rules, overrides)?;
    let mut resolved = BTreeMap::new();
    let mut path = BTreeSet::new();
    for name in &composition.imports {
        resolve_import(name, &effective, &supplied, &mut resolved, &mut path)?;
    }
    if !supplied.keys().eq(resolved.keys()) {
        return Err(err("FACTOR_COMPOSITION_IMPORT_SET"));
    }

    let mut graph = SourceGraph::new();
    let mut sources = BTreeMap::new();
    for (name, resolution) in &resolved {
        let asset = &supplied[name];
        let (mut expressions, source) = graph.add_scope(
            name,
            asset.composition.as_ref().expect("typed import"),
            &resolution.parameters,
            &[(name, &asset.expression)],
        )?;
        graph.definitions.insert(
            format!("@{name}"),
            Definition::Formula(expressions.pop().expect("single root")),
        );
        sources.insert(name.as_str(), source);
    }
    // The root scope uses an empty prefix, distinct from every valid imported name.
    let (expressions, source) = graph.add_scope("", composition, &effective, roots)?;
    depth::validate(&expressions, &graph.definitions)?;
    let source_fingerprint = hash(&json!({
        "domain": "onlyalpha.factor_expr.composition_source",
        "schema_version": 1,
        "factor_set": set.0,
        "factor_set_version": set.1,
        "root": source,
        "imports": sources
    }));
    let dependency_hashes: BTreeMap<_, _> = sources
        .iter()
        .map(|(&name, source)| (name, hash(source)))
        .collect();
    validate_composition(&expressions, &graph.definitions, allowed)?;
    let outputs = roots
        .iter()
        .zip(&expressions)
        .map(|((_, source), root)| {
            let (dag, used) = compile_composition(source, root, &graph.definitions, allowed)?;
            let dependencies = used
                .into_iter()
                .map(|name| {
                    let fingerprint = dependency_hashes[name.as_str()].clone();
                    (name, fingerprint)
                })
                .collect();
            Ok((dag, dependencies))
        })
        .collect::<Result<_>>()?;
    Ok(BoundComposition {
        parameters: Value::Object(
            effective
                .iter()
                .map(|(name, value)| (name.clone(), value.record()))
                .collect(),
        ),
        integer_parameters: effective
            .into_iter()
            .filter_map(|(name, value)| value.integer().map(|value| (name, value)))
            .collect(),
        source_fingerprint,
        outputs,
    })
}

fn resolve_import(
    name: &str,
    parent: &Parameters,
    supplied: &BTreeMap<String, FactorAsset>,
    resolved: &mut BTreeMap<String, ResolvedImport>,
    path: &mut BTreeSet<String>,
) -> Result<usize> {
    if path.len() >= MAX_EXPR_DEPTH {
        return Err(err("FACTOR_EXPR_DEPTH_BUDGET"));
    }
    let asset = supplied
        .get(name)
        .ok_or_else(|| err("FACTOR_COMPOSITION_IMPORT_SET"))?;
    let composition = asset.composition.as_ref().expect("typed import");
    let params = composition
        .rules
        .iter()
        .map(|(name, rule)| {
            let value = parent
                .get(name)
                .ok_or_else(|| err("FACTOR_COMPOSITION_IMPORT_PARAMETER"))?;
            rule.check(value)?;
            Ok((name.clone(), value.clone()))
        })
        .collect::<Result<Parameters>>()?;
    if let Some(previous) = resolved.get(name) {
        if path.len() + previous.height > MAX_EXPR_DEPTH {
            return Err(err("FACTOR_EXPR_DEPTH_BUDGET"));
        }
        if previous.parameters != params {
            return Err(err("FACTOR_COMPOSITION_IMPORT_PARAMETER"));
        }
        return Ok(previous.height);
    }
    if !path.insert(name.to_owned()) {
        return Err(err("FACTOR_COMPOSITION_IMPORT_CYCLE"));
    }
    let mut height = 1;
    for dependency in &composition.imports {
        height = height.max(1 + resolve_import(dependency, &params, supplied, resolved, path)?);
    }
    path.remove(name);
    resolved.insert(
        name.to_owned(),
        ResolvedImport {
            parameters: params,
            height,
        },
    );
    Ok(height)
}
