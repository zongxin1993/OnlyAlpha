use crate::factor_expr::FactorParameter::{Decimal as ExactDecimal, Integer};
use crate::factor_expr::{FactorBindingRequest, FactorParameter};
use std::collections::BTreeMap;

use bigdecimal::{BigDecimal as Decimal, RoundingMode, ToPrimitive};
use onlyalpha_operators::algebra::{MAX_CELLS, MAX_WINDOW_WORK};
use serde_json::{Value, json};

use crate::factor_expr::{BoundFactorAsset, DagState, FactorAsset, FactorExpr};

const CASES: &str = include_str!("../../../../test-data/ta-lib-0.8.3/sma-oscillators/cases.tsv");
const OUTPUTS: &str =
    include_str!("../../../../test-data/ta-lib-0.8.3/sma-oscillators/outputs.tsv");

type Cell = Option<Decimal>;
type Inputs = BTreeMap<String, Vec<Cell>>;

fn fields(name: &str) -> [&str; 2] {
    if name == "qstick" {
        ["open", "close"]
    } else {
        ["high", "low"]
    }
}

fn rules(name: &str) -> &'static [(&'static str, usize)] {
    match name {
        "ao" => &[("fast_period", 5), ("slow_period", 34)],
        "ac" => &[
            ("fast_period", 5),
            ("slow_period", 34),
            ("signal_period", 5),
        ],
        "qstick" => &[("period", 10)],
        _ => panic!("unknown factor {name}"),
    }
}

fn source(name: &str) -> &'static str {
    match name {
        "ao" => include_str!("../../../../examples/tb-lib/indicator/ao.json"),
        "ac" => include_str!("../../../../examples/tb-lib/indicator/ac.json"),
        "qstick" => include_str!("../../../../examples/tb-lib/indicator/qstick.json"),
        _ => panic!("unknown factor {name}"),
    }
}

fn bind_asset(
    name: &str,
    params: BTreeMap<String, FactorParameter>,
    dependencies: &[(&str, &str)],
    allowed: &[&str],
) -> crate::Result<BoundFactorAsset> {
    let asset = FactorAsset::from_json(&format!("{name}.json"), source(name))?;
    assert!(
        asset
            .description()
            .unwrap()
            .chars()
            .any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c))
    );
    let request = FactorBindingRequest::asset("onlyalpha.talib.indicators", "1", name)
        .with_parameters(params);
    asset.bind_with_allowed_fields(
        &request,
        dependencies,
        &allowed.iter().map(|field| (*field).to_owned()).collect(),
    )
}

fn bind(name: &str, params: BTreeMap<String, FactorParameter>) -> crate::Result<BoundFactorAsset> {
    if name == "ac" {
        bind_asset(name, params, &[("ao.json", source("ao"))], &fields(name))
    } else {
        bind_asset(name, params, &[], &fields(name))
    }
}

fn fixture_rows(text: &str) -> impl Iterator<Item = Vec<&str>> {
    text.lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| line.split('\t').collect())
}

fn parse_inputs(name: &str, text: &str) -> Inputs {
    let columns: [&str; 2] = text.split(';').collect::<Vec<_>>().try_into().unwrap();
    fields(name)
        .into_iter()
        .zip(columns)
        .map(|(field, column)| {
            let values = column
                .split(',')
                .flat_map(|token| {
                    let (value, repeat) = token.split_once('*').unwrap_or((token, "1"));
                    let cell = (value != "NaN").then(|| {
                        let decimal: Decimal = value.parse().unwrap();
                        assert_eq!(
                            decimal,
                            Decimal::try_from(value.parse::<f64>().unwrap()).unwrap()
                        );
                        decimal
                    });
                    std::iter::repeat_n(cell, repeat.parse().unwrap())
                })
                .collect();
            (field.to_owned(), values)
        })
        .collect()
}

