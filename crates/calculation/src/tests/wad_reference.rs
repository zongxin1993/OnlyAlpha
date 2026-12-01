use std::collections::BTreeSet;

use bigdecimal::{BigDecimal as Decimal, Zero};

use crate::factor_expr::FactorAsset;
use crate::talib_case_support::{Cell, check_modes, inputs, official, row, rows};

const ASSET: &str = include_str!("../../../../examples/tb-lib/indicator/wad.json");
const CASES: &str = include_str!("../../../../test-data/ta-lib-0.8.3/wad/cases.tsv");
const OUTPUTS: &str = include_str!("../../../../test-data/ta-lib-0.8.3/wad/outputs.tsv");

#[test]
fn wad_accumulates_moves_against_true_extremes() {
    let allowed: BTreeSet<_> = ["close", "high", "low"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let expr = FactorAsset::from_json("wad.json", ASSET)
        .unwrap()
        .compile_with_allowed_fields(&allowed)
        .unwrap();
    assert_eq!(expr.minimum_observations(), 1);
    assert_eq!(rows(CASES).count(), 12);
    assert_eq!(rows(OUTPUTS).count(), 12);
    for (case, output) in rows(CASES).zip(rows(OUTPUTS)) {
        let [id, start, quotes]: [&str; 3] =
            case.split('\t').collect::<Vec<_>>().try_into().unwrap();
        let [output_id, lookback, begin, count, wire]: [&str; 5] =
            output.split('\t').collect::<Vec<_>>().try_into().unwrap();
        let start = start.parse::<usize>().unwrap();
        let count = count.parse::<usize>().unwrap();
        assert_eq!(output_id, id);
        assert_eq!(lookback, "0");
        assert_eq!(begin.parse::<usize>().unwrap(), start);
        let input = inputs(&["high", "low", "close"], quotes, start);
        assert_eq!(count, input["close"].len(), "{id}");
        let reference = official(wire, count);
        if id == "overflow" {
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
            let retry = inputs(&["high", "low", "close"], "2;2;2", 0);
            assert_eq!(event.step(&row(&retry, 0)).unwrap(), Some(1.into()));
            continue;
        }
        let expected: Vec<Cell> = match id {
            "varied" => "0,3,3,6,1,5",
            "anchor" => "0,-5,-1",
            "first_only" => "0",
            "previous_extreme" => "0,8,3",
            "gap" => "0,2,_,2,4",
            "same_close" => "0,0,0",
            "unused_extreme" => "0,2,5,3,3",
            "needed_low" => "0,_,3,5",
            "needed_high" => "0,_,-2,1",
            "exact_binary64_closes" => "0,0,1,1,0",
            "cancellation" => "0,9007199254740993,1,0",
            _ => panic!("unexpected WAD case {id}"),
        }
        .split(',')
        .map(|token| (token != "_").then(|| token.parse().unwrap()))
        .collect();
        assert_eq!(expected.len(), count, "{id}");
        for (i, (reference, expected)) in reference.iter().zip(&expected).enumerate() {
            if id == "gap" && i == 2 {
                assert_eq!(reference.as_ref(), Some(&Decimal::from(2)));
            } else if matches!(id, "needed_low" | "needed_high") && i >= 1 {
                assert!(reference.is_none(), "{id} {i}");
            } else if id == "cancellation" && i > 0 {
                assert_eq!(
                    expected.as_ref().unwrap() - reference.as_ref().unwrap(),
                    1,
                    "{id} {i}"
                );
            } else if id == "exact_binary64_closes" {
                let tolerance: Decimal = "6e-13".parse().unwrap();
                assert!(
                    (expected.as_ref().unwrap() - reference.as_ref().unwrap()).abs() <= tolerance,
                    "{id} {i}"
                );
            } else {
                assert_eq!(reference, expected, "{id} {i}");
            }
        }
        check_modes(&expr, id, &input, &expected, 0);
    }
}
