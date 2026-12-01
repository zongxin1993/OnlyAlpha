use std::collections::BTreeMap;
use std::num::NonZeroUsize;
use std::ops::Range;

use num_bigint::{BigInt, Sign};
use num_integer::Integer;

use crate::{
    Columns, ComposedIndicator, Decimal, IndicatorError, MovingAverage, bbands, dema, ema, hma, ma,
    macd, obv, rma, roc, sma, tema, trima, wma, zlema,
};

const CASES: &str = include_str!("../../../../test-data/ta-lib-0.8.3/batch-one/cases.tsv");
const OUTPUTS: &str = include_str!("../../../../test-data/ta-lib-0.8.3/batch-one/outputs.tsv");
const MACD_CASES: &str = include_str!("../../../../test-data/ta-lib-0.8.3/macd/cases.tsv");
const MACD_OUTPUTS: &str = include_str!("../../../../test-data/ta-lib-0.8.3/macd/outputs.tsv");
const MA_CASES: &str = include_str!("../../../../test-data/ta-lib-0.8.3/moving-averages/cases.tsv");
const MA_OUTPUTS: &str =
    include_str!("../../../../test-data/ta-lib-0.8.3/moving-averages/outputs.tsv");

fn fixture_rows(text: &str) -> impl Iterator<Item = Vec<&str>> {
    text.lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| line.split('\t').collect())
}

fn input_columns(text: &str) -> Columns {
    text.split(';')
        .map(|column| {
            column
                .split(',')
                .flat_map(|token| {
                    let (value, count) =
                        token.split_once('*').map_or((token, 1), |(value, count)| {
                            (value, count.parse::<usize>().unwrap())
                        });
                    let value = (value != "_").then(|| value.parse().unwrap());
                    std::iter::repeat_n(value, count)
                })
                .collect()
        })
        .collect()
}

fn indicator(kind: &str, parameters: &str) -> Result<ComposedIndicator, IndicatorError> {
    let params: Vec<_> = parameters.split(',').collect();
    let period = |i: usize| {
        let raw = params[i].parse::<i32>().unwrap();
        // The reference uses TA-Lib's default marker. OnlyAlpha takes the
        // documented explicit period.
        let value = if raw == i32::MIN {
            if kind == "hma" { 20 } else { 30 }
        } else {
            raw
        };
        usize::try_from(value)
            .ok()
            .and_then(NonZeroUsize::new)
            .ok_or(IndicatorError::InvalidParameters)
    };
    match kind {
        "sma" => sma(period(0)?),
        "ema" => ema(period(0)?),
        "roc" => roc(period(0)?),
        "macd" => macd(period(0)?, period(1)?, period(2)?),
        "obv" => obv(),
        "bbands" => bbands(
            period(0)?,
            params[1].parse().unwrap(),
            params[2].parse().unwrap(),
            MovingAverage::try_from(params[3].parse::<i64>().unwrap())?,
        ),
        "wma" => wma(period(0)?),
        "trima" => trima(period(0)?),
        "dema" => dema(period(0)?),
        "tema" => tema(period(0)?),
        "hma" => hma(period(0)?),
        "zlema" => zlema(period(0)?),
        "rma" => rma(period(0)?),
        "ma" => {
            let selector = params[1].parse::<i32>().unwrap();
            let average = if selector == i32::MIN {
                MovingAverage::Default
            } else {
                MovingAverage::try_from(i64::from(selector))?
            };
            ma(period(0)?, average)
        }
        _ => panic!("unknown reference indicator {kind}"),
    }
}

fn segments(input: &Columns) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    for (index, valid) in
        (0..input[0].len()).map(|index| (index, input.iter().all(|column| column[index].is_some())))
    {
        if valid {
            match ranges.last_mut() {
                Some(Range { end, .. }) if *end == index => *end += 1,
                _ => ranges.push(index..index + 1),
            }
        }
    }
    ranges
}

fn exact_binary64(token: &str) -> Decimal {
    let (display, bits) = token.split_once('@').unwrap();
    let bits = u64::from_str_radix(bits, 16).unwrap();
    assert_eq!(display.parse::<f64>().unwrap().to_bits(), bits);
    let exponent = ((bits >> 52) & 0x7ff) as i64;
    assert_ne!(exponent, 0x7ff, "reference must be finite");
    let fraction = bits & ((1_u64 << 52) - 1);
    let (mantissa, exponent) = if exponent == 0 {
        (fraction, -1074)
    } else {
        (fraction | (1_u64 << 52), exponent - 1023 - 52)
    };
    let mantissa = if bits >> 63 == 0 {
        BigInt::from(mantissa)
    } else {
        -BigInt::from(mantissa)
    };
    if mantissa == BigInt::from(0) {
        Decimal::from(0)
    } else if exponent >= 0 {
        Decimal::from(mantissa << exponent as usize)
    } else {
        Decimal::new(
            mantissa * BigInt::from(5).pow((-exponent) as u32),
            -exponent,
        )
    }
}

