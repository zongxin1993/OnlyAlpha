//! Bound the complete source paths before compilation discards static operands.

use super::{Definition, MAX_EXPR_DEPTH};
use crate::{Result, factor_expr::parser::Expr, record::err};
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn validate(roots: &[Expr], definitions: &BTreeMap<String, Definition>) -> Result<()> {
    let mut paths = SourcePaths {
        definitions,
        heights: BTreeMap::new(),
        visiting: BTreeSet::new(),
    };
    for root in roots {
        paths.expression(root, 1)?;
    }
    for name in definitions.keys() {
        paths.definition(name, 1)?;
    }
    Ok(())
}

struct SourcePaths<'a> {
    definitions: &'a BTreeMap<String, Definition>,
    heights: BTreeMap<String, usize>,
    visiting: BTreeSet<String>,
}

impl SourcePaths<'_> {
    fn expression(&mut self, expr: &Expr, depth: usize) -> Result<usize> {
        check(depth)?;
        let next = depth + 1;
        let children = match expr {
            Expr::Definition(name) => self.definition(name, next)?,
            Expr::Unary { expr, .. } => self.expression(expr, next)?,
            Expr::Binary { lhs, rhs, .. } => {
                self.expression(lhs, next)?.max(self.expression(rhs, next)?)
            }
            Expr::Call { args, .. } => {
                // Static window and offset arguments are children as well.
                let mut maximum = 0;
                for arg in args {
                    maximum = maximum.max(self.expression(arg, next)?);
                }
                maximum
            }
            Expr::Field(_)
            | Expr::Number { .. }
            | Expr::BoundParameter { .. }
            | Expr::Parameter(_) => 0,
        };
        Ok(1 + children)
    }

    fn definition(&mut self, name: &str, depth: usize) -> Result<usize> {
        check(depth)?;
        if let Some(&height) = self.heights.get(name) {
            check(depth + height - 1)?;
            return Ok(height);
        }
        if !self.visiting.insert(name.to_owned()) {
            return Err(err("FACTOR_GROUP_DEFINITION_CYCLE"));
        }
        let definitions = self.definitions;
        let height = match definitions
            .get(name)
            .ok_or_else(|| err("FACTOR_GROUP_UNKNOWN_DEFINITION"))?
        {
            Definition::Formula(expr) => self.expression(expr, depth)?,
            Definition::Choice { cases, .. } => {
                let mut maximum = 0;
                for expr in cases.values() {
                    maximum = maximum.max(self.expression(expr, depth)?);
                }
                maximum
            }
        };
        self.visiting.remove(name);
        self.heights.insert(name.to_owned(), height);
        Ok(height)
    }
}

fn check(depth: usize) -> Result<()> {
    if depth > MAX_EXPR_DEPTH {
        Err(err("FACTOR_EXPR_DEPTH_BUDGET"))
    } else {
        Ok(())
    }
}
