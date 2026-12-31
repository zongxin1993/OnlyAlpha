use std::num::NonZeroUsize;

use crate::algebra::{
    Decimal, Error, Kernel, MAX_WINDOW, MAX_WINDOW_WORK, Operator, Parameters, Stream,
};
use crate::execution::{EventKernel, VectorKernel};

type Cell = Option<Decimal>;

fn values(raw: &str) -> Vec<Cell> {
    raw.split_whitespace()
        .map(|value| (value != "_").then(|| value.parse().unwrap()))
        .collect()
}

fn kernel(operator: Operator, n: usize) -> Kernel {
    Kernel::new(
        operator,
        Parameters {
            period: NonZeroUsize::new(n),
            ..Default::default()
        },
    )
    .unwrap()
}

fn certify(kernel: Kernel, raw: &[&str], reference: &str) {
    let columns: Vec<_> = raw.iter().map(|raw| values(raw)).collect();
    let reference = values(reference);
    assert_eq!(
        VectorKernel::evaluate(&kernel, &columns).unwrap(),
        reference,
        "{:?}",
        kernel.operator()
    );
    for split in 0..reference.len() {
        let prefix = columns
            .iter()
            .map(|column| column[..split].to_vec())
            .collect::<Vec<_>>();
        assert_eq!(
            VectorKernel::evaluate(&kernel, &prefix).unwrap(),
            reference[..split]
        );
        let mut stream = Stream::new(kernel.clone()).unwrap();
        for index in 0..reference.len() {
            if index == split {
                let saved = EventKernel::capture_state(&stream);
                stream = Stream::new(kernel.clone()).unwrap();
                EventKernel::restore_state(&mut stream, saved).unwrap();
                stream.validate_step_count(index as u64).unwrap();
            }
            let row = columns
                .iter()
                .map(|column| column[index].clone())
                .collect::<Vec<_>>();
            assert_eq!(
                EventKernel::step(&mut stream, &row).unwrap(),
                reference[index],
                "{:?} at {index}",
                kernel.operator()
            );
        }
    }
}

#[test]
fn trigonometric_and_root_operators_certify_both_execution_modes() {
    certify(
        kernel(Operator::SinPi, 0),
        &["0 0.5 1 1.5 2 -0.25 0.0001 _"],
        "0 1 0 -1 0 -0.707106781187 0.000314159260 _",
    );
    certify(
        kernel(Operator::SquareRoot, 0),
        &["0 4 2 0.25 _ 1e-24"],
        "0 2 1.414213562373 0.5 _ 0.000000000001",
    );
    let root = kernel(Operator::SquareRoot, 0);
    let input = values("4 -1");
    assert_eq!(
        root.evaluate(std::slice::from_ref(&input)),
        Err(Error::NumericFailure)
    );
    let mut event = Stream::new(root).unwrap();
    assert_eq!(
        EventKernel::step(&mut event, &input[..1]).unwrap(),
        Some(2.into())
    );
    let checkpoint = event.checkpoint();
    assert_eq!(
        EventKernel::step(&mut event, &input[1..]),
        Err(Error::NumericFailure)
    );
    assert_eq!(event.checkpoint(), checkpoint);
}

#[test]
fn coalesce_uses_fallback_only_for_a_missing_value() {
    certify(
        kernel(Operator::Coalesce, 0),
        &["1 _ 0 _ _", "2 3 4 _ 5"],
        "1 3 0 _ 5",
    );
    let raw = "1.0000000000000002220446049250313080847263336181640625";
    let first = format!("{raw} _");
    let second = format!("2 {raw}");
    let expected = format!("{raw} {raw}");
    let composition = Kernel::for_composition(Operator::Coalesce, Parameters::default()).unwrap();
    certify(composition, &[&first, &second], &expected);
}

#[test]
fn extreme_age_counts_from_the_latest_tie_and_preserves_the_current_slot() {
    certify(
        kernel(Operator::RollingMaxAge, 2),
        &["6 6 3 5 5 _ 7 8 7 7"],
        "_ _ 1 2 0 _ _ _ 1 2",
    );
    certify(
        kernel(Operator::RollingMinAge, 2),
        &["6 4 4 5 5 _ 7 8 7 7"],
        "_ _ 0 1 2 _ _ _ 0 0",
    );
}

