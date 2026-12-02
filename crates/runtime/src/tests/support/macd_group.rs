use onlyalpha_calculation::factor_expr::{BoundFactorGroup, FactorGroup};
use onlyalpha_calculation::factor_expr::{FactorBindingRequest, FactorParameter};
use serde_json::{Value, json};

const MACD: &str = include_str!("../../../../../examples/tb-lib/indicator/macd.group.json");
const MEMBERS: [(&str, &str); 5] = [
    (
        "macd_dif.json",
        include_str!("../../../../../examples/tb-lib/indicator/macd_dif.json"),
    ),
    (
        "macd_dea.json",
        include_str!("../../../../../examples/tb-lib/indicator/macd_dea.json"),
    ),
    (
        "macd_bar.json",
        include_str!("../../../../../examples/tb-lib/indicator/macd_bar.json"),
    ),
    (
        "macd_gold_cross.json",
        include_str!("../../../../../examples/tb-lib/indicator/macd_gold_cross.json"),
    ),
    (
        "macd_dead_cross.json",
        include_str!("../../../../../examples/tb-lib/indicator/macd_dead_cross.json"),
    ),
];
pub(crate) const NAMES: [&str; 5] = [
    "macd_dif",
    "macd_dea",
    "macd_bar",
    "macd_gold_cross",
    "macd_dead_cross",
];

pub(crate) fn group(parameters: &[(&str, u64)], version: &str) -> BoundFactorGroup {
    let definition = if version == "1" {
        FactorGroup::from_json("macd.group.json", MACD, &MEMBERS)
    } else {
        let set_version = |text: &str| {
            let mut record: Value = serde_json::from_str(text).unwrap();
            record["factor_set_version"] = json!(version);
            record.to_string()
        };
        let definition = set_version(MACD);
        let members = MEMBERS.map(|(name, text)| (name, set_version(text)));
        let inputs = members
            .each_ref()
            .map(|(name, text)| (*name, text.as_str()));
        FactorGroup::from_json("macd.group.json", &definition, &inputs)
    };
    let request = FactorBindingRequest::group("onlyalpha.talib.indicators", version, "macd")
        .with_parameters(
            parameters
                .iter()
                .map(|&(name, period)| (name.to_owned(), FactorParameter::Integer(period)))
                .collect(),
        );
    definition.unwrap().bind(&request).unwrap()
}
