use crate::callback::{
    DecisionTime, StrategyError, StrategyFactor, StrategyFactors, StrategyParameter,
    StrategyResult, StrategySchedule, canonical_decimal,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub const CALLBACK_WIT_VERSION: &str = "onlyalpha:strategy@2.0.0";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FactorBinding {
    pub revision: String,
    pub expression_sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StrategyInputBinding {
    pub universe_sha256: String,
    pub bar_semantic_sha256: String,
    pub calendar_version: String,
    pub visibility_policy_sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StrategyDefinition {
    schedule: StrategySchedule,
    artifact_sha256: String,
    factors: BTreeMap<String, FactorBinding>,
    params: BTreeMap<String, StrategyParameter>,
    input: StrategyInputBinding,
    fingerprint: String,
}

impl StrategyDefinition {
    pub fn new(
        schedule: StrategySchedule,
        artifact_sha256: String,
        factors: BTreeMap<String, FactorBinding>,
        mut params: BTreeMap<String, StrategyParameter>,
        input: StrategyInputBinding,
    ) -> StrategyResult<Self> {
        if ![
            &artifact_sha256,
            &input.universe_sha256,
            &input.bar_semantic_sha256,
            &input.calendar_version,
            &input.visibility_policy_sha256,
        ]
        .into_iter()
        .all(|value| is_digest(value))
        {
            return Err(StrategyError::InvalidDefinition(
                "expected lowercase SHA-256",
            ));
        }
        if factors.iter().any(|(alias, binding)| {
            !valid_name(alias)
                || !is_digest(&binding.revision)
                || !is_digest(&binding.expression_sha256)
        }) || params.keys().any(|name| !valid_name(name))
        {
            return Err(StrategyError::InvalidDefinition(
                "invalid factor or parameter binding",
            ));
        }
        let uses_atr =
            params.contains_key("stop_atr_milli") || params.contains_key("trailing_atr_milli");
        if uses_atr
            || params.contains_key("max_position_bps")
            || params
                .values()
                .any(|p| matches!(p, StrategyParameter::RiskBps(_)))
        {
            crate::management::Management::validate_plan(&params)?;
        }
        for (name, parameter) in &mut params {
            if let StrategyParameter::Conditions(rules) = parameter
                && (name != "conditions"
                    || rules
                        .required_aliases(uses_atr)?
                        .into_iter()
                        .ne(factors.keys().map(String::as_str)))
            {
                return Err(StrategyError::InvalidDefinition(
                    "conditions must bind exactly the declared factors",
                ));
            }
            if parameter.dynamic_size()
                && (!matches!(name.as_str(), "quantity" | "target_quantity")
                    || !parameter.valid_size())
            {
                return Err(StrategyError::InvalidDefinition("invalid sizing parameter"));
            }
            if let StrategyParameter::Decimal(value) | StrategyParameter::Notional(value) =
                parameter
            {
                let invalid = || StrategyError::InvalidDefinition("invalid decimal parameter");
                let canonical = canonical_decimal(value).ok_or_else(invalid)?;
                *value = canonical.parse().map_err(|_| invalid())?;
            }
        }
        let mut definition = Self {
            schedule,
            artifact_sha256,
            factors,
            params,
            input,
            fingerprint: String::new(),
        };
        definition.fingerprint = crate::record_fingerprint(&definition.to_record());
        Ok(definition)
    }

    pub fn schedule(&self) -> StrategySchedule {
        self.schedule
    }

    pub fn artifact_sha256(&self) -> &str {
        &self.artifact_sha256
    }

    pub fn factors(&self) -> &BTreeMap<String, FactorBinding> {
        &self.factors
    }

    pub fn previous_for(&self, alias: &str) -> bool {
        matches!(self.params.get("conditions"),Some(StrategyParameter::Conditions(c)) if c.previous_for(alias))
    }

    pub fn params(&self) -> &BTreeMap<String, StrategyParameter> {
        &self.params
    }

    pub fn input(&self) -> &StrategyInputBinding {
        &self.input
    }

    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    pub fn to_record(&self) -> Value {
        let factors = self.factors.iter().map(|(name, binding)| {
            (name.clone(), json!({"revision": binding.revision, "expression_sha256": binding.expression_sha256}))
        }).collect::<serde_json::Map<_, _>>();
        let params = self
            .params
            .iter()
            .map(|(name, value)| {
                let value = match value {
                    StrategyParameter::Conditions(rules) => rules.to_record(),
                    StrategyParameter::RiskBps(bps) => json!({"risk_bps":bps}),
                    StrategyParameter::EquityBps(bps) => json!({"equity_bps":bps}),
                    StrategyParameter::Notional(n) => {
                        json!({"notional":canonical_decimal(n).expect("validated parameter")})
                    }
                    StrategyParameter::Integer(value) => json!({"integer": value}),
                    StrategyParameter::Decimal(value) => {
                        json!({"decimal": canonical_decimal(value).expect("validated parameter")})
                    }
                };
                (name.clone(), value)
            })
            .collect::<serde_json::Map<_, _>>();
        json!({
            "schema_version": 1,
            "wit_version": CALLBACK_WIT_VERSION,
            "numeric_policy": "DECIMAL28_HALF_EVEN_Q12_V1",
            "schedule": self.schedule.as_str(),
            "artifact_sha256": self.artifact_sha256,
            "factors": factors,
            "params": params,
            "universe_sha256": self.input.universe_sha256,
            "bar_semantic_sha256": self.input.bar_semantic_sha256,
            "calendar_version": self.input.calendar_version,
            "visibility_policy_sha256": self.input.visibility_policy_sha256,
        })
    }

    pub fn from_record(record: &Value) -> StrategyResult<Self> {
        let invalid = || StrategyError::InvalidDefinition("invalid callback definition record");
        let schedule = match record["schedule"].as_str() {
            Some("instrument-bar-close") => StrategySchedule::InstrumentBarClose,
            Some("portfolio-weekly-close") => StrategySchedule::PortfolioWeeklyClose,
            _ => return Err(invalid()),
        };
        let field = |key: &str| record[key].as_str().map(str::to_owned).ok_or_else(invalid);
        let factors = record["factors"]
            .as_object()
            .ok_or_else(invalid)?
            .iter()
            .map(|(name, value)| {
                Ok((
                    name.clone(),
                    FactorBinding {
                        revision: value["revision"].as_str().ok_or_else(invalid)?.into(),
                        expression_sha256: value["expression_sha256"]
                            .as_str()
                            .ok_or_else(invalid)?
                            .into(),
                    },
                ))
            })
            .collect::<StrategyResult<_>>()?;
        let params = record["params"]
            .as_object()
            .ok_or_else(invalid)?
            .iter()
            .map(|(name, value)| {
                let parameter = if name == "conditions" && value.get("entry").is_some() {
                    StrategyParameter::Conditions(crate::conditions::Conditions::from_record(
                        value,
                    )?)
                } else if let Some(n) = value["notional"].as_str() {
                    StrategyParameter::Notional(n.parse().map_err(|_| invalid())?)
                } else if let Some(n) = value["risk_bps"].as_i64() {
                    StrategyParameter::RiskBps(n)
                } else if let Some(n) = value["equity_bps"].as_i64() {
                    StrategyParameter::EquityBps(n)
                } else if let Some(value) = value["integer"].as_i64() {
                    StrategyParameter::Integer(value)
                } else {
                    let value = value["decimal"].as_str().ok_or_else(invalid)?;
                    StrategyParameter::Decimal(value.parse().map_err(|_| invalid())?)
                };
                Ok((name.clone(), parameter))
            })
            .collect::<StrategyResult<_>>()?;
        let definition = Self::new(
            schedule,
            field("artifact_sha256")?,
            factors,
            params,
            StrategyInputBinding {
                universe_sha256: field("universe_sha256")?,
                bar_semantic_sha256: field("bar_semantic_sha256")?,
                calendar_version: field("calendar_version")?,
                visibility_policy_sha256: field("visibility_policy_sha256")?,
            },
        )?;
        if definition.to_record() != *record {
            return Err(invalid());
        }
        Ok(definition)
    }

    pub fn verify_artifact(&self, bytes: &[u8]) -> StrategyResult<()> {
        let actual = crate::record::content_fingerprint(bytes);
        if actual != self.artifact_sha256 {
            return Err(StrategyError::ArtifactMismatch);
        }
        Ok(())
    }

    pub fn verify_declaration(
        &self,
        schedule: StrategySchedule,
        mut factors: Vec<&str>,
    ) -> StrategyResult<()> {
        factors.sort_unstable();
        if schedule != self.schedule
            || !factors
                .into_iter()
                .eq(self.factors.keys().map(String::as_str))
        {
            return Err(StrategyError::InvalidDefinition(
                "artifact declaration does not match the definition",
            ));
        }
        Ok(())
    }

    pub fn validate_context(
        &self,
        schedule: StrategySchedule,
        time: &DecisionTime<'_>,
        params: &BTreeMap<String, StrategyParameter>,
    ) -> StrategyResult<()> {
        if schedule != self.schedule
            || time.calendar_version != self.input.calendar_version
            || time.visible_until > time.as_of
        {
            return Err(StrategyError::InvalidInput(
                "decision time or scope does not match definition",
            ));
        }
        if params != &self.params {
            return Err(StrategyError::InvalidInput(
                "parameters do not match definition",
            ));
        }
        Ok(())
    }

    pub fn validate_factors(&self, factors: &StrategyFactors) -> StrategyResult<()> {
        if !factors
            .iter()
            .map(|(alias, _)| alias)
            .eq(self.factors.keys().map(String::as_str))
        {
            return Err(StrategyError::InvalidInput(
                "factor aliases do not match definition",
            ));
        }
        if factors.iter().any(|(_, factor)| {
            matches!(factor, StrategyFactor::Value(value) if canonical_decimal(value).is_none())
        }) {
            return Err(StrategyError::InvalidInput("factor exceeds decimal limits"));
        }
        Ok(())
    }
}

pub(crate) fn valid_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

pub(crate) fn is_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}
