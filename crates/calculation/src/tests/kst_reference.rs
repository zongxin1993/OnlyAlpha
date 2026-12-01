use std::collections::BTreeSet;

use bigdecimal::{BigDecimal as Decimal, RoundingMode, Zero};
use serde_json::{Map, Value, json};

use crate::factor_expr::{BoundFactorGroup, FactorGroup};
use crate::talib_case_support::{Cell, check_modes, inputs, official, row, rows};

const GROUP: &str = include_str!("../../../../examples/tb-lib/indicator/kst.group.json");
const MEMBERS: [(&str, &str); 2] = [
    (
        "kst_value.json",
        include_str!("../../../../examples/tb-lib/indicator/kst_value.json"),
    ),
    (
        "kst_signal.json",
        include_str!("../../../../examples/tb-lib/indicator/kst_signal.json"),
    ),
];
const CASES: &str = include_str!("../../../../test-data/ta-lib-0.8.3/kst/cases.tsv");
const OUTPUTS: &str = include_str!("../../../../test-data/ta-lib-0.8.3/kst/outputs.tsv");
const PARAMS: [&str; 9] = [
    "roc1_period",
    "roc2_period",
    "roc3_period",
    "roc4_period",
    "sma1_period",
    "sma2_period",
    "sma3_period",
    "sma4_period",
    "signal_period",
];
const DEFAULTS: [usize; 9] = [10, 15, 20, 30, 10, 10, 10, 15, 9];

fn bind(parameters: [Option<usize>; 9]) -> crate::Result<BoundFactorGroup> {
    let params: Map<String, Value> = PARAMS
        .into_iter()
        .zip(parameters)
        .filter_map(|(name, v)| Some((name.to_owned(), v?.into())))
        .collect();
    let mut request =
        json!({"factor_set":"onlyalpha.talib.indicators","factor_set_version":"1","group":"kst"});
    if !params.is_empty() {
        request["parameters"] = Value::Object(params);
    }
    let allowed: BTreeSet<_> = ["close".to_owned()].into_iter().collect();
    FactorGroup::from_json("kst.group.json", GROUP, &MEMBERS)?.bind_with_dependencies(
        &request.to_string(),
        &[],
        Some(&allowed),
    )
}

fn mean(values: &[Cell], period: usize) -> Vec<Cell> {
    let period_decimal = Decimal::from(period as u64);
    let mut run = 0;
    values
        .iter()
        .enumerate()
        .map(|(i, value)| {
            run = if value.is_some() { run + 1 } else { 0 };
            if run < period {
                return None;
            }
            Some(
                values[i + 1 - period..=i]
                    .iter()
                    .map(|v| v.as_ref().unwrap())
                    .sum::<Decimal>()
                    / &period_decimal,
            )
        })
        .collect()
}

fn momentum(values: &[Cell], period: usize) -> Vec<Cell> {
    let mut run = 0;
    values
        .iter()
        .enumerate()
        .map(|(i, value)| {
            run = if value.is_some() { run + 1 } else { 0 };
            if run <= period {
                return None;
            }
            let base = values[i - period].as_ref().unwrap();
            Some(if base.is_zero() {
                Decimal::zero()
            } else {
                (value.as_ref().unwrap() - base) * 100 / base
            })
        })
        .collect()
}

fn expected(values: &[Cell], parameters: [usize; 9]) -> [Vec<Cell>; 2] {
    let legs: [Vec<Cell>; 4] =
        std::array::from_fn(|i| mean(&momentum(values, parameters[i]), parameters[i + 4]));
    let main: Vec<Cell> = (0..values.len())
        .map(|i| {
            legs.iter()
                .enumerate()
                .try_fold(Decimal::zero(), |sum, (j, leg)| {
                    Some(sum + leg[i].as_ref()? * (j as u64 + 1))
                })
        })
        .collect();
    let signal = mean(&main, parameters[8]);
    let rounded = |d: &Decimal| d.with_scale_round(12, RoundingMode::HalfEven);
    let main = main
        .iter()
        .zip(&signal)
        .map(|(value, ready)| Some(rounded(value.as_ref().filter(|_| ready.is_some())?)))
        .collect();
    let signal = signal
        .iter()
        .map(|value| value.as_ref().map(rounded))
        .collect();
    [main, signal]
}

