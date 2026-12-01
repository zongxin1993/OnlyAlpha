use bigdecimal::{BigDecimal as Decimal, RoundingMode, Zero};
use serde_json::{Map, Value, json};

use crate::factor_expr::{BoundFactorAsset, FactorAsset};
use crate::talib_case_support::{Cell, check_modes, inputs, official, row, rows};

const ASSET: &str = include_str!("../../../../examples/tb-lib/indicator/coppock.json");
const CASES: &str = include_str!("../../../../test-data/ta-lib-0.8.3/coppock/cases.tsv");
const OUTPUTS: &str = include_str!("../../../../test-data/ta-lib-0.8.3/coppock/outputs.tsv");

fn bind(raw: [Option<usize>; 3]) -> crate::Result<BoundFactorAsset> {
    let asset = FactorAsset::from_json("coppock.json", ASSET)?;
    let params: Map<String, Value> = ["wma_period", "roc1_period", "roc2_period"]
        .into_iter()
        .zip(raw)
        .filter_map(|(name, p)| Some((name.to_owned(), p?.into())))
        .collect();
    let mut request = json!({"factor_set":"onlyalpha.talib.indicators","factor_set_version":"1","name":"coppock"});
    if !params.is_empty() {
        request["parameters"] = Value::Object(params);
    }
    asset.bind_with_allowed_fields(
        &request.to_string(),
        &[],
        &["close".into()].into_iter().collect(),
    )
}

fn expected(close: &[Cell], [wma, first, second]: [usize; 3]) -> Vec<Cell> {
    let mut run = 0;
    let momentum: Vec<Cell> = close
        .iter()
        .enumerate()
        .map(|(index, price)| {
            run = if price.is_some() { run + 1 } else { 0 };
            if run <= first.max(second) {
                return None;
            }
            let current = price.as_ref().unwrap();
            let roc = |lag: usize| {
                let base = close[index - lag].as_ref().unwrap();
                if base.is_zero() {
                    Decimal::zero()
                } else {
                    (current - base) * 100 / base
                }
            };
            Some(roc(first) + roc(second))
        })
        .collect();
    let d = Decimal::from((wma as u64 * (wma as u64 + 1)) / 2);
    let mut run = 0;
    momentum
        .iter()
        .enumerate()
        .map(|(index, value)| {
            run = if value.is_some() { run + 1 } else { 0 };
            if run < wma {
                return None;
            }
            let sum = momentum[index + 1 - wma..=index]
                .iter()
                .enumerate()
                .map(|(i, value)| value.as_ref().unwrap() * (i as u64 + 1))
                .sum::<Decimal>();
            Some((sum / &d).with_scale_round(12, RoundingMode::HalfEven))
        })
        .collect()
}

fn check_cases(select: impl Fn(&str) -> bool) {
    assert_eq!(rows(CASES).count(), 18);
    assert_eq!(rows(OUTPUTS).count(), 18);
    for (case, output) in rows(CASES).zip(rows(OUTPUTS)) {
        let [id, wma, first, second, start, close]: [&str; 6] =
            case.split('\t').collect::<Vec<_>>().try_into().unwrap();
        let fields: Vec<_> = output.split('\t').collect();
        assert_eq!(id, fields[0]);
        if !select(id) {
            continue;
        }
        let parameters = [wma, first, second].map(|p| p.parse::<usize>().ok());
        let bound = bind(parameters);
        if fields[1] == "BadParam" {
            assert!(bound.is_err(), "{id}");
            continue;
        }
        let bound = bound.unwrap();
        let expr = bound.expr();
        let [wma, first, second] =
            std::array::from_fn(|i| parameters[i].unwrap_or([10, 11, 14][i]));
        let lookback = first.max(second) + wma - 1;
        assert_eq!(fields[1].parse::<usize>().unwrap(), lookback);
        assert_eq!(expr.minimum_observations(), lookback + 1);
        let start: usize = start.parse().unwrap();
        let begin: usize = fields[2].parse().unwrap();
        let count: usize = fields[3].parse().unwrap();
        let input = inputs(&["close"], close, start.saturating_sub(lookback));
        let close = &input["close"];
        assert_eq!(count, close.len().saturating_sub(lookback));
        assert_eq!(begin, if count == 0 { 0 } else { start.max(lookback) });
        let reference = official(fields[4], count);
        if id == "overflow" {
            let error = "FACTOR_EXPR_NUMERIC_FAILURE";
            assert!(reference[0].as_ref().unwrap() > &Decimal::from(10_000_000_000_000_000_i64));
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
            let retry = inputs(&["close"], "1,2", 0);
            assert_eq!(event.step(&row(&retry, 1)).unwrap(), Some(200.into()));
            continue;
        }
        let expected = expected(close, [wma, first, second]);
        let tolerance: Decimal = "1e-12".parse().unwrap();
        for (i, (wire, value)) in reference
            .iter()
            .zip(expected.iter().skip(lookback))
            .enumerate()
        {
            if id == "gap" && i > 0 {
                assert!(wire.is_none(), "{id} at {i}");
                assert_eq!(value.is_some(), i + lookback >= 8);
            } else {
                assert!(
                    (wire.as_ref().unwrap() - value.as_ref().unwrap()).abs() <= tolerance,
                    "{id} at {i}"
                );
            }
        }
        check_modes(expr, id, &input, &expected, lookback);
    }
}

#[test]
fn coppock_matches_the_official_roc_sum_and_linear_weights() {
    check_cases(|id| !id.starts_with("max_") && !id.starts_with("swapped_"));
    let default = bind([None; 3]).unwrap();
    let explicit = bind([Some(10), Some(11), Some(14)]).unwrap();
    assert_eq!(default.expr().fingerprint(), explicit.expr().fingerprint());
}

#[test]
fn coppock_accepts_the_maximum_wma_period() {
    check_cases(|id| id == "max_wma");
}

#[test]
fn coppock_accepts_the_maximum_rate_of_change_period() {
    check_cases(|id| id == "max_roc");
}

#[test]
fn coppock_accepts_a_long_axis_when_the_long_roc_is_passed_first() {
    check_cases(|id| id == "swapped_long_first");
}

#[test]
fn coppock_accepts_a_long_axis_when_the_short_roc_is_passed_first() {
    check_cases(|id| id == "swapped_short_first");
}