fn half_even_q12(value: &Decimal) -> Decimal {
    let (coefficient, scale) = value.as_bigint_and_exponent();
    if scale <= 12 {
        return value.clone();
    }
    let denominator = BigInt::from(10).pow((scale - 12) as u32);
    let negative = coefficient.sign() == Sign::Minus;
    let magnitude = if negative { -coefficient } else { coefficient };
    let (mut units, remainder) = magnitude.div_rem(&denominator);
    let doubled = remainder * 2;
    if doubled > denominator || (doubled == denominator && units.is_odd()) {
        units += 1;
    }
    Decimal::new(if negative { -units } else { units }, 12)
}

fn aligned_reference(
    input: &Columns,
    reference: &[Vec<&str>],
    lookback: Option<usize>,
    width: usize,
    label: &str,
) -> Columns {
    let ranges = segments(input);
    assert_eq!(reference.len(), ranges.len(), "{label} segments");
    let mut result = vec![vec![None; input[0].len()]; width];
    for (row, segment) in reference.into_iter().zip(ranges) {
        let [start, length, begin, count, expected]: [&str; 5] = row.as_slice().try_into().unwrap();
        let [start, length, begin, count] =
            [start, length, begin, count].map(|n| n.parse::<usize>().unwrap());
        assert_eq!(
            (start, length),
            (segment.start, segment.len()),
            "{label} input range"
        );
        let expected: Vec<_> = expected.split(';').collect();
        assert_eq!(expected.len(), width, "{label} output width");
        if let Some(lookback) = lookback {
            assert_eq!(
                count,
                length.saturating_sub(lookback),
                "{label} value count"
            );
            if count > 0 {
                assert_eq!(begin, lookback, "{label} first value");
            }
        }
        if count == 0 {
            assert!(expected.iter().all(|entry| *entry == "-"), "{label}");
            continue;
        }
        assert_eq!(begin + count, length, "{label} output range");
        for (column, values) in result.iter_mut().zip(expected) {
            let values: Vec<_> = values.split(',').collect();
            assert_eq!(values.len(), count, "{label} values in range");
            for (index, value) in values.into_iter().enumerate() {
                column[start + begin + index] = Some(exact_binary64(value));
            }
        }
    }
    result
}

#[test]
fn pinned_ta_lib_rust_results_match_core_indicator_outputs() {
    verify_reference(CASES, OUTPUTS, false);
}

#[test]
fn pinned_ta_lib_rust_macd_matches_the_shared_reference() {
    verify_reference(MACD_CASES, MACD_OUTPUTS, false);
}

#[test]
fn pinned_ta_lib_rust_moving_averages_match_values_and_lookbacks() {
    verify_reference(MA_CASES, MA_OUTPUTS, true);
}