fn check_cases(selected: impl Fn(&str) -> bool) {
    assert_eq!(rows(CASES).count(), 28);
    assert_eq!(rows(OUTPUTS).count(), 28);
    for (case, output) in rows(CASES).zip(rows(OUTPUTS)) {
        let [id, parameters, start, values]: [&str; 4] =
            case.split('\t').collect::<Vec<_>>().try_into().unwrap();
        let fields: Vec<_> = output.split('\t').collect();
        assert_eq!(fields[0], id);
        if !selected(id) {
            continue;
        }
        let params: [Option<usize>; 9] = parameters
            .split(',')
            .map(|v| v.parse().ok())
            .collect::<Vec<_>>()
            .try_into()
            .unwrap();
        let group = bind(params);
        if fields[1] == "BadParam" {
            assert_eq!(fields.len(), 2, "{id}");
            assert!(group.is_err(), "{id}");
            continue;
        }
        let group = group.unwrap();
        assert_eq!(fields.len(), 5, "{id}");
        assert_eq!(group.members().len(), MEMBERS.len(), "{id}");
        let columns: [&str; MEMBERS.len()] = fields[4]
            .split(';')
            .collect::<Vec<_>>()
            .try_into()
            .unwrap_or_else(|_| panic!("{id}: expected two official output columns"));
        let params = std::array::from_fn(|i| params[i].unwrap_or(DEFAULTS[i]));
        let lookback = (0..4).map(|i| params[i] + params[i + 4] - 1).max().unwrap() + params[8] - 1;
        let start = start.parse::<usize>().unwrap();
        let input = inputs(&["close"], values, start.saturating_sub(lookback));
        let count = fields[3].parse::<usize>().unwrap();
        assert_eq!(lookback, fields[1].parse::<usize>().unwrap(), "{id}");
        assert_eq!(
            fields[2].parse::<usize>().unwrap(),
            if count == 0 { 0 } else { start.max(lookback) },
            "{id}"
        );
        assert_eq!(count, input["close"].len().saturating_sub(lookback), "{id}");
        let expected = expected(&input["close"], params);
        for (i, ((member, wire), expected)) in group
            .members()
            .iter()
            .zip(columns)
            .zip(expected)
            .enumerate()
        {
            assert_eq!(member.name(), MEMBERS[i].0.trim_end_matches(".json"));
            let expr = member.expr();
            assert_eq!(expr.minimum_observations(), lookback + 1);
            let reference = official(wire, count);
            if id == "overflow" {
                let error = "FACTOR_EXPR_NUMERIC_FAILURE";
                assert!(
                    reference[0].as_ref().unwrap() > &Decimal::from(10_000_000_000_000_000_i64)
                );
                assert_eq!(expr.evaluate_vector(&input).unwrap_err().to_string(), error);
                assert_eq!(
                    expr.evaluate_panel(std::slice::from_ref(&input))
                        .unwrap_err()
                        .to_string(),
                    error
                );
                let mut event = expr.event_executor().unwrap();
                assert_eq!(event.step(&row(&input, 0)).unwrap(), None);
                let saved = event.capture_state().to_record();
                assert_eq!(event.step(&row(&input, 1)).unwrap_err().to_string(), error);
                assert_eq!(event.capture_state().to_record(), saved);
                assert_eq!(
                    event.step(&row(&inputs(&["close"], "1,2", 0), 1)).unwrap(),
                    Some(1000.into())
                );
                continue;
            }
            let tolerance: Decimal = if i == 0 { "5e-12" } else { "2e-10" }.parse().unwrap();
            for (j, (official, actual)) in reference
                .iter()
                .zip(expected.iter().skip(lookback))
                .enumerate()
            {
                if id == "gap" && j != 0 {
                    assert!(official.is_none(), "{id} {i} at {j}");
                } else {
                    assert!(
                        (official.as_ref().unwrap() - actual.as_ref().unwrap()).abs() <= tolerance,
                        "{id} {i} at {j}"
                    );
                }
            }
            check_modes(expr, id, &input, &expected, lookback);
        }
    }
}

#[test]
fn kst_preserves_weighted_roc_legs_and_common_axis() {
    check_cases(|id| !id.starts_with("max_"));
}

#[test]
fn kst_accepts_the_maximum_roc_leg() {
    check_cases(|id| id == "max_roc");
}

#[test]
fn kst_accepts_the_maximum_sma_leg() {
    check_cases(|id| id == "max_sma");
}

#[test]
fn kst_accepts_the_maximum_signal_period() {
    check_cases(|id| id == "max_signal");
}
