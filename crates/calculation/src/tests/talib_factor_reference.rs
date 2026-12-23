use crate::factor_expr::FactorParameter::{Decimal as ExactDecimal, Integer};
use crate::factor_expr::{DagState, FactorExpr};
use crate::talib_case_support::bind_macd;
use bigdecimal::{BigDecimal as Decimal, RoundingMode};
use std::{collections::BTreeMap, ops::Range};

#[path = "support/talib_assets.rs"]
mod assets;
use assets::{bind_bbands, bind_standalone};

const FIRST_CASES: &str = include_str!("../../../../test-data/ta-lib-0.8.3/batch-one/cases.tsv");
const FIRST_OUTPUTS: &str =
    include_str!("../../../../test-data/ta-lib-0.8.3/batch-one/outputs.tsv");
const MA_CASES: &str = include_str!("../../../../test-data/ta-lib-0.8.3/moving-averages/cases.tsv");
const MA_OUTPUTS: &str =
    include_str!("../../../../test-data/ta-lib-0.8.3/moving-averages/outputs.tsv");
const DEFAULT_CASES: &str =
    include_str!("../../../../test-data/ta-lib-0.8.3/factor-defaults/cases.tsv");
const DEFAULT_OUTPUTS: &str =
    include_str!("../../../../test-data/ta-lib-0.8.3/factor-defaults/outputs.tsv");

type Column = Vec<Option<Decimal>>;
type Inputs = BTreeMap<String, Column>;

#[test]
fn first_batch_factor_formulas_match_official_rust() {
    assert_eq!(verify(FIRST_CASES, FIRST_OUTPUTS, false), (43, 6, 641));
}

#[test]
fn moving_average_factor_formulas_match_official_rust() {
    assert_eq!(verify(MA_CASES, MA_OUTPUTS, true), (79, 10, 830));
}

#[test]
fn nonflat_defaults_and_fractional_band_overrides_match_official_rust() {
    assert_eq!(verify(DEFAULT_CASES, DEFAULT_OUTPUTS, true), (13, 0, 1413));
}

fn rows(source: &str) -> impl Iterator<Item = Vec<&str>> {
    source
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| line.split('\t').collect())
}

fn bind(kind: &str, encoded: &str) -> crate::Result<Vec<FactorExpr>> {
    let parsed = encoded.split(',').collect::<Vec<_>>();
    let names: &[&str] = match kind {
        "obv" => &[],
        "macd" => &["fast_period", "slow_period", "signal_period"],
        "ma" => &["period", "ma_type"],
        "bbands" => &["period", "upper_multiplier", "lower_multiplier", "ma_type"],
        _ => &["period"],
    };
    if names.is_empty() {
        assert_eq!(encoded, "-");
    } else {
        assert_eq!(names.len(), parsed.len());
    }
    let params = names
        .iter()
        .zip(parsed)
        .filter_map(|(&name, raw)| {
            let value = match (name.ends_with("_multiplier"), raw) {
                (true, "-4e37") | (false, "-2147483648") => return None,
                (true, raw) => ExactDecimal(raw.parse().unwrap()),
                (false, raw) => Integer(raw.parse().unwrap()),
            };
            Some((name.to_owned(), value))
        })
        .collect();
    if kind == "macd" {
        let group = bind_macd(params)?;
        // TA-Lib 只输出 DIF、DEA 和柱值。组内的金叉和死叉另作逐点核对。
        let columns = &group.members()[..3];
        assert!(
            columns
                .iter()
                .map(|member| member.name())
                .eq(["macd_dif", "macd_dea", "macd_bar"])
        );
        Ok(columns.iter().map(|member| member.expr().clone()).collect())
    } else if kind == "bbands" {
        let group = bind_bbands(params)?;
        assert!(group.members().iter().map(|member| member.name()).eq([
            "bbands_upper",
            "bbands_middle",
            "bbands_lower"
        ]));
        Ok(group
            .members()
            .iter()
            .map(|member| member.expr().clone())
            .collect())
    } else {
        Ok(vec![bind_standalone(kind, params)?.expr().clone()])
    }
}

