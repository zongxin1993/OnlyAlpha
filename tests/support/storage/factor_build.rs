use std::collections::BTreeMap;

use onlyalpha::factor_build::{BuildError, FactorBuildService, FactorParameter};
use onlyalpha_json::json;

use super::{factor_confirmation::publish_test_factor, subject, unique_command};

#[cfg(target_os = "linux")]
mod second_artifact;

include!("../../issue/test_storage_factor_build.rs");

fn asset_name() -> String {
    format!("build_{}", unique_command().as_str().replace('-', ""))
}

fn source(name: &str, expression: &str) -> String {
    json!({
        "factor_set": "onlyalpha.private",
        "factor_set_version": "1",
        "name": name,
        "expression": expression,
    })
    .to_string()
}
