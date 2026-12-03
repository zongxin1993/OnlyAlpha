use super::super::{
    asset::{identifier, read_string},
    compile::canonical_decimal,
    json_contract::{fields, parse_value},
};
use crate::{Result, record::err};
use onlyalpha_json::{Value, json};
use onlyalpha_operators::algebra::{Decimal, MAX_INPUT_DIGITS, MAX_INPUT_SCALE, MAX_WINDOW};
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
/// An integer or an exact decimal parameter, as declared by the factor.
pub enum FactorParameter {
    Integer(u64),
    Decimal(Decimal),
}

impl FactorParameter {
    pub(super) fn number(&self) -> Decimal {
        match self {
            Self::Integer(value) => (*value).into(),
            Self::Decimal(value) => value.clone(),
        }
    }

    pub(in crate::factor_expr) fn integer(&self) -> Option<u64> {
        match self {
            Self::Integer(value) => Some(*value),
            Self::Decimal(_) => None,
        }
    }

    pub(super) fn record(&self) -> Value {
        match self {
            Self::Integer(value) => json!(value),
            Self::Decimal(value) => json!(canonical_decimal(value)),
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct Rule {
    default: FactorParameter,
    minimum: FactorParameter,
    maximum: FactorParameter,
}

impl Rule {
    fn read(source: &str) -> Result<Self> {
        let document = parse_value(source)?;
        let fields = fields(&document)?;
        let parse: fn(&str) -> Result<FactorParameter> =
            match read_string(fields["type"], 16)?.as_str() {
                "integer" => integer,
                "decimal" => decimal,
                _ => return Err(err("FACTOR_COMPOSITION_PARAMETER_TYPE")),
            };
        let rule = Self {
            default: parse(fields["default"])?,
            minimum: parse(fields["minimum"])?,
            maximum: parse(fields["maximum"])?,
        };
        rule.check(&rule.default)?;
        Ok(rule)
    }

    pub(super) fn check(&self, value: &FactorParameter) -> Result<()> {
        if std::mem::discriminant(&self.default) != std::mem::discriminant(value) {
            return Err(err("FACTOR_COMPOSITION_PARAMETER_TYPE"));
        }
        if value < &self.minimum || value > &self.maximum {
            return Err(err("FACTOR_COMPOSITION_PARAMETER_BOUNDS"));
        }
        Ok(())
    }

    pub(super) fn integer_range(&self) -> Result<std::ops::RangeInclusive<u64>> {
        self.minimum
            .integer()
            .zip(self.maximum.integer())
            .map(|(minimum, maximum)| minimum..=maximum)
            .ok_or_else(|| err("FACTOR_COMPOSITION_SELECTOR_TYPE"))
    }

    pub(super) fn record(&self) -> Value {
        json!({
            "type": if self.default.integer().is_some() { "integer" } else { "decimal" },
            "default": self.default.record(),
            "minimum": self.minimum.record(),
            "maximum": self.maximum.record()
        })
    }
}

pub(super) type Rules = BTreeMap<String, Rule>;
pub(super) type Parameters = BTreeMap<String, FactorParameter>;

pub(super) fn rules(source: &str) -> Result<Rules> {
    fields(&parse_value(source)?)?
        .into_iter()
        .map(|(name, source)| Ok((identifier(name)?, Rule::read(source)?)))
        .collect()
}

pub(super) fn resolve(rules: &Rules, overrides: &Parameters) -> Result<Parameters> {
    let mut effective = rules
        .iter()
        .map(|(name, rule)| (name.clone(), rule.default.clone()))
        .collect::<Parameters>();
    for (name, value) in overrides {
        let rule = rules
            .get(name)
            .ok_or_else(|| err("FACTOR_COMPOSITION_PARAMETER_UNKNOWN"))?;
        let value = match value {
            FactorParameter::Integer(value) => bounded_integer(Some(*value)),
            FactorParameter::Decimal(value) => bounded_decimal(value),
        }?;
        rule.check(&value)?;
        effective.insert(name.clone(), value);
    }
    Ok(effective)
}

fn integer(raw: &str) -> Result<FactorParameter> {
    bounded_integer(raw.parse().ok())
}

fn bounded_integer(value: Option<u64>) -> Result<FactorParameter> {
    value
        .filter(|value| *value <= MAX_WINDOW as u64)
        .map(FactorParameter::Integer)
        .ok_or_else(|| err("FACTOR_COMPOSITION_PARAMETER_INTEGER"))
}

fn decimal(raw: &str) -> Result<FactorParameter> {
    let text = read_string(raw, 512)?;
    if text.is_empty()
        || !text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || b"+-.eE".contains(&byte))
    {
        return Err(err("FACTOR_COMPOSITION_PARAMETER_DECIMAL"));
    }
    let value: Decimal = text
        .parse()
        .map_err(|_| err("FACTOR_COMPOSITION_PARAMETER_DECIMAL"))?;
    bounded_decimal(&value)
}

fn bounded_decimal(value: &Decimal) -> Result<FactorParameter> {
    if value.as_bigint_and_scale().1.unsigned_abs() > MAX_INPUT_SCALE as u64
        || value.digits() > MAX_INPUT_DIGITS
    {
        return Err(err("FACTOR_EXPR_NUMERIC_BUDGET"));
    }
    Ok(FactorParameter::Decimal(if value == &Decimal::from(0) {
        0.into()
    } else {
        value.normalized()
    }))
}