fn official_values(text: &str, count: usize) -> Vec<Cell> {
    if count == 0 {
        assert_eq!(text, "-");
        return Vec::new();
    }
    let values: Vec<_> = text
        .split(',')
        .map(|entry| {
            let (text, bits) = entry.split_once('@').unwrap();
            let bits = u64::from_str_radix(bits, 16).unwrap();
            let value = f64::from_bits(bits);
            if text == "NaN" {
                assert_eq!(bits, f64::NAN.to_bits());
                None
            } else {
                assert!(value.is_finite());
                assert_eq!(text.parse::<f64>().unwrap().to_bits(), bits);
                Some(Decimal::try_from(value).unwrap())
            }
        })
        .collect();
    assert_eq!(values.len(), count);
    values
}

fn prefix(inputs: &Inputs, len: usize) -> Inputs {
    inputs
        .iter()
        .map(|(name, values)| (name.clone(), values[..len].to_vec()))
        .collect()
}

fn event_at(inputs: &Inputs, index: usize) -> BTreeMap<String, Cell> {
    inputs
        .iter()
        .map(|(name, values)| (name.clone(), values[index].clone()))
        .collect()
}

fn check_modes(expr: &FactorExpr, inputs: &Inputs, lookback: usize, id: &str) -> Vec<Cell> {
    let vector = expr.evaluate_vector(inputs).unwrap();
    let panel = expr.evaluate_panel(std::slice::from_ref(inputs)).unwrap();
    assert_eq!(panel.as_slice(), std::slice::from_ref(&vector), "{id}");
    let short = vector.len() < 1000;
    let mut live = expr.event_executor().unwrap();
    let mut restored = None;
    for (index, expected) in vector.iter().enumerate() {
        let cut = if short {
            index == 1 || index == vector.len() / 2 || index + 1 == vector.len()
        } else {
            index == lookback
        };
        if cut {
            if short {
                assert_eq!(
                    expr.evaluate_vector(&prefix(inputs, index)).unwrap(),
                    vector[..index],
                    "{id}"
                );
            }
            let bytes = serde_json::to_vec(&live.capture_state().to_record()).unwrap();
            let state = DagState::from_record(&serde_json::from_slice(&bytes).unwrap()).unwrap();
            let mut resumed = expr.event_executor().unwrap();
            resumed.restore_state(state).unwrap();
            assert_eq!(resumed.step_count(), index as u64, "{id}");
            restored = Some(resumed);
        }
        let row = event_at(inputs, index);
        assert_eq!(&live.step(&row).unwrap(), expected, "{id} at {index}");
        if let Some(resumed) = &mut restored {
            assert_eq!(
                &resumed.step(&row).unwrap(),
                expected,
                "{id} restored at {index}"
            );
        }
    }
    vector
}

fn check_overflow(expr: &FactorExpr, inputs: &Inputs, index: usize) {
    let error = "FACTOR_EXPR_NUMERIC_FAILURE";
    assert_eq!(expr.evaluate_vector(inputs).unwrap_err().to_string(), error);
    assert_eq!(
        expr.evaluate_panel(std::slice::from_ref(inputs))
            .unwrap_err()
            .to_string(),
        error
    );
    let mut live = expr.event_executor().unwrap();
    for row in 0..index {
        live.step(&event_at(inputs, row)).unwrap();
    }
    let prior = live.capture_state().to_record();
    let mut resumed = expr.event_executor().unwrap();
    resumed
        .restore_state(DagState::from_record(&prior).unwrap())
        .unwrap();
    for executor in [&mut live, &mut resumed] {
        assert_eq!(
            executor
                .step(&event_at(inputs, index))
                .unwrap_err()
                .to_string(),
            error
        );
        assert_eq!(executor.step_count(), index as u64);
        assert_eq!(executor.capture_state().to_record(), prior);
    }
}

fn rolling_sum(values: &[Option<i64>], period: usize, index: usize) -> Option<i64> {
    let end = index + 1;
    values
        .get(end.checked_sub(period)?..end)?
        .iter()
        .copied()
        .sum()
}

