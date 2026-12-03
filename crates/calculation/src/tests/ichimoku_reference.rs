use crate::factor_expr::FactorParameter::{Decimal as ExactDecimal, Integer};
use crate::factor_expr::{FactorBindingRequest, FactorParameter};
use std::collections::BTreeSet;

use bigdecimal::BigDecimal as Decimal;

use crate::factor_expr::{BoundFactorGroup, FactorGroup};
use crate::talib_case_support::{Cell, Inputs, check_modes, inputs, official, row, rows};

const GROUP: &str = include_str!("../../../../examples/tb-lib/indicator/ichimoku.group.json");
const MEMBERS: [(&str, &str); 4] = [
    (
        "ichimoku_tenkan.json",
        include_str!("../../../../examples/tb-lib/indicator/ichimoku_tenkan.json"),
    ),
    (
        "ichimoku_kijun.json",
        include_str!("../../../../examples/tb-lib/indicator/ichimoku_kijun.json"),
    ),
    (
        "ichimoku_senkou_a.json",
        include_str!("../../../../examples/tb-lib/indicator/ichimoku_senkou_a.json"),
    ),
    (
        "ichimoku_senkou_b.json",
        include_str!("../../../../examples/tb-lib/indicator/ichimoku_senkou_b.json"),
    ),
];
const CASES: &str = include_str!("../../../../test-data/ta-lib-0.8.3/ichimoku/cases.tsv");
const OUTPUTS: &str = include_str!("../../../../test-data/ta-lib-0.8.3/ichimoku/outputs.tsv");
const PARAMETERS: [&str; 3] = ["tenkan_period", "kijun_period", "senkou_b_period"];
const DEFAULTS: [usize; 3] = [9, 26, 52];
const FIELDS: &[&str] = &["high", "low"];

fn bind(periods: [Option<FactorParameter>; 3]) -> crate::Result<BoundFactorGroup> {
    let group = FactorGroup::from_json("ichimoku.group.json", GROUP, &MEMBERS)?;
    let request = FactorBindingRequest::group("onlyalpha.talib.indicators", "1", "ichimoku");
    let overrides: _ = PARAMETERS
        .into_iter()
        .zip(periods)
        .filter_map(|(name, value)| Some((name.to_owned(), value?)))
        .collect();
    let request = request.with_parameters(overrides);
    let allowed: BTreeSet<_> = FIELDS.iter().copied().map(str::to_owned).collect();
    group.bind_with_allowed_fields(&request, &allowed)
}

fn expected(input: &Inputs, periods: [usize; 3]) -> [Vec<Cell>; 4] {
    let high = &input["high"];
    let low = &input["low"];
    let longest = periods.into_iter().max().unwrap();
    let mut result = std::array::from_fn(|_| vec![None; high.len()]);
    for i in longest - 1..high.len() {
        let start = i + 1 - longest;
        if high[start..=i]
            .iter()
            .chain(&low[start..=i])
            .any(Option::is_none)
        {
            continue;
        }
        let midpoint = |period| {
            let start = i + 1 - period;
            let maximum = high[start..=i].iter().flatten().max().unwrap();
            let minimum = low[start..=i].iter().flatten().min().unwrap();
            (maximum + minimum) / 2
        };
        let [tenkan, kijun, senkou_b]: [Decimal; 3] = periods.map(midpoint);
        result[2][i] = Some((&tenkan + &kijun) / 2);
        result[0][i] = Some(tenkan);
        result[1][i] = Some(kijun);
        result[3][i] = Some(senkou_b);
    }
    result
}

