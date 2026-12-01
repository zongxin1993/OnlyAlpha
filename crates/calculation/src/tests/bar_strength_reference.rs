use std::collections::{BTreeMap, BTreeSet};

use bigdecimal::{BigDecimal as Decimal, RoundingMode};
use serde_json::{Value, json};

use crate::factor_expr::{DagState, FactorAsset, FactorExpr};

const BOP: &str = include_str!("../../../../examples/tb-lib/indicator/bop.json");
const IBS: &str = include_str!("../../../../examples/tb-lib/indicator/ibs.json");
const CASES: &str = include_str!("../../../../test-data/ta-lib-0.8.3/bar-strength/cases.tsv");
const OUTPUTS: &str = include_str!("../../../../test-data/ta-lib-0.8.3/bar-strength/outputs.tsv");
const BOP_FIELDS: &[&str] = &["open", "high", "low", "close"];
const IBS_FIELDS: &[&str] = &["high", "low", "close"];

type Column = Vec<Option<Decimal>>;
type Inputs = BTreeMap<String, Column>;

fn asset(function: &str) -> (FactorAsset, &'static [&'static str]) {
    let (source, fields) = match function {
        "bop" => (BOP, BOP_FIELDS),
        "ibs" => (IBS, IBS_FIELDS),
        _ => panic!("unknown reference function {function}"),
    };
    (
        FactorAsset::from_json(&format!("{function}.json"), source).unwrap(),
        fields,
    )
}

fn request(function: &str) -> Value {
    json!({
        "factor_set": "onlyalpha.talib.indicators",
        "factor_set_version": "1",
        "name": function
    })
}

fn allowed(fields: &[&str]) -> BTreeSet<String> {
    fields.iter().map(|field| (*field).to_owned()).collect()
}

fn fixture_rows(text: &str) -> impl Iterator<Item = [&str; 5]> {
    text.lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| line.split('\t').collect::<Vec<_>>().try_into().unwrap())
}

fn inputs(fields: &[&str], prices: &str) -> Inputs {
    let columns: Vec<_> = prices.split(';').collect();
    assert_eq!(fields.len(), columns.len());
    fields
        .iter()
        .zip(columns)
        .map(|(&field, values)| {
            let column = values
                .split(',')
                .map(|value| (value != "NaN").then(|| value.parse().unwrap()))
                .collect();
            (field.to_owned(), column)
        })
        .collect()
}

fn decode_input(value: &Decimal) -> Decimal {
    let wire = value.to_string().parse::<f64>().unwrap();
    assert!(wire.is_finite());
    let decoded = Decimal::try_from(wire).unwrap();
    assert_eq!(
        decoded.to_string().parse::<f64>().unwrap().to_bits(),
        wire.to_bits()
    );
    decoded
}

fn official_value(token: &str) -> Option<Decimal> {
    let (text, bits) = token.split_once('@').unwrap();
    let actual = f64::from_bits(u64::from_str_radix(bits, 16).unwrap());
    let printed = text.parse::<f64>().unwrap();
    if text == "NaN" {
        assert!(printed.is_nan() && actual.is_nan());
        return None;
    }
    assert_eq!(printed.to_bits(), actual.to_bits());
    Some(
        Decimal::try_from(actual)
            .unwrap()
            .with_scale_round(12, RoundingMode::HalfEven),
    )
}

fn event_at(inputs: &Inputs, index: usize) -> BTreeMap<String, Option<Decimal>> {
    inputs
        .iter()
        .map(|(name, values)| (name.clone(), values[index].clone()))
        .collect()
}

fn check_modes(expr: &FactorExpr, inputs: &Inputs, label: &str) -> Column {
    let vector = expr.evaluate_vector(inputs).unwrap();
    let panel = expr.evaluate_panel(std::slice::from_ref(inputs)).unwrap();
    assert_eq!(panel.as_slice(), std::slice::from_ref(&vector), "{label}");
    assert_eq!(vector.len(), inputs["close"].len(), "{label}");
    let mut event = expr.event_executor().unwrap();
    for (index, expected) in vector.iter().enumerate() {
        let end = index + 1;
        let prefix = inputs
            .iter()
            .map(|(name, values)| (name.clone(), values[..end].to_vec()))
            .collect();
        assert_eq!(
            expr.evaluate_vector(&prefix).unwrap(),
            vector[..end],
            "{label} prefix {end}"
        );

        let bytes = serde_json::to_vec(&event.capture_state().to_record()).unwrap();
        let checkpoint = DagState::from_record(&serde_json::from_slice(&bytes).unwrap()).unwrap();
        let mut restored = expr.event_executor().unwrap();
        restored.restore_state(checkpoint).unwrap();
        assert_eq!(restored.step_count(), index as u64);
        for (row, expected) in vector.iter().enumerate().skip(index) {
            assert_eq!(
                &restored.step(&event_at(inputs, row)).unwrap(),
                expected,
                "{label} checkpoint {index}, row {row}"
            );
        }
        assert_eq!(
            &event.step(&event_at(inputs, index)).unwrap(),
            expected,
            "{label} row {index}"
        );
    }
    vector
}

