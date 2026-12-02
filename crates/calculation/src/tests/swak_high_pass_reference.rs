use crate::factor_expr::FactorBindingRequest;
use crate::factor_expr::FactorParameter::Integer;
use std::{collections::BTreeMap, collections::BTreeSet};

use bigdecimal::{BigDecimal as Decimal, Zero};

use crate::factor_expr::FactorAsset;
use crate::talib_case_support::{Cell, check_modes, inputs, official, row, rows};

struct Reference {
    name: &'static str,
    variant: &'static str,
    asset: &'static str,
    cases: &'static str,
    outputs: &'static str,
    expected: &'static str,
    long_tolerance: &'static str,
}

fn check_reference(reference: Reference) {
    let asset =
        FactorAsset::from_json(&format!("{}.json", reference.name), reference.asset).unwrap();
    let allowed: BTreeSet<_> = ["close".to_owned()].into_iter().collect();
    let expectations: BTreeMap<_, _> = rows(reference.expected)
        .map(|line| line.split_once('\t').unwrap())
        .collect();
    assert_eq!(expectations.len(), 7);
    assert_eq!(rows(reference.cases).count(), 10);
    assert_eq!(rows(reference.outputs).count(), 10);
    for (case, output) in rows(reference.cases).zip(rows(reference.outputs)) {
        let [id, variant, period, start, prices]: [&str; 5] =
            case.split('\t').collect::<Vec<_>>().try_into().unwrap();
        assert_eq!(variant, reference.variant, "{id}");
        let fields: Vec<_> = output.split('\t').collect();
        assert_eq!(fields[0], id);
        let mut request =
            FactorBindingRequest::asset("onlyalpha.talib.indicators", "1", reference.name);
        if period != "-" {
            request
                .parameters
                .insert("period".into(), Integer(period.parse::<u64>().unwrap()));
        }
        let bound = asset.bind_with_allowed_fields(&request, &[], &allowed);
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
        let official_values = official(wire, count);
        if id.ends_with("_overflow") {
            let error = "FACTOR_EXPR_NUMERIC_FAILURE";
            assert!(
                official_values[1].as_ref().unwrap() > &Decimal::from(10_000_000_000_000_000_i64)
            );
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
        let tolerance: Decimal = (if long {
            reference.long_tolerance
        } else {
            "8e-12"
        })
        .parse()
        .unwrap();
        for (i, (reference, value)) in official_values.iter().zip(&expected).enumerate() {
            if id.ends_with("_gap") && i >= 2 {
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

#[test]
fn swak_2php_matches_the_double_pole_high_pass() {
    check_reference(Reference {
        name: "swak_2php",
        variant: "2php",
        asset: include_str!("../../../../examples/tb-lib/indicator/swak_2php.json"),
        cases: include_str!("../../../../test-data/ta-lib-0.8.3/swak-2php/cases.tsv"),
        outputs: include_str!("../../../../test-data/ta-lib-0.8.3/swak-2php/outputs.tsv"),
        expected: include_str!("../../../../test-data/ta-lib-0.8.3/swak-2php/expected.tsv"),
        long_tolerance: "1.5e-7",
    });
}

#[test]
fn swak_hp_matches_the_single_pole_high_pass() {
    check_reference(Reference {
        name: "swak_hp",
        variant: "hp",
        asset: include_str!("../../../../examples/tb-lib/indicator/swak_hp.json"),
        cases: include_str!("../../../../test-data/ta-lib-0.8.3/swak-hp/cases.tsv"),
        outputs: include_str!("../../../../test-data/ta-lib-0.8.3/swak-hp/outputs.tsv"),
        expected: include_str!("../../../../test-data/ta-lib-0.8.3/swak-hp/expected.tsv"),
        long_tolerance: "1e-10",
    });
}
