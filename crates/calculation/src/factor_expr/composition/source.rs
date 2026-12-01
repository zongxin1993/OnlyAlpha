//! Normalize formula source and resolve names within each declaration.

use super::{
    Composition, Declaration, Definition, MAX_DAG_NODES, MAX_EXPR_DEPTH, MAX_JSON_BYTES, Parameters,
};
use crate::{
    Result,
    factor_expr::{
        compile::canonical_decimal,
        parser::{BinaryOp, Expr, UnaryOp, parse_group_expression},
    },
    record::err,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub(super) struct SourceGraph {
    pub definitions: BTreeMap<String, Definition>,
    nodes_remaining: usize,
    bytes_remaining: usize,
}

impl SourceGraph {
    pub(super) fn new() -> Self {
        Self {
            definitions: BTreeMap::new(),
            nodes_remaining: MAX_DAG_NODES,
            bytes_remaining: MAX_JSON_BYTES,
        }
    }

    pub(super) fn add_scope(
        &mut self,
        scope: &str,
        composition: &Composition,
        params: &Parameters,
        roots: &[(&str, &str)],
    ) -> Result<(Vec<Expr>, Value)> {
        // The lexer cannot produce these qualified keys from user input.
        let names = composition
            .definitions
            .keys()
            .map(|name| (name.as_str(), format!("{scope}#{name}")))
            .chain(
                composition
                    .imports
                    .iter()
                    .map(|name| (name.as_str(), format!("@{name}"))),
            )
            .collect::<BTreeMap<_, _>>();
        let mut source_definitions = BTreeMap::new();
        for (name, declaration) in &composition.definitions {
            let (definition, source) = match declaration {
                Declaration::Formula(raw) => {
                    let (expr, source) = self.formula(raw, &names, params)?;
                    (Definition::Formula(expr), source)
                }
                Declaration::Choice { parameter, cases } => {
                    let mut branches = BTreeMap::new();
                    let mut sources = BTreeMap::new();
                    for (value, raw) in cases {
                        let (expr, source) = self.formula(raw, &names, params)?;
                        branches.insert(*value, expr);
                        sources.insert(value.to_string(), source);
                    }
                    let selected = params
                        .get(parameter)
                        .and_then(|value| value.integer())
                        .ok_or_else(|| err("FACTOR_EXPR_SELECTOR_INVALID"))?;
                    (
                        Definition::Choice {
                            selected,
                            cases: branches,
                        },
                        json!({"parameter": parameter, "cases": sources}),
                    )
                }
            };
            self.definitions
                .insert(names[name.as_str()].clone(), definition);
            source_definitions.insert(name.as_str(), source);
        }
        let mut expressions = Vec::new();
        let mut source_roots = Vec::new();
        for (name, raw) in roots {
            let (expr, source) = self.formula(raw, &names, params)?;
            expressions.push(expr);
            source_roots.push(json!({"name": name, "expression": source}));
        }
        Ok((
            expressions,
            json!({
                "parameters": Value::Object(composition.rules.iter().map(|(name, rule)| (name.clone(), rule.record())).collect()),
                "definitions": source_definitions,
                "imports": composition.imports,
                "outputs": source_roots
            }),
        ))
    }

    fn formula(
        &mut self,
        raw: &str,
        names: &BTreeMap<&str, String>,
        params: &Parameters,
    ) -> Result<(Expr, Value)> {
        self.bytes_remaining = self
            .bytes_remaining
            .checked_sub(raw.len())
            .ok_or_else(|| err("FACTOR_EXPR_BYTE_BUDGET"))?;
        let mut expr = parse_group_expression(raw)?;
        let source = self.bind_ast(&mut expr, names, params, 1)?;
        Ok((expr, source))
    }

    fn bind_ast(
        &mut self,
        expr: &mut Expr,
        names: &BTreeMap<&str, String>,
        params: &Parameters,
        depth: usize,
    ) -> Result<Value> {
        if depth > MAX_EXPR_DEPTH {
            return Err(err("FACTOR_EXPR_DEPTH_BUDGET"));
        }
        self.nodes_remaining = self
            .nodes_remaining
            .checked_sub(1)
            .ok_or_else(|| err("FACTOR_EXPR_NODE_BUDGET"))?;
        match expr {
            Expr::Field(name) => Ok(json!(["field", name])),
            Expr::Parameter(name) => {
                let value = params
                    .get(name)
                    .ok_or_else(|| err("FACTOR_COMPOSITION_PARAMETER_UNKNOWN"))?;
                let source = json!(["parameter", name]);
                *expr = Expr::BoundParameter {
                    value: value.number(),
                    integer: value.integer().is_some(),
                };
                Ok(source)
            }
            Expr::Definition(name) => {
                let source = json!(["definition", name]);
                *name = names
                    .get(name.as_str())
                    .ok_or_else(|| err("FACTOR_GROUP_UNKNOWN_DEFINITION"))?
                    .clone();
                Ok(source)
            }
            Expr::Number { value, .. } => Ok(json!(["number", canonical_decimal(value)])),
            Expr::BoundParameter { .. } => unreachable!("unbound source"),
            Expr::Unary { op, expr } => Ok(json!([
                "unary",
                match op {
                    UnaryOp::Neg => "-",
                    UnaryOp::Pos => "+",
                    UnaryOp::Not => "!",
                },
                self.bind_ast(expr, names, params, depth + 1)?
            ])),
            Expr::Binary { op, lhs, rhs } => Ok(json!([
                "binary",
                match op {
                    BinaryOp::Add => "+",
                    BinaryOp::Sub => "-",
                    BinaryOp::Mul => "*",
                    BinaryOp::Div => "/",
                    BinaryOp::Lt => "<",
                    BinaryOp::Le => "<=",
                    BinaryOp::Gt => ">",
                    BinaryOp::Ge => ">=",
                    BinaryOp::Eq => "==",
                    BinaryOp::Ne => "!=",
                    BinaryOp::And => "&&",
                    BinaryOp::Or => "||",
                },
                self.bind_ast(lhs, names, params, depth + 1)?,
                self.bind_ast(rhs, names, params, depth + 1)?
            ])),
            Expr::Call { name, args } => {
                let arguments = args
                    .iter_mut()
                    .map(|expr| self.bind_ast(expr, names, params, depth + 1))
                    .collect::<Result<Vec<_>>>()?;
                Ok(json!(["call", name.to_ascii_lowercase(), arguments]))
            }
        }
    }
}
