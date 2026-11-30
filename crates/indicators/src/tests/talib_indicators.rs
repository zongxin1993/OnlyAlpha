use std::num::NonZeroUsize;

use crate::{Columns, ComposedIndicator, Decimal, MovingAverage, bbands, ema, macd, obv, roc, sma};

fn period(value: usize) -> NonZeroUsize {
    NonZeroUsize::new(value).unwrap()
}

fn column(values: &[i32]) -> Vec<Option<Decimal>> {
    values
        .iter()
        .map(|value| Some(Decimal::from(*value)))
        .collect()
}

fn assert_modes(indicator: ComposedIndicator, input: Columns, expected: Columns) {
    assert_eq!(indicator.evaluate_vector(&input).unwrap(), expected);
    let mut event = indicator.event_stream().unwrap();
    for index in 0..input[0].len() {
        let row: Vec<_> = input.iter().map(|column| column[index].clone()).collect();
        let output: Vec<_> = expected
            .iter()
            .map(|column| column[index].clone())
            .collect();
        assert_eq!(event.step(&row).unwrap(), output, "event {index}");
    }
}

#[test]
fn ema_uses_a_full_window_to_seed_and_restarts_after_a_gap() {
    let mut input = column(&[1, 3, 5]);
    input.push(None);
    input.extend(column(&[4, 8]));
    let mut expected = vec![None];
    expected.extend(column(&[2, 4]));
    expected.extend([None, None, Some(Decimal::from(6))]);
    assert_modes(ema(period(2)).unwrap(), vec![input], vec![expected]);
    assert_modes(
        ema(period(3)).unwrap(),
        vec![column(&[10, 14, 10, 18])],
        vec![vec![
            None,
            None,
            Some("11.333333333333".parse().unwrap()),
            Some("14.666666666667".parse().unwrap()),
        ]],
    );
}

#[test]
fn unit_period_ema_quantizes_the_current_value_directly_after_restore() {
    let indicator = ema(period(1)).unwrap();
    let large: Decimal = "9000000000000000.000000000001".parse().unwrap();
    let half_quantum: Decimal = "0.0000000000005".parse().unwrap();
    assert_modes(
        indicator.clone(),
        vec![vec![Some(large.clone()), Some(half_quantum.clone())]],
        vec![vec![Some(large.clone()), Some(0.into())]],
    );
    let mut live = indicator.event_stream().unwrap();
    live.step(&[Some(large)]).unwrap();
    let mut restored = indicator.event_stream().unwrap();
    restored.restore_state(live.capture_state()).unwrap();
    assert_eq!(
        restored.step(&[Some(half_quantum)]).unwrap(),
        vec![Some(0.into())]
    );
}

#[test]
fn roc_is_a_percent_and_zero_lagged_price_returns_zero() {
    let mut expected = vec![None];
    expected.extend(column(&[10, -100, 0]));
    assert_modes(
        roc(period(1)).unwrap(),
        vec![column(&[100, 110, 0, 10])],
        vec![expected],
    );
}

#[test]
fn roc_uses_the_lagged_decimal_before_output_quantization() {
    let source =
        ["0.0000000000001", "0.0000000000002"].map(|value| Some(value.parse::<Decimal>().unwrap()));
    assert_modes(
        roc(period(1)).unwrap(),
        vec![source.to_vec()],
        vec![vec![None, Some(100.into())]],
    );
}

#[test]
fn macd_seeds_fast_and_slow_on_the_same_bar() {
    // At index 2 the fast seed is (20+13)/2, and the slow seed is (10+20+13)/3.
    let line: Decimal = "2.166666666667".parse().unwrap();
    assert_modes(
        macd(period(3), period(2), period(1)).unwrap(),
        vec![column(&[10, 20, 13, 10])],
        vec![
            vec![None, None, Some(line.clone()), Some(0.into())],
            vec![None, None, Some(line), Some(0.into())],
            vec![None, None, Some(0.into()), Some(0.into())],
        ],
    );
    let difference: Decimal = "0.166666666667".parse().unwrap();
    let seed: Decimal = "2.166666666667".parse().unwrap();
    let line = vec![None, None, Some(seed), Some(difference)];
    assert_modes(
        macd(period(2), period(3), period(1)).unwrap(),
        vec![column(&[10, 20, 13, 11])],
        vec![
            line.clone(),
            line,
            vec![None, None, Some(0.into()), Some(0.into())],
        ],
    );
}

