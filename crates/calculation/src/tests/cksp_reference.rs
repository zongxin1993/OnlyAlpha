use crate::factor_expr::FactorParameter::{Decimal as ExactDecimal, Integer};
use crate::factor_expr::{FactorBindingRequest, FactorParameter};
use std::collections::BTreeSet;

use bigdecimal::{BigDecimal as Decimal, RoundingMode};

use crate::factor_expr::{BoundFactorGroup, FactorGroup};
use crate::talib_case_support::{
    Cell, Inputs, check_member_descriptions, check_modes, inputs, official, row, rows,
};

const GROUP: &str = include_str!("../../../../examples/tb-lib/indicator/cksp.group.json");
const MEMBERS: [(&str, &str); 2] = [
    (
        "cksp_high_stop.json",
        include_str!("../../../../examples/tb-lib/indicator/cksp_high_stop.json"),
    ),
    (
        "cksp_low_stop.json",
        include_str!("../../../../examples/tb-lib/indicator/cksp_low_stop.json"),
    ),
];
const ATR: &str = include_str!("../../../../examples/tb-lib/indicator/atr.json");
const TRUE_RANGE: &str = include_str!("../../../../examples/tb-lib/indicator/trange.json");
const CASES: &str = include_str!("../../../../test-data/ta-lib-0.8.3/cksp/cases.tsv");
const OUTPUTS: &str = include_str!("../../../../test-data/ta-lib-0.8.3/cksp/outputs.tsv");
const FIELDS: &[&str] = &["high", "low", "close"];

fn bind(
    period: Option<FactorParameter>,
    multiplier: Option<FactorParameter>,
    stop: Option<FactorParameter>,
) -> crate::Result<BoundFactorGroup> {
    let group = FactorGroup::from_json("cksp.group.json", GROUP, &MEMBERS)?;
    let parameters: _ = [
        ("period", period),
        ("multiplier", multiplier),
        ("stop_period", stop),
    ]
    .into_iter()
    .filter_map(|(name, value)| Some((name.to_owned(), value?)))
    .collect();
    let request = FactorBindingRequest::group("onlyalpha.talib.indicators", "1", "cksp");
    let request = request.with_parameters(parameters);
    let allowed: BTreeSet<_> = FIELDS.iter().copied().map(str::to_owned).collect();
    group.bind_with_dependencies(
        &request,
        &[("atr.json", ATR), ("trange.json", TRUE_RANGE)],
        Some(&allowed),
    )
}

fn window_extreme(window: &[Cell], highest: bool) -> Cell {
    let values: Option<Vec<_>> = window.iter().map(Option::as_ref).collect();
    let values = values?;
    let value = if highest {
        values.into_iter().max()
    } else {
        values.into_iter().min()
    };
    value.cloned()
}

fn expected(
    input: &Inputs,
    period: usize,
    multiplier: &Decimal,
    stop: usize,
    highest: bool,
) -> Vec<Cell> {
    let high = &input["high"];
    let low = &input["low"];
    let close = &input["close"];
    let prices = if highest { high } else { low };
    let mut atr: Cell = None;
    let mut consecutive = 0;
    let mut seed = Decimal::from(0);
    let period_decimal = Decimal::from(period as u64);
    let first: Vec<Cell> = (0..high.len())
        .map(|i| {
            let range = (|| {
                let high = high[i].as_ref()?;
                let low = low[i].as_ref()?;
                let previous = close.get(i.checked_sub(1)?)?.as_ref()?;
                Some(
                    (high - low)
                        .max((high - previous).abs())
                        .max((low - previous).abs()),
                )
            })();
            let Some(range) = range else {
                seed = Decimal::from(0);
                atr = None;
                consecutive = 0;
                return None;
            };
            let average = if let Some(previous) = &atr {
                if *previous == range {
                    range
                } else {
                    ((&period_decimal - 1) * previous + range) / &period_decimal
                }
            } else {
                seed += range;
                consecutive += 1;
                if consecutive < period {
                    return None;
                }
                &seed / &period_decimal
            };
            let distance = &average * multiplier;
            atr = Some(average);
            let base = window_extreme(&prices[(i + 1 - period)..=i], highest)?;
            Some(if highest {
                base - distance
            } else {
                base + distance
            })
        })
        .collect();
    first
        .iter()
        .enumerate()
        .map(|(i, _)| {
            let start = (i + 1).checked_sub(stop)?;
            window_extreme(&first[start..=i], highest)
                .map(|value| value.with_scale_round(12, RoundingMode::HalfEven))
        })
        .collect()
}

