use std::collections::{BTreeMap, BTreeSet};

use bigdecimal::{BigDecimal as Decimal, RoundingMode};

use crate::factor_expr::{DagState, FactorAsset, FactorExpr};

const ASSET: &str = include_str!("../../../../examples/tb-lib/indicator/ad.json");
const CASES: &str = include_str!("../../../../test-data/ta-lib-0.8.3/ad/cases.tsv");
const OUTPUTS: &str = include_str!("../../../../test-data/ta-lib-0.8.3/ad/outputs.tsv");
const FIELDS: [&str; 4] = ["high", "low", "close", "volume"];

type Cell = Option<Decimal>;
type Inputs = BTreeMap<String, Vec<Cell>>;

fn expression() -> FactorExpr {
    let asset = FactorAsset::from_json("ad.json", ASSET).unwrap();
    let description = asset.description().unwrap();
    assert!(description.contains("累积／派发线"));
    let request =
        r#"{"factor_set":"onlyalpha.talib.indicators","factor_set_version":"1","name":"ad"}"#;
    let fields = FIELDS.map(str::to_owned);
    assert!(
        asset
            .bind_with_allowed_fields(
                request,
                &[],
                &BTreeSet::from(["high".into(), "low".into(), "close".into()]),
            )
            .is_err()
    );
    asset
        .bind_with_allowed_fields(request, &[], &BTreeSet::from(fields))
        .unwrap()
        .expr()
        .clone()
}

fn rows(text: &str) -> impl Iterator<Item = &str> {
    text.lines().filter(|line| !line.starts_with('#'))
}

fn inputs(data: &str, start: usize) -> Inputs {
    FIELDS
        .into_iter()
        .zip(data.split(';'))
        .map(|(field, column)| {
            let values = column
                .split(',')
                .skip(start)
                .map(|token| {
                    (token != "NaN").then(|| {
                        let decimal: Decimal = token.parse().unwrap();
                        assert_eq!(
                            decimal,
                            Decimal::try_from(token.parse::<f64>().unwrap()).unwrap()
                        );
                        decimal
                    })
                })
                .collect();
            (field.to_owned(), values)
        })
        .collect()
}

fn decimal_expected(inputs: &Inputs) -> Vec<Cell> {
    let mut total = Decimal::from(0);
    (0..inputs["high"].len())
        .map(|i| {
            let high = inputs["high"][i].as_ref()?;
            let low = inputs["low"][i].as_ref()?;
            if high > low {
                let close = inputs["close"][i].as_ref()?;
                let volume = inputs["volume"][i].as_ref()?;
                total += ((close * 2 - high - low) * volume) / (high - low);
            }
            Some(total.with_scale_round(12, RoundingMode::HalfEven))
        })
        .collect()
}

fn official(data: &str, count: usize) -> Vec<Cell> {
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
            Some(
                Decimal::try_from(value)
                    .unwrap()
                    .with_scale_round(12, RoundingMode::HalfEven),
            )
        })
        .collect();
    assert_eq!(values.len(), count);
    values
}

fn row(inputs: &Inputs, i: usize) -> BTreeMap<String, Cell> {
    inputs
        .iter()
        .map(|(field, column)| (field.clone(), column[i].clone()))
        .collect()
}

fn check_modes(expr: &FactorExpr, id: &str, inputs: &Inputs, expected: &[Cell]) {
    assert_eq!(expr.evaluate_vector(inputs).unwrap(), expected, "{id}");
    assert_eq!(
        expr.evaluate_panel(std::slice::from_ref(inputs)).unwrap(),
        vec![expected.to_vec()],
        "{id} panel"
    );
    let mut live = expr.event_executor().unwrap();
    let mut restored = Vec::new();
    for (i, value) in expected.iter().enumerate() {
        if i != 0 {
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

#[test]
fn cumulative_sum_keeps_sub_q12_state_when_used_in_a_composed_formula() {
    let source = r#"{
        "factor_set": "test.factors",
        "factor_set_version": "1",
        "name": "scaled_sum",
        "description": "累计极小成交量后按固定比例放大，用于校验组合状态精度。",
        "precision": "q28",
        "expression": "Scale(CumSum($volume), 1e97)"
    }"#;
    let asset = FactorAsset::from_json("scaled_sum.json", source).unwrap();
    let request = r#"{"factor_set":"test.factors","factor_set_version":"1","name":"scaled_sum"}"#;
    let bound = asset
        .bind_with_allowed_fields(request, &[], &BTreeSet::from(["volume".into()]))
        .unwrap();
    let tiny = Some("1e-97".parse().unwrap());
    let inputs = BTreeMap::from([("volume".into(), vec![tiny.clone(), None, tiny])]);
    check_modes(
        bound.expr(),
        "scaled cumulative sum",
        &inputs,
        &[Some(1.into()), None, Some(2.into())],
    );
}

#[test]
fn ad_matches_official_and_decimal_across_modes() {
    let expr = expression();
    assert_eq!(expr.minimum_observations(), 1);
    let cases: Vec<_> = rows(CASES).collect();
    let outputs: Vec<_> = rows(OUTPUTS).collect();
    assert_eq!(cases.len(), 12);
    assert_eq!(outputs.len(), cases.len());
    for (case, output) in cases.into_iter().zip(outputs) {
        let [id, start, input_data] = case.split('\t').collect::<Vec<_>>().try_into().unwrap();
        let [output_id, lookback, begin, count, values] =
            output.split('\t').collect::<Vec<_>>().try_into().unwrap();
        assert_eq!(output_id, id);
        assert_eq!(lookback, "0");
        assert_eq!(begin, start);
        let input = inputs(input_data, start.parse().unwrap());
        let count: usize = count.parse().unwrap();
        assert_eq!(input["high"].len(), count);
        let official = official(values, count);
        let expected = decimal_expected(&input);
        match id {
            "ad_missing_value" => {
                assert_eq!(
                    official,
                    [Some(5.into()), None, None, None, None, None, None]
                );
                assert_eq!(
                    expected,
                    [
                        Some(5.into()),
                        None,
                        Some((-6).into()),
                        Some((-6).into()),
                        None,
                        Some((-8).into()),
                        Some(2.into())
                    ]
                );
            }
            "ad_missing_range" => {
                assert_eq!(official, [5, 5, 5, 5, 12].map(|value| Some(value.into())));
                assert_eq!(
                    expected,
                    [Some(5.into()), None, None, Some(5.into()), Some(12.into())]
                );
            }
            _ => assert_eq!(official, expected, "{id}"),
        }
        if id == "ad_public_overflow" {
            for error in [
                expr.evaluate_vector(&input).unwrap_err(),
                expr.evaluate_panel(std::slice::from_ref(&input))
                    .unwrap_err(),
            ] {
                assert_eq!(error.to_string(), "FACTOR_EXPR_NUMERIC_FAILURE");
            }
            let mut live = expr.event_executor().unwrap();
            assert_eq!(live.step(&row(&input, 0)).unwrap(), expected[0]);
            let snapshot = live.capture_state().to_record();
            assert_eq!(
                live.step(&row(&input, 1)).unwrap_err().to_string(),
                "FACTOR_EXPR_NUMERIC_FAILURE"
            );
            assert_eq!(live.step_count(), 1);
            assert_eq!(live.capture_state().to_record(), snapshot);
            assert_eq!(
                live.step(&row(&input, 2)).unwrap(),
                Some(2_000_000_000_000_000_i64.into())
            );
        } else {
            check_modes(&expr, id, &input, &expected);
        }
    }
}