#[test]
fn ichimoku_matches_four_official_outputs_and_keeps_shifts_on_the_display_axis() {
    let cases: Vec<_> = rows(CASES).collect();
    let outputs: Vec<_> = rows(OUTPUTS).collect();
    assert_eq!(cases.len(), 16);
    assert_eq!(cases.len(), outputs.len());
    for (case, output) in cases.into_iter().zip(outputs) {
        let [id, tenkan, kijun, senkou, start, data]: [&str; 6] =
            case.split('\t').collect::<Vec<_>>().try_into().unwrap();
        let fields: Vec<_> = output.split('\t').collect();
        assert_eq!(fields[0], id);
        let overrides = [tenkan, kijun, senkou].map(|text| text.parse::<usize>().ok());
        let bound = bind(overrides.map(|period| period.map(|period| Integer(period as u64))));
        if fields[1] == "BadParam" {
            assert!(bound.is_err(), "{id}");
            continue;
        }
        let group = bound.unwrap();
        let periods = std::array::from_fn(|i| overrides[i].unwrap_or(DEFAULTS[i]));
        let longest = periods.into_iter().max().unwrap();
        let lookback = longest - 1;
        let start: usize = start.parse().unwrap();
        assert_eq!(fields[1].parse::<usize>().unwrap(), lookback);
        let begin: usize = fields[2].parse().unwrap();
        let count: usize = fields[3].parse().unwrap();
        assert_eq!(
            begin,
            if count == 0 { 0 } else { start.max(lookback) },
            "{id}"
        );
        let shifts: Vec<i32> = fields[4]
            .split(',')
            .map(|shift| shift.parse().unwrap())
            .collect();
        assert_eq!(shifts, [0, 0, periods[1] as i32, periods[1] as i32]);
        let input = inputs(FIELDS, data, start.saturating_sub(lookback));
        assert_eq!(count, input["high"].len().saturating_sub(lookback), "{id}");
        let expected = expected(&input, periods);
        let reference: Vec<_> = if count == 0 {
            assert_eq!(fields[5], "-");
            vec!["-"; 4]
        } else {
            fields[5].split(';').collect()
        };
        assert_eq!(reference.len(), 4);
        for (index, ((member, reference), expected)) in group
            .members()
            .iter()
            .zip(reference)
            .zip(expected)
            .enumerate()
        {
            assert_eq!(member.name(), MEMBERS[index].0.trim_end_matches(".json"));
            assert!(member.description().contains("一目均衡表"));
            assert_eq!(
                member.description().contains("图表按基准周期向前绘制"),
                index >= 2
            );
            let expr = member.expr();
            assert_eq!(expr.minimum_observations(), longest);
            assert_eq!(expr.resource_budget().max_lookahead, 0);
            let reference = official(reference, count);
            if id == "ichimoku_missing" {
                assert!(expected[4..8].iter().all(Option::is_none));
                assert!(reference.iter().all(Option::is_some));
                assert_eq!(expected[3], reference[0]);
                assert_eq!(expected[8..], reference[5..]);
            } else {
                assert_eq!(
                    reference,
                    expected[lookback.min(expected.len())..],
                    "{id} member {index}"
                );
            }
            if id == "ichimoku_overflow" {
                let error = "FACTOR_EXPR_NUMERIC_FAILURE";
                assert_eq!(expr.evaluate_vector(&input).unwrap_err().to_string(), error);
                assert_eq!(
                    expr.evaluate_panel(std::slice::from_ref(&input))
                        .unwrap_err()
                        .to_string(),
                    error
                );
                let mut live = expr.event_executor().unwrap();
                assert_eq!(live.step(&row(&input, 0)).unwrap(), None);
                let before = live.capture_state().to_record();
                assert_eq!(live.step(&row(&input, 1)).unwrap_err().to_string(), error);
                assert_eq!(live.capture_state().to_record(), before);
                assert_eq!(live.step(&row(&input, 2)).unwrap(), Some(8.into()));
            } else {
                check_modes(expr, member.name(), &input, &expected, lookback);
            }
        }
    }
}

#[test]
fn ichimoku_freezes_three_shared_periods_for_each_signal() {
    let defaults = bind([None, None, None]).unwrap();
    let explicit = bind(DEFAULTS.map(|period| Some(Integer(period as u64)))).unwrap();
    let changed = bind([None, Some(Integer(25)), None]).unwrap();
    for ((default, explicit), changed) in defaults
        .members()
        .iter()
        .zip(explicit.members())
        .zip(changed.members())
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
    assert!(bind([Some(ExactDecimal("2.5".parse().unwrap())), None, None]).is_err());
    assert!(bind([None, Some(ExactDecimal("26".parse().unwrap())), None]).is_err());
}