#[test]
fn extreme_age_restores_the_full_window_at_the_maximum_lookback() {
    let kernel = kernel(Operator::RollingMaxAge, MAX_WINDOW);
    let mut event = Stream::new(kernel.clone()).unwrap();
    for i in 0..MAX_WINDOW {
        let value = i == 0;
        assert_eq!(
            EventKernel::step(&mut event, &[Some(i64::from(value).into())]).unwrap(),
            None
        );
    }
    assert_eq!(
        EventKernel::step(&mut event, &[Some(0.into())]).unwrap(),
        Some(Decimal::from(MAX_WINDOW as u64))
    );
    let checkpoint = EventKernel::capture_state(&event);
    let mut restored = Stream::new(kernel).unwrap();
    EventKernel::restore_state(&mut restored, checkpoint).unwrap();
    restored.validate_step_count(MAX_WINDOW as u64 + 1).unwrap();
    assert_eq!(
        EventKernel::step(&mut restored, &[Some(0.into())]).unwrap(),
        Some(0.into())
    );
    assert_eq!(EventKernel::step(&mut restored, &[None]).unwrap(), None);
}

#[test]
fn window_statistics_certify_first_full_window_and_restart_after_gap() {
    use Operator::*;
    certify(kernel(ExactRollingMean, 2), &["1 3 5 _ 2 8"], "_ 2 4 _ _ 5");
    certify(kernel(ExactRollingStd, 2), &["1 3 5 _ 2 8"], "_ 1 1 _ _ 3");
    certify(
        kernel(ExactLinearMean, 3),
        &["1 2 3 4 _ 2"],
        "_ _ 2.333333333333 3.333333333333 _ _",
    );
    certify(kernel(ExactRollingSum, 2), &["1 3 5 _ 2 8"], "_ 4 8 _ _ 10");
    certify(
        kernel(PartialRollingSum, 2),
        &["1 3 5 _ 2 8"],
        "1 4 8 _ 2 10",
    );
    certify(
        kernel(ContiguousLag, 2),
        &["1 3 5 _ 2 8 9"],
        "_ _ 1 _ _ _ 2",
    );
    certify(
        kernel(LaggedPercentChange, 1),
        &["100 110 0 10 _ 2 3", "0 0 0 0 0 0 0"],
        "_ 10 -100 0 _ _ 50",
    );
    certify(kernel(LaggedPercentChange, 1), &["0 1", "_ _"], "_ _");
}

#[test]
fn continuous_vector_pages_keep_seeded_state_and_reject_bad_columns() {
    use crate::algebra::VectorKernelPages;
    let filter = kernel(Operator::ExponentialFilter, 3);
    let series = values("10 14 10 18 21 8 _ 3 6 9 5");
    let columns = |v: &[Cell]| [v.to_vec(), v.to_vec()];
    let expected = VectorKernel::evaluate(&filter, &columns(&series)).unwrap();
    let mut event = Stream::new(filter.clone()).unwrap();
    for (cell, answer) in series.iter().zip(&expected) {
        assert_eq!(
            &EventKernel::step(&mut event, &[cell.clone(), cell.clone()]).unwrap(),
            answer
        );
    }
    for cut in 0..=series.len() {
        let mut pages = VectorKernelPages::new(filter.clone()).unwrap();
        assert_eq!(
            pages.evaluate(&columns(&series[..cut])).unwrap(),
            expected[..cut]
        );
        assert_eq!(
            pages.evaluate(&[series.clone(), Vec::new()]),
            Err(Error::InvalidInputs)
        );
        assert_eq!(
            pages.evaluate(&columns(&series[cut..])).unwrap(),
            expected[cut..]
        );
    }
    assert!(VectorKernelPages::new(kernel(Operator::RollingMean, 2)).is_err());
    for (operator, n, cols) in [
        (Operator::Delay, 2, 1),
        (Operator::ExactRollingMean, 3, 1),
        (Operator::ExactRollingStd, 3, 1),
        (Operator::WilderFilter, 3, 2),
        (Operator::SignedAccumulation, 0, 3),
        (Operator::CumSum, 0, 1),
    ] {
        let kernel = kernel(operator, n);
        let columns = vec![series.clone(); cols];
        let all = VectorKernel::evaluate(&kernel, &columns).unwrap();
        let mut stream = Stream::new(kernel.clone()).unwrap();
        for (i, cell) in series.iter().enumerate() {
            assert_eq!(
                EventKernel::step(&mut stream, &vec![cell.clone(); cols]).unwrap(),
                all[i]
            );
        }
        for cut in 0..=series.len() {
            let mut pages = VectorKernelPages::new(kernel.clone()).unwrap();
            assert_eq!(
                pages.evaluate(&vec![series[..cut].to_vec(); cols]).unwrap(),
                all[..cut]
            );
            assert_eq!(pages.evaluate(&[]), Err(Error::InvalidInputs));
            assert_eq!(
                pages.evaluate(&vec![series[cut..].to_vec(); cols]).unwrap(),
                all[cut..]
            );
        }
    }
}