fn inputs(raw: &str) -> Inputs {
    let columns = raw.split(';').collect::<Vec<_>>();
    assert!((1..=2).contains(&columns.len()));
    ["close", "volume"]
        .into_iter()
        .zip(columns)
        .map(|(name, raw)| {
            let values = raw
                .split(',')
                .flat_map(|token| {
                    let (text, count) =
                        token.split_once('*').map_or((token, 1), |(text, count)| {
                            (text, count.parse::<usize>().unwrap())
                        });
                    std::iter::repeat_n((text != "_").then(|| text.parse().unwrap()), count)
                })
                .collect();
            (name.to_owned(), values)
        })
        .collect()
}

fn segments(input: &Inputs) -> Vec<Range<usize>> {
    let mut output: Vec<Range<usize>> = Vec::new();
    for index in 0..input["close"].len() {
        if input.values().all(|values| values[index].is_some()) {
            match output.last_mut() {
                Some(range) if range.end == index => range.end += 1,
                _ => output.push(index..index + 1),
            }
        }
    }
    output
}

fn official_columns(
    input: &Inputs,
    rows: &[Vec<&str>],
    width: usize,
    lookback: usize,
    label: &str,
) -> Vec<Column> {
    let segments = segments(input);
    assert_eq!(rows.len(), segments.len(), "{label} segments");
    let mut output = vec![vec![None; input["close"].len()]; width];
    for (segment, row) in segments.into_iter().zip(rows) {
        let [start, length, begin, count, columns]: [&str; 5] = row.as_slice().try_into().unwrap();
        let [start, length, begin, count] =
            [start, length, begin, count].map(|text| text.parse::<usize>().unwrap());
        assert_eq!(
            (start, length),
            (segment.start, segment.len()),
            "{label} segment"
        );
        assert_eq!(count, length.saturating_sub(lookback), "{label} count");
        let columns = columns.split(';').collect::<Vec<_>>();
        assert_eq!(columns.len(), width, "{label} output width");
        if count == 0 {
            assert!(
                columns.iter().all(|value| *value == "-"),
                "{label} short window"
            );
            continue;
        }
        assert_eq!(
            (begin, begin + count),
            (lookback, length),
            "{label} beg_idx"
        );
        for (out, column) in output.iter_mut().zip(columns) {
            let values = column.split(',').collect::<Vec<_>>();
            assert_eq!(values.len(), count, "{label} stored count");
            for (target, value) in out[start + begin..segment.end].iter_mut().zip(values) {
                let (display, bits) = value.split_once('@').unwrap();
                let bits = u64::from_str_radix(bits, 16).unwrap();
                let binary = f64::from_bits(bits);
                assert!(binary.is_finite());
                assert_eq!(
                    display.parse::<f64>().unwrap().to_bits(),
                    bits,
                    "{label} raw bits"
                );
                *target = Some(Decimal::try_from(binary).unwrap());
            }
        }
    }
    output
}

fn compare_modes(
    expr: &FactorExpr,
    input: &Inputs,
    expected: &Column,
    limit: &Decimal,
    label: &str,
) {
    let vector = expr
        .evaluate_vector(input)
        .unwrap_or_else(|error| panic!("{label}: {error}"));
    assert_eq!(vector.len(), expected.len(), "{label} length");
    let first = expr.minimum_observations();
    let gap = input["close"]
        .iter()
        .enumerate()
        .skip(first)
        .find_map(|(i, v)| v.is_none().then_some(i + 1));
    let mut cuts = if vector.len() <= 512 {
        vec![0, first - 1, first, vector.len() / 2]
    } else {
        vec![vector.len() / 2]
    };
    cuts.extend(gap);
    cuts.sort_unstable();
    cuts.dedup();
    let mut event = expr.event_executor().unwrap();
    let mut restored = Vec::new();
    for (index, (value, official)) in vector.iter().zip(expected).enumerate() {
        if cuts.contains(&index) {
            let prefix = input
                .iter()
                .map(|(name, values)| (name.clone(), values[..index].to_vec()))
                .collect();
            assert_eq!(
                expr.evaluate_vector(&prefix).unwrap(),
                vector[..index],
                "{label} prefix ending at {index}"
            );
            let snapshot =
                serde_json::from_str(&event.capture_state().to_record().to_string()).unwrap();
            let mut resumed = expr.event_executor().unwrap();
            resumed
                .restore_state(DagState::from_record(&snapshot).unwrap())
                .unwrap();
            restored.push(resumed);
        }
        let row = input
            .iter()
            .map(|(name, values)| (name.clone(), values[index].clone()))
            .collect();
        let current = event
            .step(&row)
            .unwrap_or_else(|error| panic!("{label} event {index}: {error}"));
        assert_eq!(&current, value, "{label} event {index}");
        for resumed in &mut restored {
            assert_eq!(
                resumed.step(&row).unwrap(),
                current,
                "{label} restored event {index}"
            );
        }
        match (value, official) {
            (None, None) => {}
            (Some(value), Some(official)) if *limit == 0 => assert_eq!(
                *value,
                official.with_scale_round(12, RoundingMode::HalfEven),
                "{label} row {index}"
            ),
            (Some(value), Some(official)) => assert!(
                (value - official).abs() <= *limit,
                "{label} row {index}: {value}, Rust {official}, limit {limit}"
            ),
            _ => panic!("{label} row {index}: expected {official:?}, got {value:?}"),
        }
    }
}

