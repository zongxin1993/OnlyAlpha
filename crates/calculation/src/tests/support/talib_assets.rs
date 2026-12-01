use crate::factor_expr::{BoundFactorAsset, BoundFactorGroup, FactorAsset, FactorGroup};
use serde_json::{Value, json};
use std::collections::BTreeSet;

const STANDALONE: [(&str, &str); 12] = [
    (
        "sma.json",
        include_str!("../../../../../examples/factor/tb-lib/indicators/sma.json"),
    ),
    (
        "ema.json",
        include_str!("../../../../../examples/factor/tb-lib/indicators/ema.json"),
    ),
    (
        "roc.json",
        include_str!("../../../../../examples/factor/tb-lib/indicators/roc.json"),
    ),
    (
        "obv.json",
        include_str!("../../../../../examples/factor/tb-lib/indicators/obv.json"),
    ),
    (
        "wma.json",
        include_str!("../../../../../examples/factor/tb-lib/indicators/wma.json"),
    ),
    (
        "trima.json",
        include_str!("../../../../../examples/factor/tb-lib/indicators/trima.json"),
    ),
    (
        "dema.json",
        include_str!("../../../../../examples/factor/tb-lib/indicators/dema.json"),
    ),
    (
        "tema.json",
        include_str!("../../../../../examples/factor/tb-lib/indicators/tema.json"),
    ),
    (
        "hma.json",
        include_str!("../../../../../examples/factor/tb-lib/indicators/hma.json"),
    ),
    (
        "zlema.json",
        include_str!("../../../../../examples/factor/tb-lib/indicators/zlema.json"),
    ),
    (
        "rma.json",
        include_str!("../../../../../examples/factor/tb-lib/indicators/rma.json"),
    ),
    (
        "ma.json",
        include_str!("../../../../../examples/factor/tb-lib/indicators/ma.json"),
    ),
];
const BBANDS: &str =
    include_str!("../../../../../examples/factor/tb-lib/indicators/bbands.group.json");
const MEMBERS: [(&str, &str); 3] = [
    (
        "bbands_upper.json",
        include_str!("../../../../../examples/factor/tb-lib/indicators/bbands_upper.json"),
    ),
    (
        "bbands_middle.json",
        include_str!("../../../../../examples/factor/tb-lib/indicators/bbands_middle.json"),
    ),
    (
        "bbands_lower.json",
        include_str!("../../../../../examples/factor/tb-lib/indicators/bbands_lower.json"),
    ),
];

pub(super) fn asset(name: &str) -> FactorAsset {
    let file = format!("{name}.json");
    let (_, source) = STANDALONE
        .iter()
        .find(|(basename, _)| *basename == file)
        .unwrap();
    let asset = FactorAsset::from_json(&file, source).unwrap();
    assert!(
        asset
            .description()
            .unwrap()
            .chars()
            .any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c))
    );
    asset
}

pub(super) fn ma_dependencies() -> Vec<(&'static str, &'static str)> {
    STANDALONE
        .into_iter()
        .filter(|(name, _)| !matches!(*name, "ma.json" | "obv.json" | "roc.json"))
        .collect()
}

pub(super) fn bbands_dependencies() -> Vec<(&'static str, &'static str)> {
    ma_dependencies()
        .into_iter()
        .chain([STANDALONE[11]])
        .collect()
}

pub(super) fn bbands() -> FactorGroup {
    FactorGroup::from_json("bbands.group.json", BBANDS, &MEMBERS).unwrap()
}

pub(super) fn request(name: &str, params: Option<Value>) -> String {
    let mut request =
        json!({"factor_set": "onlyalpha.talib.indicators", "factor_set_version": "1"});
    request[if name == "bbands" { "group" } else { "name" }] = json!(name);
    if let Some(params) = params {
        request["parameters"] = params;
    }
    request.to_string()
}

pub(super) fn bind_standalone(
    name: &str,
    params: Option<Value>,
) -> crate::Result<BoundFactorAsset> {
    let dependencies = if name == "ma" {
        ma_dependencies()
    } else {
        Vec::new()
    };
    let allowed = BTreeSet::from(["close".to_owned(), "volume".to_owned()]);
    asset(name).bind_with_allowed_fields(&request(name, params), &dependencies, &allowed)
}

pub(super) fn bind_bbands(params: Option<Value>) -> crate::Result<BoundFactorGroup> {
    bbands().bind_with_dependencies(
        &request("bbands", params),
        &bbands_dependencies(),
        Some(&BTreeSet::from(["close".to_owned()])),
    )
}