#[test]
fn bbands_scales_standard_deviation_before_quantizing_offsets() {
    let multiplier: Decimal = "1e15".parse().unwrap();
    let indicator = bbands(
        period(2),
        multiplier.clone(),
        multiplier,
        MovingAverage::Sma,
    )
    .unwrap();
    let decimal = |text: &str| Some(text.parse::<Decimal>().unwrap());
    assert_modes(
        indicator,
        vec![vec![decimal("0"), decimal("1.000000000001")]],
        vec![
            vec![None, decimal("500000000000500.5")],
            vec![None, decimal("0.5")],
            vec![None, decimal("-500000000000499.5")],
        ],
    );
    assert_modes(
        bbands(period(2), (-5).into(), 5.into(), MovingAverage::Sma).unwrap(),
        vec![vec![decimal("4e15"), decimal("8e15")]],
        vec![
            vec![None, decimal("-4e15")],
            vec![None, decimal("6e15")],
            vec![None, decimal("-4e15")],
        ],
    );
}

#[test]
fn bbands_validates_external_and_working_decimals_at_their_own_boundaries() {
    use crate::IndicatorError;
    let decimal = |text: &str| Some(text.parse::<Decimal>().unwrap());
    let indicator = bbands(
        period(2),
        "-1e-1024".parse().unwrap(),
        2.into(),
        MovingAverage::Sma,
    )
    .unwrap();
    assert_modes(
        indicator.clone(),
        vec![column(&[1, 2, 3])],
        vec![
            vec![None, decimal("1.5"), decimal("2.5")],
            vec![None, decimal("1.5"), decimal("2.5")],
            vec![None, decimal("0.5"), decimal("1.5")],
        ],
    );
    let mut live = indicator.event_stream().unwrap();
    for value in column(&[1, 2]) {
        live.step(&[value]).unwrap();
    }
    let mut restored = indicator.event_stream().unwrap();
    restored.restore_state(live.capture_state()).unwrap();
    assert_eq!(
        restored.step(&[Some(3.into())]).unwrap(),
        live.step(&[Some(3.into())]).unwrap()
    );

    let normal = bbands(period(2), 2.into(), 3.into(), MovingAverage::Sma).unwrap();
    assert_modes(
        normal.clone(),
        vec![vec![decimal("0"), decimal("1e-1024")]],
        vec![vec![None, decimal("0")]; 3],
    );
    let outside = decimal("1e-1025");
    assert_eq!(
        normal.evaluate_vector(&[vec![outside.clone()]]),
        Err(IndicatorError::BudgetExceeded)
    );
    let mut event = normal.event_stream().unwrap();
    assert_eq!(event.step(&[outside]), Err(IndicatorError::BudgetExceeded));
    assert_eq!(event.step_count(), 0);
}

#[test]
fn kama_efficiency_ratio_distinguishes_small_changes_from_a_flat_window() {
    let decimal = |text: &str| Some(text.parse().unwrap());
    let prices = [
        "0",
        "3",
        "6",
        "6.000000000000227373675443232059478759765625",
        "6",
    ];
    let output = vec![
        None,
        None,
        decimal("4.333333333333"),
        decimal("5.074074074074"),
        // The last two moves are each 2^-42, with zero net change.
        // The efficiency ratio is 0 and the squared gain is (2/31)^2.
        decimal("5.077928084172"),
    ];
    assert_modes(
        bbands(period(2), 0.into(), 0.into(), MovingAverage::Kama).unwrap(),
        vec![prices.into_iter().map(decimal).collect()],
        vec![output; 3],
    );
}

