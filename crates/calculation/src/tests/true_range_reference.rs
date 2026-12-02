use crate::factor_expr::FactorBindingRequest;
use crate::factor_expr::FactorParameter::Integer;
use std::collections::{BTreeMap, BTreeSet};

use bigdecimal::{BigDecimal as Decimal, RoundingMode};

use crate::factor_expr::{DagState, FactorAsset, FactorExpr};

const ASSET: &str = include_str!("../../../../examples/tb-lib/indicator/trange.json");
const CASES: &str = include_str!("../../../../test-data/ta-lib-0.8.3/trange/cases.tsv");
const OUTPUTS: &str = include_str!("../../../../test-data/ta-lib-0.8.3/trange/outputs.tsv");
fn request() -> FactorBindingRequest<'static> {
    FactorBindingRequest::asset("onlyalpha.talib.indicators", "1", "trange")
}
const FIELDS: [&str; 3] = ["high", "low", "close"];

type Column = Vec<Option<Decimal>>;
type Inputs = BTreeMap<String, Column>;

fn asset() -> FactorAsset {
    FactorAsset::from_json("trange.json", ASSET).unwrap()
}

fn allowed_fields() -> BTreeSet<String> {
    FIELDS.map(str::to_owned).into()
}

fn bind() -> FactorExpr {
    asset()
        .bind_with_allowed_fields(&request(), &[], &allowed_fields())
        .unwrap()
        .expr()
        .clone()
}

fn fixture_rows(text: &str) -> impl Iterator<Item = [&str; 5]> {
    text.lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| line.split('\t').collect::<Vec<_>>().try_into().unwrap())
}

fn columns(text: &str) -> Inputs {
    let values: [&str; 3] = text.split(';').collect::<Vec<_>>().try_into().unwrap();
    FIELDS
        .into_iter()
        .zip(values)
        .map(|(field, values)| {
            let column = values
                .split(',')
                .map(|value| (value != "_").then(|| value.parse().unwrap()))
                .collect();
            (field.to_owned(), column)
        })
        .collect()
}

fn event_at(inputs: &Inputs, index: usize) -> BTreeMap<String, Option<Decimal>> {
    inputs
        .iter()
        .map(|(name, values)| (name.clone(), values[index].clone()))
        .collect()
}

fn certify_modes(expr: &FactorExpr, inputs: &Inputs, label: &str) -> Column {
    let vector = expr.evaluate_vector(inputs).unwrap();
    assert_eq!(vector.len(), inputs["close"].len(), "{label}");
    let mut live = expr.event_executor().unwrap();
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

        let bytes = serde_json::to_vec(&live.capture_state().to_record()).unwrap();
        let state = DagState::from_record(&serde_json::from_slice(&bytes).unwrap()).unwrap();
        let mut resumed = expr.event_executor().unwrap();
        resumed.restore_state(state).unwrap();
        assert_eq!(resumed.step_count(), index as u64, "{label} checkpoint");
        for (offset, expected) in vector[index..].iter().enumerate() {
            let position = index + offset;
            assert_eq!(
                &resumed.step(&event_at(inputs, position)).unwrap(),
                expected,
                "{label} restored at {index}, row {position}"
            );
        }
        assert_eq!(
            &live.step(&event_at(inputs, index)).unwrap(),
            expected,
            "{label} event {index}"
        );
    }
    vector
}

fn official_value(token: &str) -> Decimal {
    let (text, raw_bits) = token.split_once('@').unwrap();
    let bits = u64::from_str_radix(raw_bits, 16).unwrap();
    assert_eq!(text.parse::<f64>().unwrap().to_bits(), bits);
    Decimal::try_from(f64::from_bits(bits)).unwrap()
}

fn exact_binary64_inputs(inputs: &Inputs) -> Inputs {
    inputs
        .iter()
        .map(|(name, column)| {
            let decoded = column
                .iter()
                .map(|cell| {
                    let wire: f64 = cell.as_ref().unwrap().to_string().parse().unwrap();
                    let decimal = Decimal::try_from(wire).unwrap();
                    assert_eq!(
                        decimal.to_string().parse::<f64>().unwrap().to_bits(),
                        wire.to_bits()
                    );
                    Some(decimal)
                })
                .collect();
            (name.clone(), decoded)
        })
        .collect()
}

