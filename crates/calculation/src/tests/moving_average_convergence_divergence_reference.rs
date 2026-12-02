use crate::factor_expr::FactorParameter::Integer;
use crate::factor_expr::{FactorBindingRequest, FactorParameter};
use std::collections::BTreeMap;

use bigdecimal::RoundingMode;
use onlyalpha_operators::algebra::Decimal;
use serde_json::Value;

use crate::factor_expr::{BoundFactorGroup, DagState, FactorExpr, FactorGroup, PanelDagState};

const CASES: &str = include_str!("../../../../test-data/ta-lib-0.8.3/macd/cases.tsv");
const OUTPUTS: &str = include_str!("../../../../test-data/ta-lib-0.8.3/macd/outputs.tsv");
const GROUP: &str = include_str!("../../../../examples/tb-lib/indicator/macd.group.json");
const MEMBERS: [(&str, &str); 5] = [
    (
        "macd_dif.json",
        include_str!("../../../../examples/tb-lib/indicator/macd_dif.json"),
    ),
    (
        "macd_dea.json",
        include_str!("../../../../examples/tb-lib/indicator/macd_dea.json"),
    ),
    (
        "macd_bar.json",
        include_str!("../../../../examples/tb-lib/indicator/macd_bar.json"),
    ),
    (
        "macd_gold_cross.json",
        include_str!("../../../../examples/tb-lib/indicator/macd_gold_cross.json"),
    ),
    (
        "macd_dead_cross.json",
        include_str!("../../../../examples/tb-lib/indicator/macd_dead_cross.json"),
    ),
];
const NAMES: [&str; 5] = [
    "macd_dif",
    "macd_dea",
    "macd_bar",
    "macd_gold_cross",
    "macd_dead_cross",
];
const DEFAULT: &str = "macd_default_nonstationary";
const PARTIAL: &str = "macd_partial_nonstationary";

type Column = Vec<Option<Decimal>>;
type Inputs = BTreeMap<String, Column>;
type Step = BTreeMap<String, Option<Decimal>>;

fn bind(parameters: Option<BTreeMap<String, FactorParameter>>) -> BoundFactorGroup {
    let request = FactorBindingRequest::group("onlyalpha.talib.indicators", "1", "macd")
        .with_parameters(parameters.unwrap_or_default());
    FactorGroup::from_json("macd.group.json", GROUP, &MEMBERS)
        .unwrap()
        .bind(&request)
        .unwrap()
}

fn full_parameters([fast, slow, signal]: [usize; 3]) -> BTreeMap<String, FactorParameter> {
    [
        ("fast_period".into(), Integer(fast as u64)),
        ("slow_period".into(), Integer(slow as u64)),
        ("signal_period".into(), Integer(signal as u64)),
    ]
    .into()
}

fn partial_parameters() -> BTreeMap<String, FactorParameter> {
    [
        ("fast_period".into(), Integer(8)),
        ("slow_period".into(), Integer(21)),
    ]
    .into()
}

fn fixture_rows<const N: usize>(text: &str) -> impl Iterator<Item = [&str; N]> {
    text.lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| line.split('\t').collect::<Vec<_>>().try_into().unwrap())
}

fn prices(text: &str) -> Column {
    text.split(',')
        .map(|price| (price != "_").then(|| price.parse().unwrap()))
        .collect()
}

fn binary64(token: &str) -> Decimal {
    let (text, bits) = token.split_once('@').unwrap();
    let bits = u64::from_str_radix(bits, 16).unwrap();
    assert_eq!(text.parse::<f64>().unwrap().to_bits(), bits);
    Decimal::try_from(f64::from_bits(bits)).unwrap()
}

fn aligned_reference(id: &str, close: &[Option<Decimal>], lookback: usize) -> [Column; 3] {
    let mut expected: [_; 3] = std::array::from_fn(|_| vec![None; close.len()]);
    let mut rows = fixture_rows::<6>(OUTPUTS).filter(|row| row[0] == id);
    let mut offset = 0;
    for run in close.chunk_by(|left, right| left.is_some() == right.is_some()) {
        let start = offset;
        offset += run.len();
        if run[0].is_none() {
            continue;
        }
        let [_, origin, length, begin, count, columns] = rows.next().unwrap();
        let [origin, length, begin, count] =
            [origin, length, begin, count].map(|text| text.parse::<usize>().unwrap());
        assert_eq!((origin, length), (start, run.len()), "{id} segment");
        assert_eq!(count, length.saturating_sub(lookback), "{id} count");
        let columns: [&str; 3] = columns.split(';').collect::<Vec<_>>().try_into().unwrap();
        if count == 0 {
            assert_eq!(columns, ["-"; 3], "{id} short segment");
            continue;
        }
        assert_eq!(begin, lookback, "{id} beg_idx");
        assert_eq!(begin + count, length, "{id} output range");
        for (target, values) in expected.iter_mut().zip(columns) {
            let values: Vec<_> = values.split(',').map(binary64).collect();
            assert_eq!(values.len(), count, "{id} output width");
            for (cell, value) in target[start + begin..offset].iter_mut().zip(values) {
                *cell = Some(value);
            }
        }
    }
    assert!(rows.next().is_none(), "{id} unused output segment");
    expected
}

