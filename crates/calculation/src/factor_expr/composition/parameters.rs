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
pub(super) enum Parameter {
    Integer(u64),
    Decimal(Decimal),
}

impl Parameter {
    pub(super) fn number(&self) -> Decimal {
        match self {
            Self::Integer(value) => (*value).into(),
            Self::Decimal(value) => value.clone(),
        }
    }

    pub(super) fn integer(&self) -> Option<u64> {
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
    default: Parameter,
    minimum: Parameter,
    maximum: Parameter,
}

impl Rule {
    fn read(source: &str) -> Result<Self> {
        let document = parse_value(source)?;
        let fields = fields(&document)?;
        let parse: fn(&str) -> Result<Parameter> = match read_string(fields["type"], 16)?.as_str() {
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

    pub(super) fn check(&self, value: &Parameter) -> Result<()> {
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

    fn resolve(&self, override_value: &str) -> Result<Parameter> {
        let value = if self.default.integer().is_some() {
            integer(override_value)?
        } else {
            decimal(override_value)?
        };
        self.check(&value)?;
        Ok(value)
    }
}

pub(super) type Rules = BTreeMap<String, Rule>;
pub(super) type Parameters = BTreeMap<String, Parameter>;

pub(super) fn rules(source: &str) -> Result<Rules> {
    fields(&parse_value(source)?)?
        .into_iter()
        .map(|(name, source)| Ok((identifier(name)?, Rule::read(source)?)))
        .collect()
}

pub(super) fn resolve(rules: &Rules, overrides: Option<&str>) -> Result<Parameters> {
    let mut effective = rules
        .iter()
        .map(|(name, rule)| (name.clone(), rule.default.clone()))
        .collect::<Parameters>();
    if let Some(source) = overrides {
        for (name, raw) in fields(&parse_value(source)?)? {
            let rule = rules
                .get(&name)
                .ok_or_else(|| err("FACTOR_COMPOSITION_PARAMETER_UNKNOWN"))?;
            effective.insert(name, rule.resolve(raw)?);
        }
    }
    Ok(effective)
}

fn integer(raw: &str) -> Result<Parameter> {
    raw.parse::<u64>()
        .ok()
        .filter(|value| *value <= MAX_WINDOW as u64)
        .map(Parameter::Integer)
        .ok_or_else(|| err("FACTOR_COMPOSITION_PARAMETER_INTEGER"))
}

fn decimal(raw: &str) -> Result<Parameter> {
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
    if value.digits() > MAX_INPUT_DIGITS
        || value.as_bigint_and_exponent().1.unsigned_abs() > MAX_INPUT_SCALE as u64
    {
        return Err(err("FACTOR_EXPR_NUMERIC_BUDGET"));
    }
    Ok(Parameter::Decimal(if value == 0 {
        0.into()
    } else {
        value.normalized()
    }))
}
