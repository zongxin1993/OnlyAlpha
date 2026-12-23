use crate::factor_expr::FactorParameter::{Decimal as ExactDecimal, Integer};
use crate::factor_expr::{FactorBindingRequest, FactorParameter};
use std::collections::{BTreeMap, BTreeSet};

use bigdecimal::BigDecimal as Decimal;
use onlyalpha_operators::algebra::{MAX_CELLS, MAX_WINDOW_WORK};

use crate::factor_expr::{DagState, FactorAsset, FactorExpr, FactorGroup};
use crate::talib_case_support::check_member_descriptions;

const MIDPOINT: &str = include_str!("../../../../examples/tb-lib/indicator/midpoint.json");
const MIDPRICE: &str = include_str!("../../../../examples/tb-lib/indicator/midprice.json");
const DONCHIAN: &str = include_str!("../../../../examples/tb-lib/indicator/donchian.group.json");
const MEMBERS: [(&str, &str); 3] = [
    (
        "donchian_upper.json",
        include_str!("../../../../examples/tb-lib/indicator/donchian_upper.json"),
    ),
    (
        "donchian_middle.json",
        include_str!("../../../../examples/tb-lib/indicator/donchian_middle.json"),
    ),
    (
        "donchian_lower.json",
        include_str!("../../../../examples/tb-lib/indicator/donchian_lower.json"),
    ),
];
const CASES: &str =
    include_str!("../../../../test-data/ta-lib-0.8.3/rolling-price-range/cases.tsv");
const OUTPUTS: &str =
    include_str!("../../../../test-data/ta-lib-0.8.3/rolling-price-range/outputs.tsv");

type Cell = Option<Decimal>;
type Inputs = BTreeMap<String, Vec<Cell>>;

fn fields(function: &str) -> &[&str] {
    match function {
        "midpoint" => &["close"],
        "midprice" | "donchian" => &["high", "low"],
        _ => panic!("unknown function {function}"),
    }
}

fn request(function: &str, period: Option<FactorParameter>) -> FactorBindingRequest<'_> {
    let mut request = if function == "donchian" {
        FactorBindingRequest::group("onlyalpha.talib.indicators", "1", function)
    } else {
        FactorBindingRequest::asset("onlyalpha.talib.indicators", "1", function)
    };
    if let Some(period) = period {
        request.parameters.insert("period".into(), period);
    }
    request
}

fn bind(
    function: &str,
    period: Option<FactorParameter>,
    fields: &[&str],
) -> crate::Result<(u64, Vec<FactorExpr>)> {
    let allowed = fields.iter().map(|name| (*name).to_owned()).collect();
    let request = request(function, period);
    if function == "donchian" {
        let group = FactorGroup::from_json("donchian.group.json", DONCHIAN, &MEMBERS)?
            .bind_with_allowed_fields(&request, &allowed)?;
        check_member_descriptions(&group, &MEMBERS);
        let names: Vec<_> = group.members().iter().map(|member| member.name()).collect();
        assert_eq!(
            names,
            ["donchian_upper", "donchian_middle", "donchian_lower"]
        );
        let factors = group
            .members()
            .iter()
            .map(|member| member.expr().clone())
            .collect();
        Ok((group.parameters()["period"], factors))
    } else {
        let source = if function == "midpoint" {
            MIDPOINT
        } else {
            MIDPRICE
        };
        let asset = FactorAsset::from_json(&format!("{function}.json"), source)?
            .bind_with_allowed_fields(&request, &[], &allowed)?;
        Ok((
            asset.record()["parameters"]["period"].as_u64().unwrap(),
            vec![asset.expr().clone()],
        ))
    }
}

fn fixture_rows(text: &str) -> impl Iterator<Item = Vec<&str>> {
    text.lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| line.split('\t').collect())
}

fn cells(text: &str) -> Vec<Cell> {
    text.split(',')
        .map(|value| (value != "_").then(|| value.parse().unwrap()))
        .collect()
}

fn inputs(function: &str, text: &str, check_input_representation: bool) -> Inputs {
    let columns: Vec<_> = text.split(';').collect();
    assert_eq!(columns.len(), fields(function).len());
    fields(function)
        .iter()
        .zip(columns)
        .map(|(&field, column)| {
            let values = column
                .split(',')
                .flat_map(|value| {
                    let (value, repeat) = value.split_once('*').unwrap_or((value, "1"));
                    let cell = (value != "NaN").then(|| {
                        let value_decimal = value.parse::<Decimal>().unwrap();
                        if check_input_representation {
                            assert_eq!(
                                value_decimal,
                                Decimal::try_from(value.parse::<f64>().unwrap()).unwrap()
                            );
                        }
                        value_decimal
                    });
                    std::iter::repeat_n(cell, repeat.parse().unwrap())
                })
                .collect();
            (field.to_owned(), values)
        })
        .collect()
}