#[test]
fn seeded_filters_follow_ready_input_and_resume_the_precise_prior() {
    use Operator::*;
    certify(
        kernel(ExponentialFilter, 2),
        &["1 3 5 _ 2 8", "1 1 1 _ 1 1"],
        "_ 2 4 _ _ 5",
    );
    certify(
        kernel(ExponentialFilter, 3),
        &["10 14 10 18", "1 1 1 1"],
        "_ _ 11.333333333333 14.666666666667",
    );
    certify(
        kernel(ExponentialFilter, 2),
        &["10 20 13 10", "_ _ 1 1"],
        "_ _ 16.5 12.166666666667",
    );
    certify(
        kernel(WilderFilter, 2),
        &["1 3 6 _ 2 8", "1 1 1 _ 1 1"],
        "_ 2 4 _ _ 5",
    );
    certify(
        kernel(AdaptiveFilter, 0),
        &["1 3 7 _ 5", "0.5 0.5 0.25 _ 0.5", "0 0 0 0 0"],
        "0.5 1.75 3.0625 _ 2.5",
    );
    certify(
        kernel(AdaptiveFilter, 0),
        &[
            "9000000000000000.000000000001 0.0000000000005",
            "1 1",
            "0 0",
        ],
        "9000000000000000.000000000001 0",
    );
    certify(
        kernel(SignedAccumulation, 0),
        &["10 12 12 11 _ 13", "5 7 11 13 23 19", "2 0 0 0 0 3"],
        "2 9 9 -4 _ 3",
    );
    certify(kernel(RequireValid, 0), &["1 2 _ 4", "_ 0 1 2"], "_ 2 _ 4");
    certify(
        kernel(HilbertPhaseDelta, 0),
        // For each four-bar segment the first available in-phase is
        // 0.0962 * 0.54. Quadrature is ±(0.0962 * 0.7596)^2. The prior
        // phase is zero and arctan of their ratio is ±5.868826334238°.
        &["1 0 0 1 _ 1 0 0 -1"],
        "0 0 0 -5.868826334238 _ 0 0 0 5.868826334238",
    );
}

#[test]
fn gaussian_operator_charges_first_dot_product_after_prewarm() {
    let parameters = |period| Parameters {
        period: NonZeroUsize::new(period),
        factor: Some(6.into()),
        quantile: Some("0.85".parse().unwrap()),
        ..Default::default()
    };
    let operator = Operator::GaussianWeightedMean;
    let narrow = Kernel::new(operator, parameters(2)).unwrap();
    certify(
        narrow,
        &["1 3 _ 1 3"],
        "_ 1.021973885261 _ _ 1.021973885261",
    );
    let wide = Kernel::new(operator, parameters(100_000)).unwrap();
    assert_eq!(wide.vector_work(0), 0);
    assert_eq!(wide.vector_work(99_999), wide.setup_work() + 4 * 99_999);
    assert_eq!(
        wide.vector_work(100_000),
        wide.setup_work() + 4 * 100_000 + 100_000
    );
    assert!(wide.vector_work(101_000) > MAX_WINDOW_WORK);
    assert!(wide.work_per_row() < MAX_WINDOW_WORK);
    assert!(matches!(
        crate::algebra::VectorKernelPages::new(wide),
        Err(Error::InvalidParameters)
    ));
}

