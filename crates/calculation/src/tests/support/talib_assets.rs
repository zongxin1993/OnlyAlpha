use crate::factor_expr::{BoundFactorAsset, BoundFactorGroup, FactorAsset, FactorGroup};
use crate::factor_expr::{FactorBindingRequest, FactorParameter};
use crate::talib_case_support::{check_description, check_member_descriptions};
use std::collections::{BTreeMap, BTreeSet};

const STANDALONE: [(&str, &str); 12] = [
    (
        "sma.json",
        include_str!("../../../../../examples/tb-lib/indicator/sma.json"),
    ),
    (
        "ema.json",
        include_str!("../../../../../examples/tb-lib/indicator/ema.json"),
    ),
    (
        "roc.json",
        include_str!("../../../../../examples/tb-lib/indicator/roc.json"),
    ),
    (
        "obv.json",
        include_str!("../../../../../examples/tb-lib/indicator/obv.json"),
    ),
    (
        "wma.json",
        include_str!("../../../../../examples/tb-lib/indicator/wma.json"),
    ),
    (
        "trima.json",
        include_str!("../../../../../examples/tb-lib/indicator/trima.json"),
    ),
    (
        "dema.json",
        include_str!("../../../../../examples/tb-lib/indicator/dema.json"),
    ),
    (
        "tema.json",
        include_str!("../../../../../examples/tb-lib/indicator/tema.json"),
    ),
    (
        "hma.json",
        include_str!("../../../../../examples/tb-lib/indicator/hma.json"),
    ),
    (
        "zlema.json",
        include_str!("../../../../../examples/tb-lib/indicator/zlema.json"),
    ),
    (
        "rma.json",
        include_str!("../../../../../examples/tb-lib/indicator/rma.json"),
    ),
    (
        "ma.json",
        include_str!("../../../../../examples/tb-lib/indicator/ma.json"),
    ),
];
const BBANDS: &str = include_str!("../../../../../examples/tb-lib/indicator/bbands.group.json");
const MEMBERS: [(&str, &str); 3] = [
    (
        "bbands_upper.json",
        include_str!("../../../../../examples/tb-lib/indicator/bbands_upper.json"),
    ),
    (
        "bbands_middle.json",
        include_str!("../../../../../examples/tb-lib/indicator/bbands_middle.json"),
    ),
    (
        "bbands_lower.json",
        include_str!("../../../../../examples/tb-lib/indicator/bbands_lower.json"),
    ),
];

pub(super) fn asset(name: &str) -> FactorAsset {
    let file = format!("{name}.json");
    let (_, source) = STANDALONE
        .iter()
        .find(|(basename, _)| *basename == file)
        .unwrap();
    let asset = FactorAsset::from_json(&file, source).unwrap();
    check_description(source, asset.description().unwrap());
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

pub(super) fn asset_request(name: &str) -> FactorBindingRequest<'_> {
    FactorBindingRequest::asset("onlyalpha.talib.indicators", "1", name)
}

pub(super) fn bbands_request() -> FactorBindingRequest<'static> {
    FactorBindingRequest::group("onlyalpha.talib.indicators", "1", "bbands")
}

pub(super) fn bind_standalone(
    name: &str,
    params: BTreeMap<String, FactorParameter>,
) -> crate::Result<BoundFactorAsset> {
    let dependencies = if name == "ma" {
        ma_dependencies()
    } else {
        Vec::new()
    };
    let allowed = BTreeSet::from(["close".to_owned(), "volume".to_owned()]);
    asset(name).bind_with_allowed_fields(
        &asset_request(name).with_parameters(params),
        &dependencies,
        &allowed,
    )
}

pub(super) fn bind_bbands(
    params: BTreeMap<String, FactorParameter>,
) -> crate::Result<BoundFactorGroup> {
    let group = bbands().bind_with_dependencies(
        &bbands_request().with_parameters(params),
        &bbands_dependencies(),
        Some(&BTreeSet::from(["close".to_owned()])),
    )?;
    check_member_descriptions(&group, &MEMBERS);
    Ok(group)
}