#[test]
fn vector_budget_counts_intermediate_columns_without_blocking_event_steps() {
    use crate::IndicatorError;
    let indicator = bbands(period(3), 2.into(), 3.into(), MovingAverage::T3).unwrap();
    let input = vec![vec![None; 100_000]];
    assert_eq!(
        indicator.evaluate_vector(&input),
        Err(IndicatorError::BudgetExceeded)
    );

    let mut event = indicator.event_stream().unwrap();
    for row in 0..indicator.minimum_observations() {
        let expected = if row + 1 == indicator.minimum_observations() {
            vec![Some(1.into()); 3]
        } else {
            vec![None; 3]
        };
        assert_eq!(event.step(&[Some(1.into())]).unwrap(), expected);
    }
}

#[test]
fn macd_waits_for_signal_seed_and_accepts_equal_periods() {
    let input = vec![column(&[6, 12, 9, 6])];
    let decimal = |text: &str| Some(text.parse::<Decimal>().unwrap());
    assert_modes(
        macd(period(2), period(3), period(2)).unwrap(),
        input.clone(),
        vec![
            vec![None, None, None, decimal("0")],
            vec![None, None, None, decimal("0.75")],
            vec![None, None, None, decimal("-0.75")],
        ],
    );
    assert_modes(
        macd(period(2), period(2), period(1)).unwrap(),
        input,
        vec![vec![None, decimal("0"), decimal("0"), decimal("0")]; 3],
    );
}

#[test]
fn obv_starts_at_first_volume_and_flat_price_keeps_the_balance() {
    assert_modes(
        obv().unwrap(),
        vec![column(&[10, 12, 12, 11]), column(&[5, 7, 11, 13])],
        vec![column(&[5, 12, 12, -1])],
    );
}

#[test]
fn sma_accepts_the_first_complete_large_window() {
    for length in [10_000, 100_000] {
        let indicator = sma(period(length)).unwrap();
        let input = vec![Some(Decimal::from(1)); length];
        let mut output = vec![None; length];
        output[length - 1] = Some(Decimal::from(1));
        assert_modes(indicator, vec![input], vec![output]);
    }
}

#[test]
fn bbands_outputs_upper_middle_lower_and_accepts_signed_multipliers() {
    assert_modes(
        bbands(period(2), 2.into(), 3.into(), MovingAverage::Sma).unwrap(),
        vec![column(&[1, 3])],
        vec![
            vec![None, Some(4.into())],
            vec![None, Some(2.into())],
            vec![None, Some((-1).into())],
        ],
    );
    assert_modes(
        bbands(period(2), (-2).into(), 3.into(), MovingAverage::Sma).unwrap(),
        vec![column(&[1, 3])],
        vec![
            vec![None, Some(0.into())],
            vec![None, Some(2.into())],
            vec![None, Some((-1).into())],
        ],
    );
    assert!(bbands(period(1), 2.into(), 2.into(), MovingAverage::Sma).is_err());
}