#[test]
fn gaussian_weights_keep_relative_precision_below_the_output_quantum() {
    let operator = Kernel::new(
        Operator::GaussianWeightedMean,
        Parameters {
            period: NonZeroUsize::new(2),
            factor: Some(40.into()),
            quantile: Some(0.into()),
            ..Default::default()
        },
    )
    .unwrap();
    // 1e90 * exp(-200) / (1 + exp(-200)).
    certify(operator, &["0 1e90"], "_ 1383.896526736738");
}

#[test]
fn hilbert_remembers_subquantum_phase_through_checkpoint_restore() {
    // At the last row the lagged detrender is positive and the current
    // quadrature is negative. Their ratio saturates arctan at -90° to q12.
    // Before that row its real and imaginary histories contain products
    // of order 1e-1200, below the scale allowed for external inputs.
    certify(
        kernel(Operator::HilbertPhaseDelta, 0),
        &["0 0 0 1e-600 0 0 -10"],
        "0 0 0 0 0 0 90",
    );
}

#[test]
fn hilbert_restores_large_magnitude_products_from_an_admitted_input() {
    use num_bigint::BigInt;

    // This representation of 1e1200 has 177 coefficient digits and scale
    // -1024. Both fields are within the operator's input limits.
    let large = Decimal::new(BigInt::from(10u8).pow(176), -1024);
    let zero = Some(Decimal::from(0));
    let prices = vec![Some(large), zero.clone(), zero.clone(), zero.clone()];
    let kernel = kernel(Operator::HilbertPhaseDelta, 0);
    let expected = VectorKernel::evaluate(&kernel, std::slice::from_ref(&prices)).unwrap();
    assert_eq!(expected[..2], [zero.clone(), zero]);
    let mut live = Stream::new(kernel.clone()).unwrap();
    for (price, result) in prices[..2].iter().zip(&expected) {
        assert_eq!(&live.push(std::slice::from_ref(price)).unwrap(), result);
    }
    let mut restored = Stream::new(kernel).unwrap();
    restored.restore(live.checkpoint()).unwrap();
    for (price, result) in prices[2..].iter().zip(&expected[2..]) {
        assert_eq!(&live.push(std::slice::from_ref(price)).unwrap(), result);
        assert_eq!(&restored.push(std::slice::from_ref(price)).unwrap(), result);
    }
}

#[test]
fn large_windows_charge_gaps_to_event_work_and_amortize_them_in_a_batch() {
    let period = 100_000;
    for op in [
        Operator::ExactRollingMean,
        Operator::ContiguousLag,
        Operator::ExponentialFilter,
    ] {
        let kernel = kernel(op, period);
        assert!(kernel.work_per_row() >= period + op.input_count());
        assert!(kernel.vector_work(period + 1) < MAX_WINDOW_WORK);
    }
}

#[test]
fn rejected_and_discarded_steps_preserve_the_previous_state() {
    let mut stream = Stream::new(kernel(Operator::AdaptiveFilter, 0)).unwrap();
    assert_eq!(stream.push(&values("2 0.5 0")).unwrap(), Some(1.into()));
    let state = stream.checkpoint();
    assert!(stream.push(&values("2 1.5 0")).is_err());
    assert_eq!(stream.checkpoint(), state);
    assert!(stream.prepare_step(&values("5 0.5 0")).is_ok());
    assert_eq!(stream.checkpoint(), state);
    assert_eq!(stream.push(&values("3 0.5 0")).unwrap(), Some(2.into()));
}

