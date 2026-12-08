use super::*;
use crate::{Constraints, linear};
use std::cell::Cell;

fn d(value: &str) -> OnlyDecimal {
    value.parse().unwrap()
}

fn limits() -> HoldingLimits {
    HoldingLimits::new(
        &HoldingConstraints {
            mode: HoldingMode::Optimize,
            min_position_weight: Some(d(".3")),
            min_holdings: Some(2),
            max_holdings: Some(2),
        },
        d(".1"),
    )
    .unwrap()
}

fn budget() -> Budget {
    Budget::new(&Constraints {
        invested_weight: d(".9"),
        max_weight: d(".7"),
        min_cash_weight: d(".1"),
    })
    .unwrap()
}

#[test]
fn verifies_floor_count_and_exact_support_before_and_after_publication() {
    let limits = limits();
    let budget = budget();
    limits
        .verify_support(3, &[0, 1], &[".9", ".9", "0"].map(d), &d("2"), &budget)
        .unwrap();
    let cases = [
        (["1.3", ".5", "0"], "2", "below its minimum"),
        ([".65", ".25", "0"], "1", "below its minimum"),
        ([".3", ".3", ".3"], "1", "count violates"),
        ([".9", "0", ".9"], "2", "certified support"),
    ];
    for (weights, denominator, expected) in cases {
        let error = limits
            .verify_support(3, &[0, 1], &weights.map(d), &d(denominator), &budget)
            .unwrap_err();
        assert!(matches!(error, PortfolioError::Numeric(_)));
        assert!(error.to_string().contains(expected), "{error}");
    }
}

#[test]
fn shared_work_exhaustion_after_a_certified_prefix_rejects_the_entire_search() {
    let ids = ["A.X", "B.X", "C.X"].map(|name| {
        name.parse::<onlyalpha_domain::identifiers::OnlyInstrumentId>()
            .unwrap()
    });
    let selected = ids.each_ref().map(|instrument| Selected {
        instrument,
        key: instrument.to_string(),
        basis: d("1"),
    });
    let calls = Cell::new(0);
    let solve = |weights: &OptimizationWeights<'_>, work: &mut WorkBudget| {
        calls.set(calls.get() + 1);
        // 该精确 LP 需要面积 4 的建表和一次枢轴。工作预算只够首个子问题。
        let proof =
            linear::maximize_with_work(vec![vec![d("1")]], vec![d("1")], vec![d("1")], work)?;
        assert_eq!(proof.gain_numerator, proof.gain_denominator);
        Ok((
            weights.initial_asset_weights()?.into_owned(),
            d("1"),
            ObjectiveBound {
                numerator: d("0"),
                denominator: d("1"),
            },
        ))
    };
    let error = limits()
        .search(
            &selected,
            &budget(),
            HoldingSearch {
                best_order: Ordering::Less,
                evaluate: |_: &[OnlyDecimal]| Ok(d("0")),
                solve,
                verify_published: |_: &[OnlyDecimal], _: &ObjectiveBound| {
                    panic!("a prefix result must not reach publication")
                },
                work: WorkBudget::new(8),
            },
        )
        .unwrap_err();
    assert_eq!(calls.get(), 2);
    assert!(matches!(error, PortfolioError::Numeric(_)));
    assert!(error.to_string().contains("shared linear work"), "{error}");
}

#[test]
fn preflight_counts_only_feasible_sizes_without_wrapping() {
    assert_eq!(support_count(23, &[2]), 253);
    assert_eq!(support_count(24, &[2]), MAX_SUPPORTS + 1);
    assert_eq!(support_count(64, &[0, 1, 63, 64]), 130);
    assert_eq!(support_count(64, &[32]), MAX_SUPPORTS + 1);
}