// Short integer inputs allow a separate rational oracle. Its windows are
// scanned directly, and both AO legs use a common integer denominator.
fn literal_formula(name: &str, inputs: &Inputs, periods: &[usize]) -> Vec<Cell> {
    let [left, right] = fields(name);
    let bars: Vec<_> = inputs[left]
        .iter()
        .zip(&inputs[right])
        .map(|(left, right)| {
            let left = left.as_ref()?.to_i64().unwrap();
            let right = right.as_ref()?.to_i64().unwrap();
            Some(if name == "qstick" {
                right - left
            } else {
                left + right
            })
        })
        .collect();
    let (numerators, denominator) = match periods {
        &[period] => (
            (0..bars.len())
                .map(|i| rolling_sum(&bars, period, i))
                .collect(),
            period,
        ),
        &[fast, slow, ..] => {
            let ao: Vec<_> = (0..bars.len())
                .map(|i| {
                    Some(
                        rolling_sum(&bars, fast, i)? * slow as i64
                            - rolling_sum(&bars, slow, i)? * fast as i64,
                    )
                })
                .collect();
            if let Some(&signal) = periods.get(2) {
                let ac = (0..bars.len())
                    .map(|i| Some(ao[i]? * signal as i64 - rolling_sum(&ao, signal, i)?))
                    .collect();
                (ac, 2 * fast * slow * signal)
            } else {
                (ao, 2 * fast * slow)
            }
        }
        _ => unreachable!(),
    };
    // The denominators here are smaller than 2^13, so no rational value
    // lies exactly on a half-q12 boundary.
    assert!(denominator < 8192);
    numerators
        .into_iter()
        .map(|value| {
            value.map(|n| {
                (Decimal::from(n) / Decimal::from(denominator as u64))
                    .with_scale_round(12, RoundingMode::HalfEven)
            })
        })
        .collect()
}

fn check_ac_column_budget(expr: &FactorExpr, inputs: &Inputs, expected: &[Cell], lookback: usize) {
    assert_eq!((inputs["high"].len(), lookback), (200_000, 199_998));
    let actual = check_modes(expr, inputs, lookback, "AC 200000-bar axis");
    assert_eq!(&actual[lookback..], expected);

    let over_budget_len = 300_000;
    let over_budget: Inputs = inputs
        .iter()
        .map(|(field, values)| {
            let mut values = values.clone();
            values.resize(over_budget_len, None);
            (field.clone(), values)
        })
        .collect();
    assert!(expr.vector_work(over_budget_len, 1) < MAX_WINDOW_WORK);
    let error = "FACTOR_EXPR_RESOURCE_BUDGET";
    for result in [
        expr.evaluate_vector(&over_budget).unwrap_err(),
        expr.evaluate_panel(&[over_budget]).unwrap_err(),
    ] {
        assert_eq!(result.to_string(), error);
    }
}