fn close_series(close: Column) -> Inputs {
    BTreeMap::from([("close".into(), close)])
}

fn close_at(inputs: &Inputs, index: usize) -> Step {
    BTreeMap::from([("close".into(), inputs["close"][index].clone())])
}

fn serialized_record(value: &Value) -> Value {
    serde_json::from_slice(&serde_json::to_vec(value).unwrap()).unwrap()
}

fn single_modes(expr: &FactorExpr, inputs: &Inputs, label: &str) -> Column {
    let close = &inputs["close"];
    let vector = expr.evaluate_vector(inputs).unwrap();
    assert_eq!(vector.len(), close.len(), "{label} vector length");
    let mut cuts = vec![close.len() / 2, expr.minimum_observations() + 2];
    cuts.sort_unstable();
    cuts.dedup();
    let mut live = expr.event_executor().unwrap();
    let mut recovered = Vec::new();
    for (index, expected) in vector.iter().enumerate() {
        if cuts.contains(&index) {
            let prefix = close_series(close[..index].to_vec());
            assert_eq!(
                expr.evaluate_vector(&prefix).unwrap(),
                vector[..index],
                "{label} prefix ending at {index}",
            );
            let record = serialized_record(&live.capture_state().to_record());
            let state = DagState::from_record(&record).unwrap();
            let mut resumed = expr.event_executor().unwrap();
            resumed.restore_state(state).unwrap();
            assert_eq!(
                resumed.step_count(),
                index as u64,
                "{label} restore position"
            );
            recovered.push((index, resumed));
        }
        let row = close_at(inputs, index);
        assert_eq!(&live.step(&row).unwrap(), expected, "{label} event {index}");
        for (cut, resumed) in &mut recovered {
            assert_eq!(
                &resumed.step(&row).unwrap(),
                expected,
                "{label} restored at {cut}, event {index}",
            );
        }
    }
    vector
}

#[test]
fn official_macd_columns_match_the_bound_factor_members_pointwise() {
    for [id, kind, periods, limits, close] in fixture_rows::<5>(CASES) {
        assert_eq!(kind, "macd", "{id}");
        let [fast, slow, signal]: [usize; 3] = periods
            .split(',')
            .map(|value| value.parse().unwrap())
            .collect::<Vec<_>>()
            .try_into()
            .unwrap();
        let ready = fast.max(slow) + signal - 1;
        let close = prices(close);
        let (parameters, expected_ready) = match id {
            DEFAULT => {
                assert!(close.len() > 40);
                (None, [34, 34, 34, 35, 35])
            }
            PARTIAL => {
                assert!(close.len() > 40);
                (Some(partial_parameters()), [29, 29, 29, 30, 30])
            }
            _ => (
                Some(full_parameters([fast, slow, signal])),
                [ready, ready, ready, ready + 1, ready + 1],
            ),
        };
        assert_eq!(ready, expected_ready[0], "{id} fixture periods");
        let limits: [Decimal; 3] = limits
            .split(',')
            .map(|value| value.parse().unwrap())
            .collect::<Vec<_>>()
            .try_into()
            .unwrap();
        let expected = aligned_reference(id, &close, ready - 1);
        let inputs = close_series(close);
        let group = bind(parameters);
        assert_eq!(group.members().len(), NAMES.len(), "{id}");
        for (column, member) in group.members().iter().enumerate() {
            assert_eq!(member.name(), NAMES[column], "{id} member order");
            let expr = member.expr();
            let label = format!("{id}/{}", member.name());
            assert_eq!(
                expr.minimum_observations(),
                expected_ready[column],
                "{label}"
            );
            let actual = single_modes(expr, &inputs, &label);
            if matches!(id, DEFAULT | PARTIAL) {
                assert_eq!(
                    actual.iter().position(Option::is_some),
                    Some(expected_ready[column] - 1),
                    "{label} first output",
                );
            }
            if let Some(reference) = expected.get(column) {
                let limit = &limits[column];
                for (index, (value, reference)) in actual.iter().zip(reference).enumerate() {
                    match (value, reference) {
                        (None, None) => {}
                        (Some(value), Some(reference)) if limit == &0 => assert_eq!(
                            value,
                            &reference.with_scale_round(12, RoundingMode::HalfEven),
                            "{label} at {index}",
                        ),
                        (Some(value), Some(reference)) => assert!(
                            (value - reference).abs() <= *limit,
                            "{label} at {index}: {value} vs {reference}, limit {limit}",
                        ),
                        _ => panic!("{label} at {index}: {value:?} vs {reference:?}"),
                    }
                }
            }
        }
    }
}

fn assert_crosses(group: &BoundFactorGroup, inputs: &Inputs, gold: &[i32], dead: &[i32]) {
    for (name, expected) in [("macd_gold_cross", gold), ("macd_dead_cross", dead)] {
        let member = group
            .members()
            .iter()
            .find(|item| item.name() == name)
            .unwrap();
        let actual = single_modes(member.expr(), inputs, name);
        let expected: Column = expected
            .iter()
            .map(|&flag| (flag >= 0).then(|| flag.into()))
            .collect();
        assert_eq!(actual, expected, "{name}");
    }
}