#[test]
fn all_bbands_averages_have_independent_first_values_and_precise_mode_agreement() {
    use MovingAverage::*;
    let ramp: Vec<_> = (1..=42).collect();
    let phase_prices = [
        10, 28, 17, 35, 24, 42, 31, 13, 31, 20, 38, 27, 16, 34, 16, 34, 23, 41, 30, 19, 37, 19, 37,
        26, 15, 33, 22, 40, 22, 11, 29, 18, 36, 25, 43, 25, 14, 32, 21, 39, 28, 17,
    ];
    let cases: [(MovingAverage, usize, &[i32], usize, &str); 18] = [
        (Sma, 3, &ramp, 2, "2"),
        (Default, 3, &ramp, 2, "2"),
        (Ema, 3, &ramp, 2, "2"),
        (Wma, 3, &ramp, 2, "2.333333333"),
        (Dema, 3, &ramp, 4, "5"),
        (Tema, 3, &ramp, 6, "7"),
        (Trima, 4, &ramp, 3, "2.5"),
        (Kama, 2, &[1, 2, 3, 3, 3], 2, "2.444444444"),
        (Mama, 33, &phase_prices, 32, "18.935954161"),
        (Mama, 34, &phase_prices, 33, "19.239156453"),
        (Mama, 35, &phase_prices, 34, "31.119578227"),
        (T3, 3, &ramp, 12, "12.1"),
        (Hma, 3, &ramp, 2, "3.666666667"),
        (Disabled, 3, &ramp, 2, "3"),
        (Zlema, 3, &ramp, 3, "4"),
        (Rma, 3, &ramp, 2, "2"),
        (Vidya, 3, &[1, 3, 2, 2, 2], 2, "2"),
        (Alma, 2, &[1, 3, 4, 2], 1, "1.021973885"),
    ];
    for (average, n, prices, first, reference) in cases {
        let indicator = bbands(period(n), 2.into(), 3.into(), average).unwrap();
        let input = vec![column(prices)];
        let expected = indicator.evaluate_vector(&input).unwrap();
        assert_eq!(indicator.minimum_observations(), first + 1, "{average:?}");
        assert!(
            expected
                .iter()
                .all(|row| row[..first].iter().all(Option::is_none))
        );
        // The upstream floating reference is rounded to nine places. OnlyAlpha
        // vector and event results below must still agree at all twelve places.
        let middle = expected[1][first].as_ref().unwrap();
        let reference: Decimal = reference.parse().unwrap();
        let half_reference_quantum: Decimal = "0.0000000005".parse().unwrap();
        assert!(
            (middle - &reference).abs() <= half_reference_quantum,
            "{average:?} {middle} != {reference}"
        );
        if average == Kama {
            let flat = expected[1][4].as_ref().unwrap();
            let reference: Decimal = "2.828532236".parse().unwrap();
            assert!((flat - reference).abs() <= half_reference_quantum);
        }
        assert_modes(indicator.clone(), input.clone(), expected.clone());
        let mut before = indicator.event_stream().unwrap();
        let cut = prices.len() / 2;
        for value in &input[0][..cut] {
            before.step(&[value.clone()]).unwrap();
        }
        let mut restored = indicator.event_stream().unwrap();
        restored.restore_state(before.capture_state()).unwrap();
        for index in cut..prices.len() {
            let output = restored.step(&[input[0][index].clone()]).unwrap();
            assert_eq!(
                output,
                expected
                    .iter()
                    .map(|row| row[index].clone())
                    .collect::<Vec<_>>(),
                "{average:?}"
            );
        }
    }
}

#[test]
fn different_bbands_parameters_cannot_restore_a_same_shape_checkpoint() {
    let first = bbands(period(2), 2.into(), 3.into(), MovingAverage::Sma).unwrap();
    let second = bbands(period(2), 2.into(), 4.into(), MovingAverage::Sma).unwrap();
    let mut source = first.event_stream().unwrap();
    source.step(&[Some(1.into())]).unwrap();
    let mut target = second.event_stream().unwrap();
    let empty = target.capture_state();
    assert!(target.restore_state(source.capture_state()).is_err());
    assert_eq!(target.capture_state(), empty);
    assert_eq!(target.step(&[Some(1.into())]).unwrap(), vec![None; 3]);
}

#[test]
fn high_window_bbands_and_macd_vector_prewarm_stays_inside_work_budget() {
    let n = period(10_000);
    let input = vec![vec![Some(Decimal::from(1)); n.get()]];
    let bbands = bbands(n, 2.into(), 2.into(), MovingAverage::Sma).unwrap();
    let macd = macd(period(2), n, period(1)).unwrap();
    for (indicator, value) in [(bbands, Decimal::from(1)), (macd, Decimal::from(0))] {
        let mut expected = vec![vec![None; n.get()]; 3];
        for row in &mut expected {
            row[n.get() - 1] = Some(value.clone());
        }
        assert_modes(indicator, input.clone(), expected);
    }
}