#[test]
fn sma_oscillators_match_official_rust_and_independent_decimal_expectations() {
    let mut outputs = fixture_rows(OUTPUTS);
    let mut counts = (0, 0, 0, 0);
    for case in fixture_rows(CASES) {
        let [id, name, periods, start, prices]: [&str; 5] = case.try_into().unwrap();
        let supplied: Vec<_> = periods
            .split(',')
            .map(|value| (value != "-").then(|| value.parse::<usize>().unwrap()))
            .collect();
        assert_eq!(supplied.len(), rules(name).len());
        let mut overrides = BTreeMap::new();
        let mut effective = Vec::new();
        for (&(key, default), &value) in rules(name).iter().zip(&supplied) {
            if let Some(value) = value {
                overrides.insert(key.to_owned(), Integer(value as u64));
            }
            effective.push(value.unwrap_or(default));
        }
        let bound = bind(name, overrides);
        let reference = outputs.next().unwrap();
        assert_eq!(reference[0], id);
        counts.0 += 1;
        if reference.as_slice() == [id, "BadParam"] {
            let error = if effective.contains(&100_001) {
                "FACTOR_COMPOSITION_PARAMETER_INTEGER"
            } else {
                "FACTOR_COMPOSITION_PARAMETER_BOUNDS"
            };
            assert_eq!(bound.unwrap_err().to_string(), error, "{id}");
            counts.1 += 1;
            continue;
        }
        let [_, lookback, begin, count, raw]: [&str; 5] = reference.try_into().unwrap();
        let [lookback, begin, count, start] =
            [lookback, begin, count, start].map(|value| value.parse::<usize>().unwrap());
        let official = official_values(raw, count);
        let asset = bound.unwrap();
        for (&(key, _), &value) in rules(name).iter().zip(&effective) {
            assert_eq!(asset.record()["parameters"][key], value, "{id}");
        }
        let expr = asset.expr();
        let inputs = parse_inputs(name, prices);
        let len = inputs[fields(name)[0]].len();
        let requested = start.max(lookback);
        assert_eq!(expr.minimum_observations(), lookback + 1, "{id}");
        assert_eq!(count, len.saturating_sub(requested), "{id}");
        assert_eq!(begin, if count == 0 { 0 } else { requested }, "{id}");
        if id.ends_with("_missing") {
            counts.3 += count;
        } else {
            counts.2 += count;
        }
        if id.ends_with("_q12_overflow") {
            let expected = if name == "qstick" {
                10_000_000_000_000_000i64
            } else {
                20_000_000_000_000_000
            };
            assert_eq!(official, [Some(expected.into())]);
            check_overflow(expr, &inputs, begin);
            continue;
        }
        if id == "ac_maximum_over_budget" {
            assert_eq!(
                official,
                [
                    Some((-9_999_700_002i64).into()),
                    Some((-9_999_600_004i64).into())
                ]
            );
            check_ac_column_budget(expr, &inputs, &official, lookback);
            continue;
        }
        let actual = check_modes(expr, &inputs, lookback, id);
        assert_eq!(actual.len(), len, "{id}");
        assert!(
            actual[..lookback.min(len)].iter().all(Option::is_none),
            "{id}"
        );
        if len > lookback && !id.ends_with("_missing") {
            assert!(actual[lookback].is_some(), "{id}");
        }
        if id.ends_with("_binary64_cancellation") {
            assert!(
                raw.split(',')
                    .all(|value| value.ends_with("@0000000000000000"))
            );
            let (text, divisor) = if name == "ac" {
                ("0.166666666666", 6)
            } else {
                ("0.333333333333", 3)
            };
            let expected: Decimal = text.parse().unwrap();
            if name == "ao" {
                assert_eq!(actual[2], Some(0.into()));
            }
            assert_eq!(actual.last().unwrap(), &Some(expected.clone()), "{id}");
            assert!(expected * Decimal::from(divisor) <= Decimal::from(1));
        } else if id.starts_with("ac_unquantized") || id.contains("_maximum") {
            let exact: &[i64] = match id {
                "ao_maximum" => &[99_998, 299_994],
                "ao_maximum_inverted" => &[-99_998, -299_994],
                "ac_maximum" => &[9_999_700_002],
                "qstick_maximum" => &[2, 6],
                "ac_unquantized_import" => &[5_000_000_000_000_000],
                _ => unreachable!(),
            };
            assert_eq!(
                official,
                exact.iter().map(|&n| Some(n.into())).collect::<Vec<_>>(),
                "{id}"
            );
            assert_eq!(actual[begin..], official, "{id}");
            if id == "ac_unquantized_import" {
                let ao = bind(
                    "ao",
                    [
                        ("fast_period".into(), Integer(2)),
                        ("slow_period".into(), Integer(3)),
                    ]
                    .into(),
                )
                .unwrap();
                check_overflow(ao.expr(), &inputs, begin);
            }
            if id.contains("_maximum") {
                assert_eq!(len, if name == "ac" { 199_999 } else { 100_001 });
                assert_eq!(begin, if name == "ac" { 199_998 } else { 99_999 });
                assert!(expr.resource_budget().max_state_cells < MAX_CELLS);
                assert!(expr.vector_work(len, 1) < MAX_WINDOW_WORK);
            }
        } else {
            assert_eq!(actual, literal_formula(name, &inputs, &effective), "{id}");
            let tolerance: Decimal = if name == "ac" { "2e-12" } else { "6e-13" }
                .parse()
                .unwrap();
            let gap = id.ends_with("_missing");
            for (position, value) in official.iter().enumerate() {
                let index = begin + position;
                if gap && index >= 4 {
                    assert!(value.is_none(), "{id} at {index}");
                } else {
                    let difference =
                        (actual[index].as_ref().unwrap() - value.as_ref().unwrap()).abs();
                    assert!(difference <= tolerance, "{id} at {index}: {difference}");
                }
            }
            if gap {
                let (restart, value) = match name {
                    "ao" => (8, "-0.25"),
                    "ac" => (9, "0.375"),
                    "qstick" => (7, "-4.333333333333"),
                    _ => unreachable!(),
                };
                assert!(actual[4..restart].iter().all(Option::is_none));
                assert_eq!(actual[restart], Some(value.parse().unwrap()));
                let repeated: Inputs = inputs
                    .iter()
                    .map(|(name, values)| {
                        (
                            name.clone(),
                            values.iter().cycle().take(2 * len).cloned().collect(),
                        )
                    })
                    .collect();
                assert_eq!(
                    check_modes(expr, &repeated, lookback, id),
                    literal_formula(name, &repeated, &effective)
                );
            }
        }
    }
    assert!(outputs.next().is_none());
    assert_eq!(counts, (38, 7, 149, 27));
}