fn event_at(inputs: &Inputs, index: usize) -> BTreeMap<String, Cell> {
    inputs
        .iter()
        .map(|(name, values)| (name.clone(), values[index].clone()))
        .collect()
}

fn check_modes(expr: &FactorExpr, inputs: &Inputs, lookback: usize, label: &str) -> Vec<Cell> {
    let vector = expr.evaluate_vector(inputs).unwrap();
    let panel = expr.evaluate_panel(std::slice::from_ref(inputs)).unwrap();
    assert_eq!(panel.as_slice(), std::slice::from_ref(&vector), "{label}");
    let mut live = expr.event_executor().unwrap();
    let mut restored = None;
    let cuts = if vector.len() > 1000 {
        BTreeSet::from([lookback])
    } else {
        BTreeSet::from([1, vector.len() / 2, vector.len().saturating_sub(1)])
    };
    for (index, expected) in vector.iter().enumerate() {
        if cuts.contains(&index) {
            if vector.len() <= 1000 {
                let prefix = inputs
                    .iter()
                    .map(|(field, values)| (field.clone(), values[..index].to_vec()))
                    .collect();
                assert_eq!(
                    expr.evaluate_vector(&prefix).unwrap(),
                    vector[..index],
                    "{label}"
                );
            }
            let bytes = serde_json::to_vec(&live.capture_state().to_record()).unwrap();
            let state = DagState::from_record(&serde_json::from_slice(&bytes).unwrap()).unwrap();
            let mut resumed = expr.event_executor().unwrap();
            resumed.restore_state(state).unwrap();
            assert_eq!(resumed.step_count(), index as u64, "{label}");
            restored = Some(resumed);
        }
        let event = event_at(inputs, index);
        assert_eq!(&live.step(&event).unwrap(), expected, "{label} row {index}");
        if let Some(resumed) = &mut restored {
            assert_eq!(
                &resumed.step(&event).unwrap(),
                expected,
                "{label} restored row {index}"
            );
        }
    }
    vector
}

fn official_values(text: &str, count: usize) -> Vec<Cell> {
    if count == 0 {
        assert_eq!(text, "-");
        return Vec::new();
    }
    let values: Vec<_> = text
        .split(',')
        .map(|value| {
            let (text, bits) = value.split_once('@').unwrap();
            let bits = u64::from_str_radix(bits, 16).unwrap();
            let value = f64::from_bits(bits);
            if text == "NaN" {
                assert_eq!(bits, f64::NAN.to_bits());
                return None;
            }
            assert!(value.is_finite());
            assert_eq!(text.parse::<f64>().unwrap().to_bits(), bits);
            Some(Decimal::try_from(value).unwrap())
        })
        .collect();
    assert_eq!(values.len(), count);
    values
}

fn check_overflow(expr: &FactorExpr, inputs: &Inputs) {
    let error = "FACTOR_EXPR_NUMERIC_FAILURE";
    assert_eq!(expr.evaluate_vector(inputs).unwrap_err().to_string(), error);
    assert_eq!(
        expr.evaluate_panel(std::slice::from_ref(inputs))
            .unwrap_err()
            .to_string(),
        error
    );
    let mut event = expr.event_executor().unwrap();
    assert_eq!(event.step(&event_at(inputs, 0)).unwrap(), None);
    let prior = event.capture_state().to_record();
    let mut restored = expr.event_executor().unwrap();
    restored
        .restore_state(DagState::from_record(&prior).unwrap())
        .unwrap();
    for executor in [&mut event, &mut restored] {
        assert_eq!(
            executor.step(&event_at(inputs, 1)).unwrap_err().to_string(),
            error
        );
        assert_eq!(executor.step_count(), 1);
        assert_eq!(executor.capture_state().to_record(), prior);
    }
}