#[test]
fn working_precision_edges_preserve_values_below_q12_in_both_kernels() {
    let op = Operator::Subtract;
    let left = values("6.000000000000227373675443232059478759765625");
    let right = values("6");
    let edge = Kernel::for_composition(op, Parameters::default()).unwrap();
    let exact = values("0.0000000000002273736754432320594787597656");
    assert_eq!(
        edge.evaluate(&[left.clone(), right.clone()]).unwrap(),
        exact
    );
    let mut stream = Stream::new(edge).unwrap();
    let row = [left[0].clone(), right[0].clone()];
    assert_eq!(stream.push(&row).unwrap(), exact[0]);

    let standalone = Kernel::new(op, Parameters::default()).unwrap();
    assert_eq!(
        standalone.evaluate(&[left, right]).unwrap(),
        [Some(0.into())]
    );
    let mut stream = Stream::new(standalone).unwrap();
    assert_eq!(stream.push(&row).unwrap(), Some(0.into()));
}

#[test]
fn explicit_quantization_certifies_even_and_odd_midpoints() {
    let input = "5e-13 15e-13 25e-13 _ -5e-13 -15e-13 -25e-13";
    let expected = "0 2e-12 2e-12 _ 0 -2e-12 -2e-12";
    certify(kernel(Operator::QuantizeQ12, 0), &[input], expected);
    certify(
        Kernel::for_composition(Operator::QuantizeQ12, Parameters::default()).unwrap(),
        &[input],
        expected,
    );
}

#[test]
fn cumulative_sum_composes_at_working_precision_and_restores_large_totals() {
    let op = Operator::CumSum;
    let edge = Kernel::for_composition(op, Parameters::default()).unwrap();
    certify(
        edge.clone(),
        &["1e-13 _ 5e-13 -4e-13"],
        "1e-13 _ 6e-13 2e-13",
    );
    certify(
        edge.clone(),
        &["1e-97 _ 1e-97 -1e-97"],
        "1e-97 _ 2e-97 1e-97",
    );
    certify(edge, &["6e15 6e15 _ -4e15"], "6e15 12e15 _ 8e15");

    let standalone = kernel(op, 0);
    certify(standalone.clone(), &["1e-13 _ 5e-13 -4e-13"], "0 _ 1e-12 0");
    let mut stream = Stream::new(standalone).unwrap();
    assert_eq!(
        stream.push(&values("6e15")).unwrap(),
        Some("6e15".parse().unwrap())
    );
    let before = stream.checkpoint();
    assert_eq!(stream.push(&values("6e15")), Err(Error::NumericFailure));
    assert_eq!(stream.checkpoint(), before);
}

#[test]
fn composition_delay_preserves_the_unquantized_prior_through_gaps() {
    let input = "1e-13 _ -7e-13 2";
    certify(kernel(Operator::Delay, 1), &[input], "_ 0 _ -1e-12");
    certify(
        Kernel::for_composition(
            Operator::Delay,
            Parameters {
                period: NonZeroUsize::new(1),
                ..Default::default()
            },
        )
        .unwrap(),
        &[input],
        "_ 1e-13 _ -7e-13",
    );
}

#[test]
fn composition_extrema_match_full_windows_after_evictions_and_gaps() {
    let raw = "5 2 4 1 6 7 0 -1 _ 4 9 2 8 _ _ 3 2 1";
    for (op, expected) in [
        (Operator::RollingMin, "_ _ 2 1 1 1 0 -1 _ _ _ 2 2 _ _ _ _ 1"),
        (Operator::RollingMax, "_ _ 5 4 6 7 7 7 _ _ _ 9 9 _ _ _ _ 3"),
    ] {
        let composition = Kernel::for_composition(
            op,
            Parameters {
                period: NonZeroUsize::new(3),
                ..Default::default()
            },
        )
        .unwrap();
        certify(composition, &[raw], expected);
        certify(kernel(op, 3), &[raw], expected);
        let single = Kernel::for_composition(
            op,
            Parameters {
                period: NonZeroUsize::new(1),
                ..Default::default()
            },
        )
        .unwrap();
        certify(single, &["5 _ -1 _ 7"], "5 _ -1 _ 7");
    }
}

