//! Exact integer evaluation for bound window sizes and static conditions.

use super::super::parser::{BinaryOp, Expr, UnaryOp};
use crate::{Result, record::err};

fn invalid() -> crate::CalculationError {
    err("FACTOR_EXPR_INTEGER_PARAM_REQUIRED")
}

pub(in crate::factor_expr) fn integer(source: &Expr) -> Result<Option<i64>> {
    match source {
        Expr::Number { value, .. }
        | Expr::BoundParameter {
            value,
            integer: true,
        } if value.is_integer() => value
            .with_scale(0)
            .to_plain_string()
            .parse()
            .map(Some)
            .map_err(|_| invalid()),
        Expr::Unary {
            op: UnaryOp::Pos,
            expr,
        } => integer(expr),
        Expr::Unary {
            op: UnaryOp::Neg,
            expr,
        } => integer(expr)?
            .map(|n| n.checked_neg().ok_or_else(invalid))
            .transpose(),
        Expr::Binary { op, lhs, rhs }
            if matches!(op, BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul) =>
        {
            let (Some(a), Some(b)) = (integer(lhs)?, integer(rhs)?) else {
                return Ok(None);
            };
            match op {
                BinaryOp::Add => a.checked_add(b),
                BinaryOp::Sub => a.checked_sub(b),
                BinaryOp::Mul => a.checked_mul(b),
                _ => unreachable!("integer operator"),
            }
            .map(Some)
            .ok_or_else(invalid)
        }
        Expr::Call { name, args } if name.eq_ignore_ascii_case("floordiv") => {
            let [left, right] = args.as_slice() else {
                return Err(err("FACTOR_EXPR_ARITY"));
            };
            let (Some(dividend), Some(divisor)) = (integer(left)?, integer(right)?) else {
                return Err(invalid());
            };
            if divisor <= 0 {
                return Err(invalid());
            }
            Ok(Some(dividend.div_euclid(divisor)))
        }
        Expr::Call { name, args } if name.eq_ignore_ascii_case("intsqrt") => {
            let [arg] = args.as_slice() else {
                return Err(err("FACTOR_EXPR_ARITY"));
            };
            let value = integer(arg)?
                .filter(|value| *value >= 0)
                .ok_or_else(invalid)?;
            Ok(Some(value.isqrt()))
        }
        Expr::Call { name, args } if name.eq_ignore_ascii_case("max2") => {
            let [left, right] = args.as_slice() else {
                return Err(err("FACTOR_EXPR_ARITY"));
            };
            Ok(integer(left)?.zip(integer(right)?).map(|(a, b)| a.max(b)))
        }
        _ => Ok(None),
    }
}

pub(in crate::factor_expr) fn predicate(condition: &Expr) -> Result<Option<bool>> {
    let Expr::Binary { op, lhs, rhs } = condition else {
        return Ok(None);
    };
    if !matches!(
        op,
        BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge | BinaryOp::Eq | BinaryOp::Ne
    ) {
        return Ok(None);
    }
    if !is_integer_source(lhs) || !is_integer_source(rhs) {
        return Ok(None);
    }
    let (Some(left), Some(right)) = (integer(lhs)?, integer(rhs)?) else {
        return Ok(None);
    };
    Ok(Some(match op {
        BinaryOp::Lt => left < right,
        BinaryOp::Le => left <= right,
        BinaryOp::Gt => left > right,
        BinaryOp::Ge => left >= right,
        BinaryOp::Eq => left == right,
        BinaryOp::Ne => left != right,
        _ => unreachable!("integer comparison"),
    }))
}

fn is_integer_source(source: &Expr) -> bool {
    match source {
        Expr::Number { value, .. } => value.is_integer(),
        Expr::BoundParameter { integer, .. } => *integer,
        Expr::Unary {
            op: UnaryOp::Pos | UnaryOp::Neg,
            expr,
        } => is_integer_source(expr),
        Expr::Binary {
            op: BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul,
            lhs,
            rhs,
        } => is_integer_source(lhs) && is_integer_source(rhs),
        Expr::Call { name, args }
            if ["floordiv", "intsqrt", "max2"]
                .iter()
                .any(|key| name.eq_ignore_ascii_case(key)) =>
        {
            args.iter().all(is_integer_source)
        }
        _ => false,
    }
}
