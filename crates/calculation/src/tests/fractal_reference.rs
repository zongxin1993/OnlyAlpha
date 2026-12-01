use std::collections::BTreeSet;

use serde_json::{Map, Value, json};

use crate::factor_expr::{BoundFactorGroup, FactorGroup};
use crate::talib_case_support::{Cell, check_modes, inputs, rows};

const GROUP: &str = include_str!("../../../../examples/tb-lib/indicator/fractal.group.json");
const MEMBERS: [(&str, &str); 2] = [
    (
        "fractal_swing_high.json",
        include_str!("../../../../examples/tb-lib/indicator/fractal_swing_high.json"),
    ),
    (
        "fractal_swing_low.json",
        include_str!("../../../../examples/tb-lib/indicator/fractal_swing_low.json"),
    ),
];
const CASES: &str = include_str!("../../../../test-data/ta-lib-0.8.3/fractal/cases.tsv");
const OUTPUTS: &str = include_str!("../../../../test-data/ta-lib-0.8.3/fractal/outputs.tsv");
const FIELDS: &[&str] = &["high", "low"];

fn bind(left: Option<usize>, right: Option<usize>) -> crate::Result<BoundFactorGroup> {
    let parameters: Map<String, Value> = [("left_bars", left), ("right_bars", right)]
        .into_iter()
        .filter_map(|(name, p)| Some((name.to_owned(), p?.into())))
        .collect();
    let mut request = json!({"factor_set":"onlyalpha.talib.indicators","factor_set_version":"1","group":"fractal"});
    if !parameters.is_empty() {
        request["parameters"] = Value::Object(parameters);
    }
    let fields: BTreeSet<_> = FIELDS.iter().map(|&field| field.to_owned()).collect();
    FactorGroup::from_json("fractal.group.json", GROUP, &MEMBERS)?.bind_with_dependencies(
        &request.to_string(),
        &[],
        Some(&fields),
    )
}

fn expected(series: &[Cell], left: usize, right: usize, high: bool) -> Vec<Cell> {
    let lookback = left + right;
    (0..series.len())
        .map(|i| {
            let window = series.get(i.checked_sub(lookback)?..=i)?;
            let point = window[left].as_ref()?;
            let mut matches = true;
            for (j, other) in window.iter().enumerate() {
                if j != left {
                    let other = other.as_ref()?;
                    matches &= if high { point > other } else { point < other };
                }
            }
            Some(if matches { 100.into() } else { 0.into() })
        })
        .collect()
}

fn check_cases(selected: impl Fn(&str) -> bool) {
    assert_eq!(rows(CASES).count(), 12);
    assert_eq!(rows(OUTPUTS).count(), 12);
    for (case, result) in rows(CASES).zip(rows(OUTPUTS)) {
        let [id, l, r, start, high, low]: [&str; 6] =
            case.split('\t').collect::<Vec<_>>().try_into().unwrap();
        let fields: Vec<_> = result.split('\t').collect();
        assert_eq!(id, fields[0]);
        if !selected(id) {
            continue;
        }
        let left = l.parse::<usize>().ok();
        let right = r.parse::<usize>().ok();
        let group = bind(left, right);
        if fields[1] == "BadParam" {
            assert!(group.is_err(), "{id}");
            continue;
        }
        let group = group.unwrap();
        let left = left.unwrap_or(2);
        let right = right.unwrap_or(2);
        let lookback = left + right;
        let start: usize = start.parse().unwrap();
        let input = inputs(
            FIELDS,
            &format!("{high};{low}"),
            start.saturating_sub(lookback),
        );
        let count: usize = fields[3].parse().unwrap();
        assert_eq!(fields[1].parse::<usize>().unwrap(), lookback);
        assert_eq!(
            fields[2].parse::<usize>().unwrap(),
            if count == 0 { 0 } else { start.max(lookback) }
        );
        assert_eq!(fields[4].parse::<i32>().unwrap(), -(right as i32));
        assert_eq!(count, input["high"].len().saturating_sub(lookback));
        for (index, (member, reference)) in
            group.members().iter().zip(fields[5].split(';')).enumerate()
        {
            assert_eq!(member.name(), MEMBERS[index].0.trim_end_matches(".json"));
            assert!(member.description().contains("图表按右侧根数向左绘制"));
            let expected = expected(&input[FIELDS[index]], left, right, index == 0);
            let expr = member.expr();
            assert_eq!(expr.minimum_observations(), lookback + 1);
            assert_eq!(expr.resource_budget().max_lookahead, 0);
            let reference: Vec<bigdecimal::BigDecimal> = if count == 0 {
                assert_eq!(reference, "");
                Vec::new()
            } else {
                reference
                    .split(',')
                    .map(|s| {
                        let value = s.parse::<u32>().unwrap();
                        assert!(matches!(value, 0 | 100));
                        value.into()
                    })
                    .collect()
            };
            assert_eq!(reference.len(), count);
            for (i, (wire, value)) in reference
                .iter()
                .zip(expected.iter().skip(lookback))
                .enumerate()
            {
                if id == "missing" && value.is_none() {
                    assert!(
                        (if index == 0 { lookback..=4 } else { 4..=6 }).contains(&(i + lookback))
                    );
                } else {
                    assert_eq!(Some(wire), value.as_ref(), "{id} at index {}", i + lookback);
                }
            }
            check_modes(expr, id, &input, &expected, lookback);
        }
    }
}

#[test]
fn fractals_report_strict_pivots_at_confirmation_time() {
    check_cases(|id| !matches!(id, "left_max" | "right_max"));
}

#[test]
fn fractals_accept_maximum_left_arm() {
    check_cases(|id| id == "left_max");
}

#[test]
fn fractals_accept_maximum_right_arm() {
    check_cases(|id| id == "right_max");
}