#[test]
fn composition_extrema_keep_the_selected_decimal_encoding() {
    let input = values(
        "1.0000000000000000000000000001 1.000000000000000000000000000100 1.00000000000000000000000000010",
    );
    for (op, selected) in [
        (Operator::RollingMin, [0, 1]),
        (Operator::RollingMax, [1, 2]),
    ] {
        let edge = Kernel::for_composition(
            op,
            Parameters {
                period: NonZeroUsize::new(2),
                ..Default::default()
            },
        )
        .unwrap();
        let result = edge.evaluate(std::slice::from_ref(&input)).unwrap();
        assert_eq!(result[0], None);
        let mut live = Stream::new(edge.clone()).unwrap();
        assert_eq!(live.push(&input[0..1]).unwrap(), None);
        for (index, source) in (1..).zip(selected) {
            let mut restored = Stream::new(edge.clone()).unwrap();
            restored.restore(live.checkpoint()).unwrap();
            let expected = input[source].as_ref().unwrap().as_bigint_and_exponent();
            assert_eq!(
                result[index].as_ref().unwrap().as_bigint_and_exponent(),
                expected
            );
            for stream in [&mut live, &mut restored] {
                let actual = stream.push(&input[index..=index]).unwrap().unwrap();
                assert_eq!(actual.as_bigint_and_exponent(), expected);
            }
        }
    }
}

#[test]
fn ordinary_extrema_keep_their_operator_id_budget_and_state_format() {
    let period = 100_000;
    for (operator, name) in [
        (Operator::RollingMin, "onlyalpha.operator.rolling_min"),
        (Operator::RollingMax, "onlyalpha.operator.rolling_max"),
    ] {
        assert_eq!(operator.spec().type_id(), name);
        let standard = kernel(operator, period);
        assert_eq!(standard.state_cells(), period);
        assert_eq!(standard.work_per_row(), period);
        assert_eq!(standard.vector_work(501), 501 * period);
        assert!(standard.evaluate(&[vec![None; 501]]).is_err());
        let mut stream = Stream::new(standard).unwrap();
        stream.restore(vec![values("1 2")]).unwrap();
        assert_eq!(stream.checkpoint(), vec![values("1 2")]);
        stream.validate_step_count(2).unwrap();
    }
}