#[test]
fn true_range_matches_talib_rust_reference() {
    let expr = bind();
    assert_eq!(expr.minimum_observations(), 2);
    let mut references = fixture_rows(OUTPUTS);
    let mut counts = (0, 0);
    for [id, function, parameters, start, prices] in fixture_rows(CASES) {
        assert_eq!((function, parameters), ("trange", "-"));
        let [reference_id, lookback, begin, count, values] = references.next().unwrap();
        assert_eq!(reference_id, id);
        let [lookback, begin, count, start] =
            [lookback, begin, count, start].map(|text| text.parse::<usize>().unwrap());
        let inputs = columns(prices);
        let vector = certify_modes(&expr, &inputs, id);
        assert_eq!(lookback, 1, "{id}");
        assert!(vector[0].is_none(), "{id} first observation");
        let first_requested = start.max(lookback);
        assert_eq!(count, vector.len().saturating_sub(first_requested), "{id}");
        counts.0 += 1;
        counts.1 += count;
        if count == 0 {
            assert_eq!((begin, values), (0, "-"), "{id}");
            assert!(vector.iter().all(Option::is_none), "{id}");
            continue;
        }
        assert_eq!(begin, first_requested, "{id}");
        let expected: Vec<_> = values
            .split(',')
            .map(|value| Some(official_value(value).with_scale_round(12, RoundingMode::HalfEven)))
            .collect();
        assert_eq!(expected.len(), count, "{id}");
        let binary_inputs = exact_binary64_inputs(&inputs);
        if id == "decimal_round_trip_range" {
            assert_ne!(binary_inputs, inputs);
            let binary_output = certify_modes(&expr, &binary_inputs, "exact binary64 prices");
            assert_eq!(binary_output[begin..], expected, "{id}");

            let decimal_range: Decimal = "0.02".parse().unwrap();
            // At 10^12 one binary64 ULP is 2^-13. Two input errors together
            // are at most one ULP. The differences are exact in both
            // working arithmetics here. Allow half the q12 quantum per output.
            let limit: Decimal = "0.0001220703135".parse().unwrap();
            assert_eq!(vector[begin..], vec![Some(decimal_range.clone()); count]);
            for reference in expected.iter().flatten() {
                assert!((reference - &decimal_range).abs() <= limit, "{id}");
            }
        } else {
            assert_eq!(binary_inputs, inputs, "{id}");
            assert_eq!(vector[begin..], expected, "{id}");
        }
    }
    assert!(references.next().is_none());
    assert_eq!(counts, (6, 16));
}

#[test]
fn true_range_preserves_the_position_of_missing_inputs() {
    let expr = bind();
    let inputs = columns("10,12,11,11,_,15,15,11,10;8,10,9,9,9,_,13,9,8;9,11,_,10,9,14,14,10,9");
    let expected = [
        None,
        Some(3),
        Some(2),
        None,
        None,
        None,
        Some(2),
        Some(5),
        Some(2),
    ]
    .map(|value| value.map(Decimal::from));
    assert_eq!(
        certify_modes(&expr, &inputs, "missing HLC values"),
        expected
    );
}

#[test]
fn true_range_rejects_missing_columns_and_undeclared_overrides() {
    let expression = bind();
    for field in FIELDS {
        let mut allowed = allowed_fields();
        allowed.remove(field);
        assert!(
            asset()
                .bind_with_allowed_fields(&request(), &[], &allowed)
                .unwrap_err()
                .to_string()
                .contains("FACTOR_EXPR_UNDECLARED_INPUT")
        );
        let mut missing = columns("10,12;8,10;9,11");
        missing.remove(field);
        assert!(
            expression
                .evaluate_vector(&missing)
                .unwrap_err()
                .to_string()
                .contains("FACTOR_EXPR_MISSING_INPUT")
        );
        let mut event = expression.event_executor().unwrap();
        assert!(
            event
                .step(&event_at(&missing, 0))
                .unwrap_err()
                .to_string()
                .contains("FACTOR_EXPR_MISSING_INPUT")
        );
        assert_eq!(event.step_count(), 0);
    }
    let request = request().with_parameters([("period".into(), Integer(1))].into());
    assert!(
        asset()
            .bind_with_allowed_fields(&request, &[], &allowed_fields())
            .unwrap_err()
            .to_string()
            .contains("FACTOR_COMPOSITION_PARAMETER_UNKNOWN")
    );
}