fn assert_independent_values(id: &str, actual: &Column) {
    let expected: &[&str] = match id {
        "bop_signed_and_flat" => &["0.5", "-0.5", "0", "0", "0"],
        "ibs_boundaries_and_flat" => &["1", "0", "0.5", "0.5", "0.5"],
        "bop_missing_operands" => &["0", "_", "_", "_", "_", "0"],
        "ibs_missing_operands" => &["0.5", "_", "_", "_", "_", "0"],
        "bop_repeating_quotients" | "ibs_repeating_quotients" => {
            &["0.333333333333", "0.666666666667"]
        }
        _ => return,
    };
    let expected: Column = expected
        .iter()
        .map(|&value| (value != "_").then(|| value.parse().unwrap()))
        .collect();
    assert_eq!(actual, &expected, "{id} independent expectation");
}

#[test]
fn bar_strength_factors_match_official_rust_with_aligned_positions() {
    let mut outputs = fixture_rows(OUTPUTS);
    let mut counts = (0, 0, 0, 0);
    for [id, function, params, start, prices] in fixture_rows(CASES) {
        assert_eq!(params, "-");
        let (asset, fields) = asset(function);
        let bound = asset
            .bind_with_allowed_fields(&request(function).to_string(), &[], &allowed(fields))
            .unwrap();
        let expr = bound.expr();
        assert_eq!(expr.minimum_observations(), 1, "{id}");
        let original = inputs(fields, prices);
        let [official_id, lookback, begin, count, values] = outputs.next().unwrap();
        assert_eq!((official_id, lookback, begin), (id, "0", start));
        let begin: usize = begin.parse().unwrap();
        let count: usize = count.parse().unwrap();
        let expected: Column = values.split(',').map(official_value).collect();
        assert_eq!(count, expected.len(), "{id}");

        let decoded: Inputs = original
            .iter()
            .map(|(name, column)| {
                let values = column
                    .iter()
                    .map(|cell| cell.as_ref().map(decode_input))
                    .collect();
                (name.clone(), values)
            })
            .collect();
        let actual = check_modes(expr, &original, id);
        assert_eq!(begin + count, actual.len(), "{id}");
        if id.ends_with("_quote_collision") {
            assert_ne!(original, decoded, "{id}");
            let collapsed = Some(Decimal::from(1_000_000_000_000_i64));
            assert!(
                decoded
                    .values()
                    .all(|column| column.as_slice() == std::slice::from_ref(&collapsed))
            );
            let normalized = check_modes(expr, &decoded, id);
            assert_eq!(normalized[begin..], expected, "{id} same input");
            assert_eq!(actual, [Some(1.into())], "{id} original Decimal quotes");
            assert_ne!(actual, normalized, "{id} representation difference");
            counts.3 += 1;
        } else {
            assert_eq!(original, decoded, "{id} same numeric inputs");
            assert_eq!(actual[begin..], expected, "{id} official reference");
            assert_independent_values(id, &actual);
        }
        let missing = expected.iter().filter(|value| value.is_none()).count();
        counts.0 += 1;
        counts.1 += count - missing;
        counts.2 += missing;
    }
    assert!(outputs.next().is_none());
    assert_eq!(counts, (12, 28, 8, 2));
}

#[test]
fn bar_strength_factors_reject_missing_columns_unlisted_fields_and_overrides() {
    for function in ["bop", "ibs"] {
        let (asset, fields) = asset(function);
        let request = request(function);
        let allowed_fields = allowed(fields);
        let bound = asset
            .bind_with_allowed_fields(&request.to_string(), &[], &allowed_fields)
            .unwrap();
        let row: BTreeMap<_, _> = fields
            .iter()
            .map(|&field| (field.to_owned(), Some(5.into())))
            .collect();
        for &field in fields {
            let mut denied = allowed_fields.clone();
            denied.remove(field);
            assert_eq!(
                asset
                    .bind_with_allowed_fields(&request.to_string(), &[], &denied)
                    .unwrap_err()
                    .to_string(),
                "FACTOR_EXPR_UNDECLARED_INPUT"
            );
            let mut missing = row.clone();
            missing.remove(field);
            let columns = missing
                .iter()
                .map(|(name, value)| (name.clone(), vec![value.clone()]))
                .collect();
            assert_eq!(
                bound
                    .expr()
                    .evaluate_vector(&columns)
                    .unwrap_err()
                    .to_string(),
                "FACTOR_EXPR_MISSING_INPUT"
            );
            let mut event = bound.expr().event_executor().unwrap();
            assert_eq!(
                event.step(&missing).unwrap_err().to_string(),
                "FACTOR_EXPR_MISSING_INPUT"
            );
            assert_eq!(event.step_count(), 0);
        }
        let mut overrides = request;
        overrides["parameters"] = json!({"period": 1});
        assert_eq!(
            asset
                .bind_with_allowed_fields(&overrides.to_string(), &[], &allowed_fields)
                .unwrap_err()
                .to_string(),
            "FACTOR_COMPOSITION_PARAMETER_UNKNOWN"
        );
    }
}