#[test]
fn composition_extrema_restore_only_complete_legal_checkpoints() {
    let edge = Kernel::for_composition(
        Operator::RollingMin,
        Parameters {
            period: NonZeroUsize::new(3),
            ..Default::default()
        },
    )
    .unwrap();
    let mut stream = Stream::new(edge).unwrap();
    for cell in values("2 4 6") {
        stream.push(&[cell]).unwrap();
    }
    let original = stream.checkpoint();
    let mut truncated = original.clone();
    truncated[0].pop();
    let mut not_enough_steps = original.clone();
    not_enough_steps[0][0] = Some(2.into());
    let mut gap_in_window = original.clone();
    gap_in_window[0][2] = None;
    let mut invalid_value = original.clone();
    invalid_value[0][2] = Some("1e-6000".parse().unwrap());
    let mut invalid_position = invalid_value.clone();
    invalid_position[0][0] = Some(2.into());
    assert_eq!(stream.restore(invalid_position), Err(Error::InvalidInputs));
    let mut oversized_window = invalid_value.clone();
    oversized_window[0][0] = Some(4.into());
    oversized_window[0][1] = Some(4.into());
    oversized_window[0].push(Some(8.into()));
    assert_eq!(stream.restore(oversized_window), Err(Error::InvalidInputs));
    assert_eq!(stream.checkpoint(), original);
    let mut extra_column = original.clone();
    extra_column.push(Vec::new());
    for bad in [
        truncated,
        not_enough_steps,
        gap_in_window,
        invalid_value,
        extra_column,
    ] {
        assert!(stream.restore(bad).is_err());
        assert_eq!(stream.checkpoint(), original);
    }

    let proposed = stream.prepare_step(&[Some(1.into())]).unwrap();
    assert_eq!(proposed.output(), &Some(1.into()));
    drop(proposed);
    assert_eq!(stream.checkpoint(), original);
    assert!(stream.push(&values("1e-6000")).is_err());
    assert_eq!(stream.checkpoint(), original);
    assert_eq!(stream.push(&[Some(8.into())]).unwrap(), Some(4.into()));
}
#[test]
fn second_order_filter_checks_state_and_commits_only_after_success() {
    let filter = kernel(Operator::SecondOrderFilter, 0);
    certify(
        filter.clone(),
        &[
            "4 0 0 0 _ 4 0 _ 4",
            "0.5 0.5 0.5 0.5 0.5 0.5 _ 0.5 0.5",
            "-0.25 -0.25 -0.25 -0.25 -0.25 -0.25 -0.25 -0.25 -0.25",
        ],
        "4 2 0 -0.5 _ 4 _ _ 4",
    );
    let mut stream = Stream::new(filter).unwrap();
    let coefficients = [Some("0.5".parse().unwrap()), Some("-0.25".parse().unwrap())];
    let row = |value: Decimal| {
        [
            Some(value),
            coefficients[0].clone(),
            coefficients[1].clone(),
        ]
    };
    assert_eq!(
        EventKernel::step(&mut stream, &row(4.into())).unwrap(),
        Some(4.into())
    );
    let checkpoint = stream.checkpoint();
    let mut malformed = checkpoint.clone();
    malformed[2].push(Some(1.into()));
    assert_eq!(
        EventKernel::restore_state(&mut stream, malformed),
        Err(Error::InvalidInputs)
    );
    assert_eq!(stream.checkpoint(), checkpoint);
    let too_large = Decimal::from(20_000_000_000_000_000_i64);
    assert_eq!(
        EventKernel::step(&mut stream, &row(too_large)),
        Err(Error::NumericFailure)
    );
    assert_eq!(stream.checkpoint(), checkpoint);
    assert_eq!(
        EventKernel::step(&mut stream, &row(0.into())).unwrap(),
        Some(2.into())
    );
    assert_eq!(stream.validate_step_count(1), Err(Error::InvalidInputs));
    assert_eq!(stream.validate_step_count(2), Ok(()));
}

#[test]
fn second_order_feedback_keeps_small_internal_values_and_bounds_the_scale() {
    let filter = kernel(Operator::SecondOrderFilter, 0);
    certify(filter.clone(), &["1e-100 0", "0 1e100", "0 0"], "0 1");
    certify(
        filter.clone(),
        &["1e-1000 0 0 0", "0 1e-1000 1e1000 1e1000", "0 0 0 0"],
        "0 0 0 1",
    );
    let rows = [
        values("1e-1000 0 0 0 0 0"),
        values("0 1e-1000 1e-1000 1e-1000 1e-1000 1e-1000"),
        values("0 0 0 0 0 0"),
    ];
    assert_eq!(
        VectorKernel::evaluate(&filter, &rows),
        Err(Error::BudgetExceeded)
    );
    let mut stream = Stream::new(filter).unwrap();
    for index in 0..5 {
        let row = rows.each_ref().map(|values| values[index].clone());
        assert_eq!(
            EventKernel::step(&mut stream, &row).unwrap(),
            Some(0.into())
        );
    }
    let saved = stream.checkpoint();
    let mut malformed = saved.clone();
    malformed[0][2] = Some("1e-6000".parse().unwrap());
    assert_eq!(
        EventKernel::restore_state(&mut stream, malformed),
        Err(Error::BudgetExceeded)
    );
    let failed = rows.each_ref().map(|values| values[5].clone());
    assert_eq!(
        EventKernel::step(&mut stream, &failed),
        Err(Error::BudgetExceeded)
    );
    assert_eq!(stream.checkpoint(), saved);
    EventKernel::restore_state(&mut stream, saved).unwrap();
    assert_eq!(
        EventKernel::step(
            &mut stream,
            &[Some(1.into()), Some(0.into()), Some(0.into())]
        )
        .unwrap(),
        Some(1.into())
    );
}