#[test]
fn ac_freezes_parameters_and_import_and_rejects_invalid_bindings() {
    let raw = source("ao");
    let imports = [("ao.json", raw)];
    let allowed = fields("ac");
    let defaults = bind("ac", BTreeMap::new()).unwrap();
    let explicit = bind(
        "ac",
        [
            ("fast_period".into(), Integer(5)),
            ("slow_period".into(), Integer(34)),
            ("signal_period".into(), Integer(5)),
        ]
        .into(),
    )
    .unwrap();
    assert_eq!(defaults.fingerprint(), explicit.fingerprint());
    let changed = bind("ac", [("fast_period".into(), Integer(3))].into()).unwrap();
    assert_ne!(defaults.fingerprint(), changed.fingerprint());
    let prior = defaults.expr().event_executor().unwrap().capture_state();
    assert!(
        changed
            .expr()
            .event_executor()
            .unwrap()
            .restore_state(prior)
            .is_err()
    );
    let mut dependency: Value = serde_json::from_str(raw).unwrap();
    dependency["expression"] = json!("$high - $low");
    let changed = bind_asset(
        "ac",
        BTreeMap::new(),
        &[("ao.json", &dependency.to_string())],
        &allowed,
    )
    .unwrap();
    assert_ne!(
        defaults.record()["imports"]["ao"],
        changed.record()["imports"]["ao"]
    );
    assert_ne!(defaults.fingerprint(), changed.fingerprint());
    assert!(bind_asset("ac", BTreeMap::new(), &[], &allowed).is_err());
    assert!(bind_asset("ac", BTreeMap::new(), &[imports[0], imports[0]], &allowed).is_err());
    for (name, key) in [
        ("ao", "slow_period"),
        ("ac", "signal_period"),
        ("qstick", "period"),
    ] {
        assert_eq!(
            bind(
                name,
                [(key.into(), ExactDecimal("2.5".parse().unwrap()))].into()
            )
            .unwrap_err()
            .to_string(),
            "FACTOR_COMPOSITION_PARAMETER_TYPE"
        );
        let deps = if name == "ac" { &imports[..] } else { &[] };
        for field in fields(name) {
            assert!(bind_asset(name, BTreeMap::new(), deps, &[field]).is_err());
        }
    }
}
