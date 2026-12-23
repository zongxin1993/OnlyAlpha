use std::collections::BTreeMap;

use bigdecimal::BigDecimal as Decimal;

use crate::factor_expr::{
    BoundFactorGroup, DagState, FactorBindingRequest, FactorExpr, FactorGroup, FactorParameter,
};

pub(crate) const FIELDS: [&str; 4] = ["high", "low", "close", "volume"];
pub(crate) type Cell = Option<Decimal>;
pub(crate) type Inputs = BTreeMap<String, Vec<Cell>>;

pub(crate) const MACD_GROUP: &str =
    include_str!("../../../../../examples/tb-lib/indicator/macd.group.json");
pub(crate) const MACD_MEMBERS: [(&str, &str); 5] = [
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

pub(crate) fn bind_macd(
    parameters: BTreeMap<String, FactorParameter>,
) -> crate::Result<BoundFactorGroup> {
    let request = FactorBindingRequest::group("onlyalpha.talib.indicators", "1", "macd")
        .with_parameters(parameters);
    FactorGroup::from_json("macd.group.json", MACD_GROUP, &MACD_MEMBERS)?.bind(&request)
}

pub(crate) fn check_description(source: &str, actual: &str) {
    let document: serde_json::Value = serde_json::from_str(source).unwrap();
    assert_eq!(document["description"].as_str(), Some(actual));
    assert!(
        actual
            .chars()
            .any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c))
    );
}

pub(crate) fn check_member_descriptions(group: &BoundFactorGroup, sources: &[(&str, &str)]) {
    assert_eq!(group.members().len(), sources.len());
    for (member, (file, source)) in group.members().iter().zip(sources) {
        assert_eq!(member.name(), file.strip_suffix(".json").unwrap());
        check_description(source, member.description());
    }
}

pub(crate) fn rows(text: &str) -> impl Iterator<Item = &str> {
    text.lines().filter(|line| !line.starts_with('#'))
}

pub(crate) fn inputs(fields: &[&str], data: &str, start: usize) -> Inputs {
    assert_eq!(fields.len(), data.split(';').count());
    fields
        .iter()
        .copied()
        .zip(data.split(';'))
        .map(|(field, column)| {
            let values = column
                .split(',')
                .flat_map(|token| {
                    let (token, copies) = token.split_once('*').unwrap_or((token, "1"));
                    let cell = (token != "NaN").then(|| {
                        let decimal: Decimal = token.parse().unwrap();
                        assert_eq!(
                            decimal,
                            Decimal::try_from(token.parse::<f64>().unwrap()).unwrap()
                        );
                        decimal
                    });
                    std::iter::repeat_n(cell, copies.parse().unwrap())
                })
                .skip(start)
                .collect();
            (field.to_owned(), values)
        })
        .collect()
}

pub(crate) fn official(data: &str, count: usize) -> Vec<Cell> {
    if count == 0 {
        assert_eq!(data, "-");
        return Vec::new();
    }
    let values: Vec<_> = data
        .split(',')
        .map(|entry| {
            let (text, bits) = entry.split_once('@').unwrap();
            let value = f64::from_bits(u64::from_str_radix(bits, 16).unwrap());
            assert_eq!(value.to_bits(), text.parse::<f64>().unwrap().to_bits());
            if value.is_nan() {
                return None;
            }
            assert!(value.is_finite());
            Some(Decimal::try_from(value).unwrap())
        })
        .collect();
    assert_eq!(values.len(), count);
    values
}

pub(crate) fn row(inputs: &Inputs, i: usize) -> BTreeMap<String, Cell> {
    inputs
        .iter()
        .map(|(field, column)| (field.clone(), column[i].clone()))
        .collect()
}

pub(crate) fn check_modes(
    expr: &FactorExpr,
    id: &str,
    inputs: &Inputs,
    expected: &[Cell],
    lookback: usize,
) {
    let vector = expr
        .evaluate_vector(inputs)
        .unwrap_or_else(|error| panic!("{id} vector: {error}"));
    assert_eq!(vector, expected, "{id}");
    assert_eq!(
        expr.evaluate_panel(std::slice::from_ref(inputs)).unwrap(),
        vec![expected.to_vec()],
        "{id} panel"
    );
    let mut live = expr.event_executor().unwrap();
    let mut restored = Vec::new();
    let short = expected.len() < 1000;
    for (i, value) in expected.iter().enumerate() {
        if (short && i != 0) || (!short && i == lookback) {
            let prefix = inputs
                .iter()
                .map(|(field, series)| (field.clone(), series[..i].to_vec()))
                .collect();
            assert_eq!(
                expr.evaluate_vector(&prefix).unwrap(),
                expected[..i],
                "{id} prefix"
            );
            let bytes = serde_json::to_vec(&live.capture_state().to_record()).unwrap();
            let snapshot = DagState::from_record(&serde_json::from_slice(&bytes).unwrap()).unwrap();
            let mut resumed = expr.event_executor().unwrap();
            resumed.restore_state(snapshot).unwrap();
            restored.push((i, resumed));
        }
        let input = row(inputs, i);
        assert_eq!(live.step(&input).unwrap(), *value, "{id} event at {i}");
        for (cut, executor) in &mut restored {
            assert_eq!(
                executor.step(&input).unwrap(),
                *value,
                "{id} restored at {cut}, output at {i}"
            );
        }
    }
}
