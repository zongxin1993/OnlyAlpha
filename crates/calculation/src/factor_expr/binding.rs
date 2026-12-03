use super::FactorParameter;
use std::collections::BTreeMap;

/// The declared identity being bound within a factor set version.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FactorBindingTarget<'a> {
    Asset(&'a str),
    Group(&'a str),
}

/// Resolves a loaded factor asset or group with typed parameter overrides.
#[derive(Clone, Debug)]
pub struct FactorBindingRequest<'a> {
    pub factor_set: &'a str,
    pub factor_set_version: &'a str,
    pub target: FactorBindingTarget<'a>,
    pub parameters: BTreeMap<String, FactorParameter>,
}

impl<'a> FactorBindingRequest<'a> {
    pub fn asset(factor_set: &'a str, factor_set_version: &'a str, name: &'a str) -> Self {
        Self {
            factor_set,
            factor_set_version,
            target: FactorBindingTarget::Asset(name),
            parameters: BTreeMap::new(),
        }
    }

    pub fn group(factor_set: &'a str, factor_set_version: &'a str, name: &'a str) -> Self {
        Self {
            factor_set,
            factor_set_version,
            target: FactorBindingTarget::Group(name),
            parameters: BTreeMap::new(),
        }
    }

    pub fn with_parameters(mut self, parameters: BTreeMap<String, FactorParameter>) -> Self {
        self.parameters = parameters;
        self
    }
}
