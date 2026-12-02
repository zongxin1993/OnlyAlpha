use crate::factor_expr::FactorParameter::{Decimal as ExactDecimal, Integer};
use crate::factor_expr::{FactorBindingRequest, FactorParameter};
use std::collections::BTreeSet;

use bigdecimal::{BigDecimal as Decimal, RoundingMode};

use crate::factor_expr::{BoundFactorGroup, FactorGroup};
use crate::talib_case_support::{Cell, Inputs, check_modes, inputs, official, row, rows};

const GROUP: &str = include_str!("../../../../examples/tb-lib/indicator/kc.group.json");
const MEMBERS: [(&str, &str); 3] = [
    (
        "kc_upper.json",
        include_str!("../../../../examples/tb-lib/indicator/kc_upper.json"),
    ),
    (
        "kc_middle.json",
        include_str!("../../../../examples/tb-lib/indicator/kc_middle.json"),
    ),
    (
        "kc_lower.json",
        include_str!("../../../../examples/tb-lib/indicator/kc_lower.json"),
    ),
];
const TRANGE: &str = include_str!("../../../../examples/tb-lib/indicator/trange.json");
const CASES: &str = include_str!("../../../../test-data/ta-lib-0.8.3/kc/cases.tsv");
const OUTPUTS: &str = include_str!("../../../../test-data/ta-lib-0.8.3/kc/outputs.tsv");
const FIELDS: &[&str] = &["high", "low", "close"];

fn bind(
    ema: Option<FactorParameter>,
    atr: Option<FactorParameter>,
    multiplier: Option<FactorParameter>,
) -> crate::Result<BoundFactorGroup> {
    let group = FactorGroup::from_json("kc.group.json", GROUP, &MEMBERS)?;
    let parameters: _ = [
        ("ema_period", ema),
        ("atr_period", atr),
        ("multiplier", multiplier),
    ]
    .into_iter()
    .filter_map(|(name, value)| Some((name.to_owned(), value?)))
    .collect();
    let request = FactorBindingRequest::group("onlyalpha.talib.indicators", "1", "kc");
    let request = request.with_parameters(parameters);
    let allowed: BTreeSet<_> = FIELDS.iter().copied().map(str::to_owned).collect();
    group.bind_with_dependencies(&request, &[("trange.json", TRANGE)], Some(&allowed))
}

fn expected(input: &Inputs, ema: usize, atr: usize, multiplier: &Decimal) -> [Vec<Cell>; 3] {
    let high = &input["high"];
    let low = &input["low"];
    let close = &input["close"];
    let typical: Vec<_> = (0..high.len())
        .map(|i| Some((high[i].as_ref()? + low[i].as_ref()? + close[i].as_ref()?) / 3))
        .collect();
    let ranges: Vec<_> = (0..high.len())
        .map(|i| {
            let (h, l) = (high[i].as_ref()?, low[i].as_ref()?);
            let prev = close.get(i.checked_sub(1)?)?.as_ref()?;
            Some((h - l).max((h - prev).abs()).max((l - prev).abs()))
        })
        .collect();
    let mut outputs = std::array::from_fn(|_| vec![None; high.len()]);
    let mut typical_count = 0;
    let mut range_count = 0;
    let mut state: Option<(Decimal, Decimal)> = None;
    let n = Decimal::from(ema as u64);
    let a = Decimal::from(atr as u64);
    for i in 0..typical.len() {
        typical_count = if typical[i].is_some() {
            typical_count + 1
        } else {
            0
        };
        range_count = if ranges[i].is_some() {
            range_count + 1
        } else {
            0
        };
        if typical_count < ema || range_count < atr {
            state = None;
            continue;
        }
        let value = typical[i].as_ref().unwrap();
        let (centre, range) = if let Some((centre, range)) = &state {
            (
                ((&n - 1) * centre + 2 * value) / (&n + 1),
                ((&a - 1) * range + ranges[i].as_ref().unwrap()) / &a,
            )
        } else {
            let mean = |values: &[Cell], period| {
                values[i + 1 - period..=i]
                    .iter()
                    .map(|cell| cell.as_ref().unwrap())
                    .sum::<Decimal>()
                    / Decimal::from(period as u64)
            };
            (mean(&typical, ema), mean(&ranges, atr))
        };
        let width = &range * multiplier;
        for (output, value) in
            outputs
                .iter_mut()
                .zip([&centre + &width, centre.clone(), &centre - &width])
        {
            output[i] = Some(value.with_scale_round(12, RoundingMode::HalfEven));
        }
        state = Some((centre, range));
    }
    outputs
}

