use std::num::NonZeroUsize;

use crate::algebra::{Decimal, Kernel, MAX_WINDOW_WORK, Operator, Parameters, Stream};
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
    let expected = VectorKernel::evaluate(&kernel, &[prices.clone()]).unwrap();
    assert_eq!(expected[..2], [zero.clone(), zero]);
    let mut live = Stream::new(kernel.clone()).unwrap();
    for (price, result) in prices[..2].iter().zip(&expected) {
        assert_eq!(&live.push(&[price.clone()]).unwrap(), result);
    }
    let mut restored = Stream::new(kernel).unwrap();
    restored.restore(live.checkpoint()).unwrap();
    for (price, result) in prices[2..].iter().zip(&expected[2..]) {
        assert_eq!(&live.push(&[price.clone()]).unwrap(), result);
        assert_eq!(&restored.push(&[price.clone()]).unwrap(), result);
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