fn verify_reference(cases: &str, outputs: &str, has_lookback: bool) {
    let mut reference: BTreeMap<&str, Vec<Vec<&str>>> = BTreeMap::new();
    for row in fixture_rows(outputs) {
        reference.entry(row[0]).or_default().push(row[1..].to_vec());
    }
    for row in fixture_rows(cases) {
        let [id, kind, parameters, limits, input]: [&str; 5] = row.try_into().unwrap();
        let input = input_columns(input);
        let rows = reference
            .remove(id)
            .unwrap_or_else(|| panic!("missing reference for {id}"));
        let (lookback, rows) = if has_lookback {
            let (meta, values) = rows.split_first().unwrap();
            let ["Lookback", value] = meta.as_slice() else {
                panic!("{id}: missing official lookback");
            };
            (Some(*value), values)
        } else {
            (None, rows.as_slice())
        };
        let built = indicator(kind, parameters);
        if limits == "-" {
            if has_lookback {
                assert_eq!(lookback, Some("BadParam"), "{id}");
                assert!(rows.is_empty(), "{id}");
            } else {
                assert_eq!(rows, [vec!["BadParam"]], "{id}");
            }
            let error = built
                .and_then(|indicator| indicator.evaluate_vector(&input))
                .unwrap_err();
            let expected = if kind == "obv" {
                IndicatorError::InvalidInputs
            } else if parameters.split(',').next() == Some("100001") {
                IndicatorError::BudgetExceeded
            } else {
                IndicatorError::InvalidParameters
            };
            assert_eq!(error, expected, "{id}");
            continue;
        }
        let indicator = built.unwrap_or_else(|error| panic!("{id} {parameters}: {error:?}"));
        let lookback = lookback
            .map(|value| value.parse::<usize>().unwrap())
            .or_else(|| (kind == "macd").then(|| indicator.minimum_observations() - 1));
        if let Some(lookback) = lookback {
            assert_eq!(
                indicator.minimum_observations(),
                lookback + 1,
                "{id} lookback"
            );
        }
        let labels = match kind {
            "macd" => &["line", "signal", "histogram"][..],
            "bbands" => &["upper", "middle", "lower"][..],
            _ => &["value"][..],
        };
        let limits: Vec<Decimal> = limits.split(',').map(|n| n.parse().unwrap()).collect();
        assert_eq!(limits.len(), labels.len());
        let expected = aligned_reference(&input, rows, lookback, labels.len(), id);
        let batch = indicator
            .evaluate_vector(&input)
            .unwrap_or_else(|e| panic!("{id} {parameters}: {e:?}"));
        assert_eq!(batch.len(), labels.len(), "{id}");
        assert!(
            batch.iter().all(|column| column.len() == input[0].len()),
            "{id}"
        );
        let empty = indicator
            .evaluate_vector(&vec![vec![]; input.len()])
            .unwrap();
        assert_eq!(empty, vec![vec![]; labels.len()], "{id}");
        let all_missing = vec![vec![None; 3]; input.len()];
        assert_eq!(
            indicator.evaluate_vector(&all_missing).unwrap(),
            vec![vec![None; 3]; labels.len()],
            "{id} all-missing input",
        );

        let len = input[0].len();
        let first = indicator.minimum_observations().min(len);
        let mut cuts = vec![0, first - 1, first, len / 2];
        cuts.sort_unstable();
        cuts.dedup();
        if len <= 512 {
            for &cut in &cuts {
                let prefix: Columns = input.iter().map(|column| column[..cut].to_vec()).collect();
                let actual = indicator.evaluate_vector(&prefix).unwrap();
                for (column, (prefix, full)) in actual.iter().zip(&batch).enumerate() {
                    assert_eq!(prefix, &full[..cut], "{id} prefix {cut}, column {column}");
                }
            }
        } else {
            cuts = vec![len / 2];
        }
        let mut continuous = indicator.event_stream().unwrap();
        let mut restored = Vec::with_capacity(cuts.len());
        for index in 0..len {
            if cuts.contains(&index) {
                let mut resumed = indicator.event_stream().unwrap();
                resumed.restore_state(continuous.capture_state()).unwrap();
                restored.push((index, resumed));
            }
            let event: Vec<_> = input.iter().map(|column| column[index].clone()).collect();
            let live = continuous
                .step(&event)
                .unwrap_or_else(|e| panic!("{id} {parameters} row {index}: {e:?}"));
            assert_eq!(live.len(), labels.len(), "{id} row {index}");
            for (cut, resumed) in &mut restored {
                assert_eq!(
                    resumed.step(&event).unwrap(),
                    live,
                    "{id} {parameters} restored at {cut}, row {index}"
                );
            }
            for (column, label) in labels.iter().enumerate() {
                let actual = &batch[column][index];
                let reference = &expected[column][index];
                let limit = &limits[column];
                let detail = || {
                    format!(
                        "{id} ({kind} {parameters}) row {index} {label}: Rust {reference:?}, vector {actual:?}, event {:?}, limit {limit}",
                        live[column]
                    )
                };
                assert_eq!(&live[column], actual, "{}", detail());
                match (actual, reference) {
                    (None, None) => {}
                    (Some(a), Some(r)) if limit == &0 => {
                        assert_eq!(a, &half_even_q12(r), "{}", detail());
                    }
                    (Some(a), Some(r)) => {
                        assert!((a - r).abs() <= *limit, "{}", detail());
                    }
                    _ => panic!("{}", detail()),
                }
            }
        }
    }
    assert!(
        reference.is_empty(),
        "unused reference rows: {:?}",
        reference.keys()
    );
}