#[test]
fn price_ranges_match_official_rust_outputs_and_keep_decimal_boundaries() {
    let mut reference = fixture_rows(OUTPUTS);
    let mut counts = (0, 0, 0, 0);
    for case in fixture_rows(CASES) {
        let [id, function, period, start, prices] = <[&str; 5]>::try_from(case).unwrap();
        let period = (period != "-").then(|| period.parse::<u64>().unwrap());
        let start = start.parse::<usize>().unwrap();
        let result = bind(
            function,
            period.map(|period| Integer(period as u64)),
            fields(function),
        );
        let expected = reference.next().unwrap();
        assert_eq!(expected[0], id);
        counts.0 += 1;
        if expected.as_slice() == [id, "BadParam"] {
            let error = match period {
                Some(1) => "FACTOR_COMPOSITION_PARAMETER_BOUNDS",
                Some(100_001) => "FACTOR_COMPOSITION_PARAMETER_INTEGER",
                _ => panic!("unexpected rejected period in {id}"),
            };
            assert_eq!(result.unwrap_err().to_string(), error, "{id}");
            counts.1 += 1;
            continue;
        }
        let [_, lookback, begin, count, outputs] = <[&str; 5]>::try_from(expected).unwrap();
        let [lookback, begin, count] =
            [lookback, begin, count].map(|value| value.parse::<usize>().unwrap());
        let (effective_period, factors) = result.unwrap();
        assert_eq!(
            effective_period,
            period.unwrap_or(if function == "donchian" { 20 } else { 14 })
        );
        assert_eq!(lookback as u64 + 1, effective_period);
        let inputs = inputs(function, prices, true);
        let len = inputs[fields(function)[0]].len();
        let requested_begin = start.max(lookback);
        assert_eq!(count, len.saturating_sub(requested_begin));
        assert_eq!(begin, if count == 0 { 0 } else { requested_begin });
        let output_columns: Vec<_> = outputs.split(';').collect();
        assert_eq!(output_columns.len(), factors.len());
        for (column, (expr, text)) in factors.iter().zip(output_columns).enumerate() {
            assert_eq!(expr.minimum_observations(), lookback + 1);
            let official = official_values(text, count);
            let middle = function != "donchian" || column == 1;
            if id.ends_with("_missing_probe") {
                counts.3 += count;
                let (official_axis, local_axis) = match (function, column) {
                    ("midpoint", _) => ("_,_,_,7,5", "_,_,_,_,_,7,5"),
                    ("midprice", _) => ("_,_,_,5.5,3.5", "_,_,_,_,_,_,_"),
                    ("donchian", 0) => ("8,9,9,9,6", "_,_,_,_,_,9,6"),
                    ("donchian", 1) => ("4.5,5,5,5.5,3.5", "_,_,_,_,_,_,_"),
                    ("donchian", 2) => ("1,1,1,2,1", "_,_,1,1,_,_,_"),
                    _ => unreachable!(),
                };
                assert_eq!(official, cells(official_axis), "{id} column {column}");
                assert_eq!(
                    check_modes(expr, &inputs, lookback, id),
                    cells(local_axis),
                    "{id} column {column}"
                );
                continue;
            }
            counts.2 += count;
            let crosses_limit = id.ends_with("_binary64_crosses_q12_limit");
            if id.ends_with("_q12_overflow")
                || (crosses_limit && function == "donchian" && column == 0)
            {
                assert_eq!(official, cells("10000000000000000"), "{id}");
                check_overflow(expr, &inputs);
                continue;
            }
            let actual = check_modes(expr, &inputs, lookback, id);
            assert_eq!(actual.len(), len);
            assert!(
                actual[..lookback.min(len)].iter().all(Option::is_none),
                "{id}"
            );
            if middle && (id.ends_with("_binary64_rounding") || crosses_limit) {
                let (upstream, exact, bound) = if crosses_limit {
                    ("10000000000000000", "9999999999999999.000000000000", "1")
                } else {
                    ("4503599627370496", "4503599627370496.500000000000", "0.5")
                };
                assert_eq!(official, cells(upstream), "{id}");
                assert_eq!(actual[begin..], cells(exact), "{id}");
                let difference =
                    (official[0].as_ref().unwrap() - actual[begin].as_ref().unwrap()).abs();
                assert!(difference <= bound.parse::<Decimal>().unwrap(), "{id}");
            } else if count > 0 {
                assert_eq!(actual[begin..], official, "{id} column {column}");
            }
            if id.ends_with("_maximum_period") {
                assert_eq!(len, 100_002);
                assert_eq!(begin, 99_999);
                let tail = match (function, column) {
                    ("midpoint", _) => "4,5,5",
                    ("midprice", _) | ("donchian", 1) => "2,5,3.5",
                    ("donchian", 0) => "9,9,9",
                    ("donchian", 2) => "-5,1,-2",
                    _ => unreachable!(),
                };
                assert_eq!(actual[begin..], cells(tail), "{id}");
            }
        }
    }
    assert!(reference.next().is_none());
    assert_eq!(counts, (33, 6, 102, 25));
}