fn verify(cases: &str, outputs: &str, has_lookback: bool) -> (usize, usize, usize) {
    let mut reference: BTreeMap<&str, Vec<Vec<&str>>> = BTreeMap::new();
    for row in rows(outputs) {
        reference.entry(row[0]).or_default().push(row[1..].to_vec());
    }
    let (mut checked_cases, mut rejected, mut values) = (0, 0, 0);
    for row in rows(cases) {
        let [id, kind, params, limits, raw]: [&str; 5] = row.try_into().unwrap();
        let rows = reference
            .remove(id)
            .unwrap_or_else(|| panic!("{id} reference missing"));
        checked_cases += 1;
        let input = inputs(raw);
        let bound = bind(kind, params);
        if limits == "-" {
            rejected += 1;
            if has_lookback {
                assert_eq!(rows, [vec!["Lookback", "BadParam"]]);
            } else {
                assert_eq!(rows, [vec!["BadParam"]]);
            }
            if kind == "obv" {
                let bound = bound.unwrap();
                assert_eq!(
                    bound[0].evaluate_vector(&input).unwrap_err().to_string(),
                    "FACTOR_EXPR_INPUT_LENGTH_MISMATCH"
                );
                let mut missing = input.clone();
                missing.remove("volume");
                assert_eq!(
                    bound[0].evaluate_vector(&missing).unwrap_err().to_string(),
                    "FACTOR_EXPR_MISSING_INPUT"
                );
            } else if kind == "macd" {
                assert_eq!(
                    bound.unwrap_err().to_string(),
                    "FACTOR_GROUP_PARAMETER_PERIOD_INVALID",
                    "{id}"
                );
            } else {
                let error = bound.unwrap_err().to_string();
                assert!(
                    error.starts_with("FACTOR_COMPOSITION_PARAMETER_"),
                    "{id}: {error}"
                );
            }
            continue;
        }
        let label = format!("{id} ({kind} {params})");
        let bound = bound.unwrap_or_else(|error| panic!("{label}: {error}"));
        let lookback = bound[0].minimum_observations() - 1;
        let selected = if has_lookback {
            let (meta, data) = rows.split_first().unwrap();
            assert_eq!(meta, &["Lookback", &lookback.to_string()], "{label}");
            data
        } else {
            rows.as_slice()
        };
        let tolerances = limits
            .split(',')
            .map(|n| n.parse::<Decimal>().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(bound.len(), tolerances.len(), "{label} factors");
        let expected = official_columns(&input, selected, bound.len(), lookback, &label);
        for (column, ((expr, expected), tolerance)) in
            bound.iter().zip(expected).zip(tolerances).enumerate()
        {
            assert_eq!(
                expr.minimum_observations(),
                lookback + 1,
                "{label} member {column}"
            );
            values += expected.iter().flatten().count();
            compare_modes(
                expr,
                &input,
                &expected,
                &tolerance,
                &format!("{label} output {column}"),
            );
        }
    }
    assert!(
        reference.is_empty(),
        "unused outputs: {:?}",
        reference.keys()
    );
    (checked_cases, rejected, values)
}
