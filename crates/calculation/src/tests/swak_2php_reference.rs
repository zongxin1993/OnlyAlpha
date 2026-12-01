use std::{collections::BTreeMap, collections::BTreeSet};

use bigdecimal::{BigDecimal as Decimal, Zero};
use serde_json::json;

use crate::factor_expr::FactorAsset;
use crate::talib_case_support::{Cell, check_modes, inputs, official, row, rows};

const ASSET: &str = include_str!("../../../../examples/tb-lib/indicator/swak_2php.json");
const CASES: &str = include_str!("../../../../test-data/ta-lib-0.8.3/swak-2php/cases.tsv");
const OUTPUTS: &str = include_str!("../../../../test-data/ta-lib-0.8.3/swak-2php/outputs.tsv");
const EXPECTED: &str = include_str!("../../../../test-data/ta-lib-0.8.3/swak-2php/expected.tsv");

#[test]
fn swak_2php_matches_the_double_pole_high_pass() {
    let asset = FactorAsset::from_json("swak_2php.json", ASSET).unwrap();
    let allowed: BTreeSet<_> = ["close".to_owned()].into_iter().collect();
    let expectations: BTreeMap<_, _> = rows(EXPECTED)
        .map(|line| line.split_once('\t').unwrap())
        .collect();
    assert_eq!(expectations.len(), 7);
    assert_eq!(rows(CASES).count(), 10);
    assert_eq!(rows(OUTPUTS).count(), 10);
    for (case, output) in rows(CASES).zip(rows(OUTPUTS)) {
        let [id, "2php", period, start, prices]: [&str; 5] =
            case.split('\t').collect::<Vec<_>>().try_into().unwrap()
        else {
            panic!("expected two-pole high-pass case");
        };
        let fields: Vec<_> = output.split('\t').collect();
        assert_eq!(fields[0], id);
        let mut request = json!({"factor_set":"onlyalpha.talib.indicators","factor_set_version":"1","name":"swak_2php"});
        if period != "-" {
            request["parameters"] = json!({"period":period.parse::<u64>().unwrap()});
        }
        let bound = asset.bind_with_allowed_fields(&request.to_string(), &[], &allowed);
        if fields[1] == "BadParam" {
            assert_eq!(fields.len(), 2);
            assert!(bound.is_err(), "{id}");
            continue;
        }
        let [_, lookback, begin, count, wire]: [&str; 5] = fields.try_into().unwrap();
        assert_eq!(lookback, "0", "{id}");
        let bound = bound.unwrap();
        let expr = bound.expr();
        assert_eq!(expr.minimum_observations(), 1, "{id}");
        let start = start.parse::<usize>().unwrap();
        assert_eq!(begin.parse::<usize>().unwrap(), start, "{id}");
        let long = prices == "wave";
        let values = if long {
            (0..1024)
                .map(|i| (i % 23 + 1).to_string())
                .collect::<Vec<_>>()
                .join(",")
        } else {
            prices.to_owned()
        };
        let input = inputs(&["close"], &values, start);
        let count = count.parse::<usize>().unwrap();
        assert_eq!(count, input["close"].len(), "{id}");
        let reference = official(wire, count);
        if id == "2php_overflow" {
            let error = "FACTOR_EXPR_NUMERIC_FAILURE";
            assert!(reference[1].as_ref().unwrap() > &Decimal::from(10_000_000_000_000_000_i64));
            assert_eq!(expr.evaluate_vector(&input).unwrap_err().to_string(), error);
            assert_eq!(
                expr.evaluate_panel(std::slice::from_ref(&input))
                    .unwrap_err()
                    .to_string(),
                error
            );
            let mut event = expr.event_executor().unwrap();
            assert_eq!(event.step(&row(&input, 0)).unwrap(), Some(Decimal::zero()));
            let saved = event.capture_state().to_record();
            assert_eq!(event.step(&row(&input, 1)).unwrap_err().to_string(), error);
            assert_eq!(event.capture_state().to_record(), saved);
            assert_eq!(event.step(&row(&input, 0)).unwrap(), Some(Decimal::zero()));
            continue;
        }
        let expected: Vec<Cell> = expectations[id]
            .split(',')
            .map(|value| (value != "_").then(|| value.parse().unwrap()))
            .collect();
        assert_eq!(expected.len(), count, "{id}");
        let tolerance: Decimal = (if long { "1.5e-7" } else { "8e-12" }).parse().unwrap();
        for (i, (reference, value)) in reference.iter().zip(&expected).enumerate() {
            if id == "2php_gap" && i >= 2 {
                assert!(reference.is_none(), "{id} {i}");
            } else {
                assert!(
                    (reference.as_ref().unwrap() - value.as_ref().unwrap()).abs() <= tolerance,
                    "{id} {i}"
                );
            }
        }
        check_modes(expr, id, &input, &expected, if long { 512 } else { 0 });
    }
}