#[test]
fn price_range_formula_uses_extrema_before_q12_quantization() {
    for (function, prices) in [
        ("midpoint", "1.00000000000050,1.00000000000052"),
        ("midprice", "1.00000000000052*2;1.00000000000050*2"),
        ("donchian", "1.00000000000052*2;1.00000000000050*2"),
    ] {
        let (_, factors) = bind(function, Some(Integer(2)), fields(function)).unwrap();
        let middle = &factors[usize::from(function == "donchian")];
        assert_eq!(
            check_modes(middle, &inputs(function, prices, false), 1, function),
            cells("_,1.000000000001")
        );
    }
}

#[test]
fn price_range_bindings_enforce_parameters_fields_and_checkpoint_identity() {
    for (function, default) in [("midpoint", 14), ("midprice", 14), ("donchian", 20)] {
        let (_, implicit) = bind(function, None, fields(function)).unwrap();
        let (_, explicit) =
            bind(function, Some(Integer(default as u64)), fields(function)).unwrap();
        let (_, changed) = bind(function, Some(Integer(3)), fields(function)).unwrap();
        for ((implicit, explicit), changed) in implicit.iter().zip(&explicit).zip(&changed) {
            assert_eq!(implicit.fingerprint(), explicit.fingerprint());
            assert_ne!(implicit.fingerprint(), changed.fingerprint());
            let wrong_state = implicit.event_executor().unwrap().capture_state();
            let mut event = changed.event_executor().unwrap();
            assert!(event.restore_state(wrong_state).is_err());
        }
        assert_eq!(
            bind(
                function,
                Some(ExactDecimal("2.5".parse().unwrap())),
                fields(function)
            )
            .unwrap_err()
            .to_string(),
            "FACTOR_COMPOSITION_PARAMETER_TYPE",
        );
        assert!(bind(function, None, &[]).is_err());
        if function != "midpoint" {
            assert!(bind(function, None, &["high"]).is_err());
            assert!(bind(function, None, &["low"]).is_err());
        }
    }
}

#[test]
fn extrema_restore_rejects_a_foreign_position_before_loading_window_values() {
    let (_, members) = bind("donchian", Some(Integer(2)), &["high", "low"]).unwrap();
    let upper = &members[0];
    let mut event = upper.event_executor().unwrap();
    let mut panel = upper.panel_event_executor(1).unwrap();
    let row = BTreeMap::from([("high".to_owned(), Some(4.into()))]);
    assert_eq!(event.step(&row).unwrap(), None);
    assert_eq!(panel.step(&[row]).unwrap(), [None]);

    let prior = event.capture_state();
    let mut misplaced = prior.clone();
    misplaced.step_count += 1;
    misplaced.operator_states[0][0][2] = Some("1e-6000".parse().unwrap());
    assert_eq!(
        event.restore_state(misplaced).unwrap_err().to_string(),
        "FACTOR_EXPR_STATE_INCONSISTENT"
    );
    assert_eq!(event.capture_state(), prior);

    let prior = panel.capture_state();
    let mut misplaced = prior.clone();
    misplaced.step_count += 1;
    misplaced.instrument_states[0][0][0][2] = Some("1e-6000".parse().unwrap());
    assert_eq!(
        panel.restore_state(misplaced).unwrap_err().to_string(),
        "FACTOR_EXPR_STATE_INCONSISTENT"
    );
    assert_eq!(panel.capture_state(), prior);
}

#[test]
fn price_range_budget_counts_each_window_and_rejects_over_limit() {
    let (_, factors) = bind("midprice", Some(Integer(100_000)), &["high", "low"]).unwrap();
    let expr = &factors[0];
    assert!(expr.resource_budget().max_state_cells >= 600_000);
    assert!(expr.resource_budget().max_state_cells < MAX_CELLS);
    assert!(expr.vector_work(100_002, 1) < MAX_WINDOW_WORK);

    let values = vec![None; MAX_CELLS / 2 + 1];
    let inputs = BTreeMap::from([
        ("high".to_owned(), values.clone()),
        ("low".to_owned(), values),
    ]);
    assert_eq!(
        expr.evaluate_vector(&inputs).unwrap_err().to_string(),
        "FACTOR_EXPR_RESOURCE_BUDGET"
    );
    assert_eq!(
        expr.evaluate_panel(&[inputs]).unwrap_err().to_string(),
        "FACTOR_EXPR_RESOURCE_BUDGET"
    );
}