#[test]
fn crossings_require_two_valid_bars_and_distinguish_direction_from_continuation() {
    let group = bind(Some(full_parameters([2, 3, 2])));
    let inputs = close_series(prices("10,10,10,10,13,16,7,4,10,16,_,10,10,10,7,4,16"));
    // Periods 2/3/2 give the first segment the signs 0,+,+,-,-,+,+.
    // The gap starts a new segment with signs -,-,+ and no prior valid bar.
    assert_crosses(
        &group,
        &inputs,
        &[-1, -1, -1, -1, 1, 0, 0, 0, 1, 0, -1, -1, -1, -1, -1, 0, 1],
        &[-1, -1, -1, -1, 0, 0, 1, 0, 0, 0, -1, -1, -1, -1, -1, 0, 0],
    );
}

#[test]
fn crossings_compare_the_q12_bar_on_both_sides_of_zero() {
    let group = bind(Some(full_parameters([2, 3, 2])));
    for direction in [1_i64, -1] {
        let q12 = |units: i64| Decimal::new((units * direction).into(), 12);
        let inputs = close_series(
            [
                Some(0),
                Some(0),
                Some(0),
                Some(5),
                Some(20),
                None,
                Some(0),
                Some(0),
                Some(0),
                Some(-12),
                Some(0),
            ]
            .map(|units| units.map(|units| Decimal::from(10) + q12(units)))
            .to_vec(),
        );
        // In q12 units, the unrounded bars are 5/12 then 25/27 and,
        // after the gap, -1 then 4/9. The negative direction mirrors these values.
        assert_eq!(
            single_modes(group.members()[2].expr(), &inputs, "near-zero MACD bar"),
            [
                None,
                None,
                None,
                Some(q12(0)),
                Some(q12(1)),
                None,
                None,
                None,
                None,
                Some(q12(-1)),
                Some(q12(0))
            ],
        );
        let crossing = [-1, -1, -1, -1, 1, -1, -1, -1, -1, -1, 0];
        let quiet = [-1, -1, -1, -1, 0, -1, -1, -1, -1, -1, 0];
        let (gold, dead) = if direction == 1 {
            (&crossing, &quiet)
        } else {
            (&quiet, &crossing)
        };
        assert_crosses(&group, &inputs, gold, dead);
    }
}

#[test]
fn all_five_macd_members_match_independent_instruments_after_panel_restore() {
    const GAPS: [usize; 2] = [40, 77];
    const LEN: usize = 116;
    let panel = [(DEFAULT, GAPS[0]), (PARTIAL, GAPS[1])].map(|(id, gap)| {
        let [_, _, _, _, data] = fixture_rows::<5>(CASES).find(|row| row[0] == id).unwrap();
        let mut close = prices(data)
            .into_iter()
            .cycle()
            .take(LEN)
            .collect::<Column>();
        close[gap] = None;
        close_series(close)
    });
    for group in [bind(None), bind(Some(partial_parameters()))] {
        for member in group.members() {
            let name = member.name();
            let expr = member.expr();
            let expected: [_; 2] = std::array::from_fn(|i| single_modes(expr, &panel[i], name));
            assert_eq!(expr.evaluate_panel(&panel).unwrap(), expected, "{name}");
            for (missing, gap) in GAPS.into_iter().enumerate() {
                assert!(
                    expected[missing][gap].is_none() && expected[1 - missing][gap].is_some(),
                    "{name} only instrument {missing} has a gap at {gap}",
                );
            }
            assert!(
                expected.iter().all(|values| values[LEN - 1].is_some()),
                "{name} both instruments recover",
            );
            if name == "macd_dif" {
                assert_ne!(
                    expected[0][38], expected[1][38],
                    "{name} independent prices"
                );
            }
            let mut live = expr.panel_event_executor(panel.len()).unwrap();
            let mut recovered = Vec::new();
            for index in 0..LEN {
                if [39, 44, 81, 113].contains(&index) {
                    let record = serialized_record(&live.capture_state().to_record());
                    let state = PanelDagState::from_record(&record).unwrap();
                    let mut resumed = expr.panel_event_executor(panel.len()).unwrap();
                    resumed.restore_state(state).unwrap();
                    assert_eq!(resumed.step_count(), index as u64, "{name} panel position");
                    recovered.push((index, resumed));
                }
                let cohort = panel.each_ref().map(|inputs| close_at(inputs, index));
                let expected = expected.each_ref().map(|values| values[index].clone());
                assert_eq!(
                    live.step(&cohort).unwrap(),
                    expected,
                    "{name} panel event {index}"
                );
                for (cut, resumed) in &mut recovered {
                    assert_eq!(
                        resumed.step(&cohort).unwrap(),
                        expected,
                        "{name} panel restored at {cut}, event {index}",
                    );
                }
            }
        }
    }
}