#[test]
fn chande_kroll_stops_match_official_outputs_and_execution_modes() {
    let cases: Vec<_> = rows(CASES).collect();
    let outputs: Vec<_> = rows(OUTPUTS).collect();
    assert_eq!(cases.len(), 17);
    assert_eq!(cases.len(), outputs.len());
    for (case, output) in cases.into_iter().zip(outputs) {
        let [id, period, multiplier, stop, start, data]: [&str; 6] =
            case.split('\t').collect::<Vec<_>>().try_into().unwrap();
        let fields: Vec<_> = output.split('\t').collect();
        assert_eq!(fields[0], id);
        let period = period.parse::<usize>().ok();
        let stop = stop.parse::<usize>().ok();
        let bound = bind(
            period.map(|period| Integer(period as u64)),
            (multiplier != "-").then(|| ExactDecimal(multiplier.parse().unwrap())),
            stop.map(|period| Integer(period as u64)),
        );
        if fields[1] == "BadParam" {
            assert!(bound.is_err(), "{id}");
            continue;
        }
        let group = bound.unwrap();
        check_member_descriptions(&group, &MEMBERS);
        let names: Vec<_> = group.members().iter().map(|member| member.name()).collect();
        assert_eq!(names, ["cksp_high_stop", "cksp_low_stop"]);
        let (period, stop) = (period.unwrap_or(10), stop.unwrap_or(9));
        let multiplier = if multiplier == "-" {
            Decimal::from(1)
        } else {
            multiplier.parse().unwrap()
        };
        let lookback = period + stop - 1;
        let start: usize = start.parse().unwrap();
        assert_eq!(fields[1].parse::<usize>().unwrap(), lookback);
        let count: usize = fields[3].parse().unwrap();
        let begin: usize = fields[2].parse().unwrap();
        assert_eq!(
            begin,
            if count == 0 { 0 } else { start.max(lookback) },
            "{id}"
        );
        let input = inputs(FIELDS, data, start.saturating_sub(lookback));
        let values: Vec<_> = if count == 0 {
            assert_eq!(fields[4], "-");
            vec!["-"; 2]
        } else {
            fields[4].split(';').collect()
        };
        assert_eq!(values.len(), 2);
        for ((member, highest), values) in group.members().iter().zip([true, false]).zip(values) {
            let expr = member.expr();
            assert_eq!(expr.minimum_observations(), lookback + 1);
            let official = official(values, count);
            let expected = expected(&input, period, &multiplier, stop, highest);
            assert_eq!(count, expected.len().saturating_sub(lookback), "{id}");
            if id == "cksp_public_overflow" {
                assert!(official[0].as_ref().unwrap().abs() > 10_000_000_000_000_000_i64);
                assert!(official[1].as_ref().unwrap().abs() < 10_000_000_000_000_000_i64);
                assert_eq!(
                    expr.evaluate_vector(&input).unwrap_err().to_string(),
                    "FACTOR_EXPR_NUMERIC_FAILURE"
                );
                assert_eq!(
                    expr.evaluate_panel(std::slice::from_ref(&input))
                        .unwrap_err()
                        .to_string(),
                    "FACTOR_EXPR_NUMERIC_FAILURE"
                );
                let mut live = expr.event_executor().unwrap();
                assert_eq!(live.step(&row(&input, 0)).unwrap(), None);
                assert_eq!(live.step(&row(&input, 1)).unwrap(), None);
                let before = live.capture_state().to_record();
                assert_eq!(
                    live.step(&row(&input, 2)).unwrap_err().to_string(),
                    "FACTOR_EXPR_NUMERIC_FAILURE"
                );
                assert_eq!(live.step_count(), 2);
                assert_eq!(live.capture_state().to_record(), before);
                assert_eq!(live.step(&row(&input, 3)).unwrap(), Some(8.into()));
                continue;
            }
            if id == "cksp_missing" {
                assert_eq!(
                    official[0],
                    Some(Decimal::from(if highest { 5 } else { 9 }))
                );
                assert!(official[1..].iter().all(Option::is_none));
                assert!(expected[..6].iter().all(Option::is_none));
                assert_eq!(
                    expected[6],
                    Some(if highest { "6.5" } else { "10.25" }.parse().unwrap())
                );
            } else {
                let tolerance: Decimal = "6e-13".parse().unwrap();
                for (i, (wire, decimal)) in official
                    .iter()
                    .zip(expected.iter().skip(lookback))
                    .enumerate()
                {
                    assert!(
                        (wire.as_ref().unwrap() - decimal.as_ref().unwrap()).abs() <= tolerance,
                        "{id} {} index {}",
                        member.name(),
                        i + lookback
                    );
                }
            }
            check_modes(expr, id, &input, &expected, lookback);
        }
    }
}

#[test]
fn chande_kroll_stops_freeze_shared_parameters() {
    let defaults = bind(None, None, None).unwrap();
    let explicit = bind(
        Some(Integer(10)),
        Some(ExactDecimal("1".parse().unwrap())),
        Some(Integer(9)),
    )
    .unwrap();
    let other = bind(
        Some(Integer(2)),
        Some(ExactDecimal("0.5".parse().unwrap())),
        Some(Integer(1)),
    )
    .unwrap();
    for ((a, b), c) in defaults
        .members()
        .iter()
        .zip(explicit.members())
        .zip(other.members())
    {
        assert_eq!(a.expr().fingerprint(), b.expr().fingerprint());
        assert_ne!(a.expr().fingerprint(), c.expr().fingerprint());
        let state = a.expr().event_executor().unwrap().capture_state();
        assert!(
            c.expr()
                .event_executor()
                .unwrap()
                .restore_state(state)
                .is_err()
        );
    }
    assert!(bind(Some(ExactDecimal("2.5".parse().unwrap())), None, None).is_err());
    assert!(bind(None, None, Some(ExactDecimal("9".parse().unwrap()))).is_err());
}