fn check_reference_cases(selected: impl Fn(&str) -> bool) {
    let cases: Vec<_> = rows(CASES).collect();
    let outputs: Vec<_> = rows(OUTPUTS).collect();
    assert_eq!(cases.len(), 22);
    assert_eq!(cases.len(), outputs.len());
    for (case, output) in cases.into_iter().zip(outputs) {
        let [id, ema, atr, multiplier, start, data]: [&str; 6] =
            case.split('\t').collect::<Vec<_>>().try_into().unwrap();
        let fields: Vec<_> = output.split('\t').collect();
        assert_eq!(fields[0], id);
        if !selected(id) {
            continue;
        }
        let ema = ema.parse::<usize>().ok();
        let atr = atr.parse::<usize>().ok();
        if id.ends_with("_endpoint") || id.ends_with("_adjacent_outside") {
            let decimal: Decimal = multiplier.parse().unwrap();
            let float: f64 = multiplier.parse().unwrap();
            assert_eq!(decimal, Decimal::try_from(float).unwrap(), "{id}");
            let upper: f64 = 3e37;
            let expected_bits = upper.to_bits() + u64::from(id.ends_with("_adjacent_outside"));
            assert_eq!(float.abs().to_bits(), expected_bits, "{id}");
        }
        let bound = bind(
            ema.map(|period| Integer(period as u64)),
            atr.map(|period| Integer(period as u64)),
            (multiplier != "-").then(|| ExactDecimal(multiplier.parse().unwrap())),
        );
        if fields[1] == "BadParam" {
            assert!(bound.is_err(), "{id}");
            continue;
        }
        let group = bound.unwrap();
        let (ema, atr) = (ema.unwrap_or(20), atr.unwrap_or(10));
        let multiplier: Decimal = if multiplier == "-" {
            2.into()
        } else {
            multiplier.parse().unwrap()
        };
        let lookback = (ema - 1).max(atr);
        let start: usize = start.parse().unwrap();
        assert_eq!(fields[1].parse::<usize>().unwrap(), lookback);
        let begin: usize = fields[2].parse().unwrap();
        let count: usize = fields[3].parse().unwrap();
        assert_eq!(
            begin,
            if count == 0 { 0 } else { start.max(lookback) },
            "{id}"
        );
        let input = inputs(FIELDS, data, start.saturating_sub(lookback));
        assert_eq!(count, input["high"].len().saturating_sub(lookback), "{id}");
        let expected = expected(&input, ema, atr, &multiplier);
        let reference: Vec<_> = if count == 0 {
            assert_eq!(fields[4], "-");
            vec!["-"; 3]
        } else {
            fields[4].split(';').collect()
        };
        assert_eq!(reference.len(), 3);
        for (index, ((member, reference), expected)) in group
            .members()
            .iter()
            .zip(reference)
            .zip(expected)
            .enumerate()
        {
            assert_eq!(member.name(), MEMBERS[index].0.trim_end_matches(".json"));
            assert!(member.description().contains("肯特纳通道"));
            let expr = member.expr();
            assert_eq!(expr.minimum_observations(), lookback + 1);
            let reference = official(reference, count);
            if id == "kc_public_overflow" && index != 1 {
                let error = "FACTOR_EXPR_NUMERIC_FAILURE";
                assert!(reference[0].as_ref().unwrap().abs() > 10_000_000_000_000_000_i64);
                assert_eq!(expr.evaluate_vector(&input).unwrap_err().to_string(), error);
                assert_eq!(
                    expr.evaluate_panel(std::slice::from_ref(&input))
                        .unwrap_err()
                        .to_string(),
                    error
                );
                let mut live = expr.event_executor().unwrap();
                assert_eq!(live.step(&row(&input, 0)).unwrap(), None);
                assert_eq!(live.step(&row(&input, 1)).unwrap(), None);
                let checkpoint = live.capture_state().to_record();
                assert_eq!(live.step(&row(&input, 2)).unwrap_err().to_string(), error);
                assert_eq!(live.capture_state().to_record(), checkpoint);
                assert_eq!(live.step(&row(&input, 3)).unwrap(), Some(8.into()));
                continue;
            }
            let tolerance: Decimal = "8e-13".parse().unwrap();
            for (i, (wire, decimal)) in reference
                .iter()
                .zip(expected.iter().skip(lookback))
                .enumerate()
            {
                if matches!(id, "kc_missing" | "kc_close_gap") && i > 0 {
                    assert!(wire.is_none());
                    let resume = if id == "kc_missing" { 7 } else { 8 };
                    assert_eq!(decimal.is_some(), i + lookback >= resume, "{id}");
                } else {
                    assert!(
                        (wire.as_ref().unwrap() - decimal.as_ref().unwrap()).abs() <= tolerance,
                        "{id} member {index} index {}",
                        i + lookback
                    );
                }
            }
            check_modes(expr, id, &input, &expected, lookback);
        }
    }
}

#[test]
fn keltner_channels_match_the_three_outputs_with_a_common_seed_bar() {
    check_reference_cases(|id| !matches!(id, "kc_ema_maximum" | "kc_atr_maximum"));
}

#[test]
fn keltner_channels_accept_the_maximum_ema_period() {
    check_reference_cases(|id| id == "kc_ema_maximum");
}

#[test]
fn keltner_channels_accept_the_maximum_atr_period() {
    check_reference_cases(|id| id == "kc_atr_maximum");
}

#[test]
fn keltner_channels_bind_default_and_overridden_parameters() {
    let defaults = bind(None, None, None).unwrap();
    let explicit = bind(
        Some(Integer(20)),
        Some(Integer(10)),
        Some(ExactDecimal("2".parse().unwrap())),
    )
    .unwrap();
    let override_group = bind(
        Some(Integer(3)),
        Some(Integer(2)),
        Some(ExactDecimal("-2".parse().unwrap())),
    )
    .unwrap();
    for ((default, explicit), changed) in defaults
        .members()
        .iter()
        .zip(explicit.members())
        .zip(override_group.members())
    {
        assert_eq!(default.expr().fingerprint(), explicit.expr().fingerprint());
        assert_ne!(default.expr().fingerprint(), changed.expr().fingerprint());
        let state = default.expr().event_executor().unwrap().capture_state();
        assert!(
            changed
                .expr()
                .event_executor()
                .unwrap()
                .restore_state(state)
                .is_err()
        );
    }
    assert!(bind(Some(ExactDecimal("2.5".parse().unwrap())), None, None).is_err());
    assert!(bind(None, None, Some(Integer(2))).is_err());
}
