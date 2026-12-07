use super::{
    Allocation, Candidate, Constraints, PortfolioError, Selection, Weighting, construct,
    construct_capped,
};
use onlyalpha_domain::numeric::OnlyDecimal;

fn decimal(value: &str) -> OnlyDecimal {
    value.parse().unwrap()
}

fn candidates(values: &[(&str, Option<&str>)]) -> Vec<Candidate> {
    values
        .iter()
        .map(|(instrument, score)| Candidate {
            instrument: instrument.parse().unwrap(),
            score: score.map(decimal),
        })
        .collect()
}

fn constraints(invested: &str, max_weight: &str, min_cash: &str) -> Constraints {
    Constraints {
        invested_weight: decimal(invested),
        max_weight: decimal(max_weight),
        min_cash_weight: decimal(min_cash),
    }
}

fn assert_allocation(allocation: &Allocation, weights: &[(&str, &str)], cash: &str) {
    let expected: Vec<_> = weights
        .iter()
        .map(|(instrument, weight)| (instrument.parse().unwrap(), decimal(weight)))
        .collect();
    assert_eq!(allocation.weights, expected);
    assert_eq!(allocation.cash_weight, decimal(cash));
}

#[test]
fn top_k_excludes_missing_scores_and_breaks_ties_by_instrument() {
    let mut rows = candidates(&[
        ("D.X", Some("0.8")),
        ("A.X", Some("0.1")),
        ("C.X", Some("0.9")),
        ("E.X", None),
        ("B.X", Some("0.8")),
    ]);
    let limits = constraints("0.95", "1", "0.05");
    let allocation = construct(&rows, Selection::TopK(2), Weighting::Equal, &limits).unwrap();
    // Qlib's two selected assets share its 95% unrestricted budget.
    assert_allocation(&allocation, &[("B.X", "0.475"), ("C.X", "0.475")], "0.05");
    rows.reverse();
    assert_eq!(
        construct(&rows, Selection::TopK(2), Weighting::Equal, &limits),
        Ok(allocation)
    );

    let rows = candidates(&[("A.X", Some("-2")), ("B.X", Some("-1"))]);
    let limits = constraints("1", "1", "0");
    let allocation = construct(&rows, Selection::TopK(1), Weighting::Equal, &limits).unwrap();
    assert_allocation(&allocation, &[("B.X", "1")], "0");
}

#[test]
fn score_weighting_normalizes_lean_example_and_omits_zero_targets() {
    let cases = [
        (
            &[("B.X", Some("1")), ("A.X", Some("1"))][..],
            "1",
            &[("A.X", "0.5"), ("B.X", "0.5")][..],
            "0",
        ),
        (
            &[
                ("A.X", Some("3")),
                ("B.X", Some("1")),
                ("C.X", Some("-0")),
                ("D.X", None),
            ][..],
            "0.8",
            &[("A.X", "0.6"), ("B.X", "0.2")][..],
            "0.2",
        ),
    ];
    for (values, invested, expected, cash) in cases {
        let limits = constraints(invested, "1", "0");
        let allocation = construct(
            &candidates(values),
            Selection::All,
            Weighting::Score,
            &limits,
        )
        .unwrap();
        assert_allocation(&allocation, expected, cash);
    }

    let rows = candidates(&[("A.X", Some("3")), ("B.X", Some("1")), ("C.X", Some("-1"))]);
    let limits = constraints("0.8", "1", "0");
    let allocation = construct(&rows, Selection::TopK(2), Weighting::Score, &limits).unwrap();
    assert_allocation(&allocation, &[("A.X", "0.6"), ("B.X", "0.2")], "0.2");
}

#[test]
fn cash_and_weight_constraints_accept_the_boundary_and_reject_excess() {
    let rows = candidates(&[("A.X", None), ("B.X", None), ("C.X", None)]);
    let limits = constraints("0.9", "0.3", "0.1");
    let allocation = construct(&rows, Selection::All, Weighting::Equal, &limits).unwrap();
    assert_allocation(
        &allocation,
        &[("A.X", "0.3"), ("B.X", "0.3"), ("C.X", "0.3")],
        "0.1",
    );

    for (max_weight, min_cash, reason) in [
        ("0.299999999999", "0.1", "ideal weight exceeds maximum"),
        ("0.3", "0.100000000001", "cash weight below minimum"),
    ] {
        let limits = constraints("0.9", max_weight, min_cash);
        assert_eq!(
            construct(&rows, Selection::All, Weighting::Equal, &limits),
            Err(PortfolioError::Infeasible(reason))
        );
    }
    let rows = candidates(&[("A.X", Some("3")), ("B.X", Some("1"))]);
    assert_eq!(
        construct(
            &rows,
            Selection::All,
            Weighting::Score,
            &constraints("0.9", "0.45", "0")
        ),
        Err(PortfolioError::Infeasible("ideal weight exceeds maximum")),
    );
}

#[test]
fn tail_units_follow_exact_remainders_and_then_instrument_order() {
    let rows = candidates(&[("C.X", None), ("B.X", None), ("A.X", None)]);
    let allocation = construct(
        &rows,
        Selection::All,
        Weighting::Equal,
        &constraints("1", "1", "0"),
    )
    .unwrap();
    assert_allocation(
        &allocation,
        &[
            ("A.X", "0.333333333334"),
            ("B.X", "0.333333333333"),
            ("C.X", "0.333333333333"),
        ],
        "0",
    );
    assert_eq!(
        construct(
            &rows,
            Selection::All,
            Weighting::Equal,
            &constraints("1", "0.333333333333", "0")
        ),
        Err(PortfolioError::Infeasible("ideal weight exceeds maximum")),
    );

    // The exact remainders of B and C both exceed A's, although rounded ratios tie.
    let rows = candidates(&[
        ("C.X", Some("8e27")),
        ("A.X", Some("7999999999999999999999999999")),
        ("B.X", Some("8e27")),
    ]);
    let allocation = construct(
        &rows,
        Selection::All,
        Weighting::Score,
        &constraints("1", "1", "0"),
    )
    .unwrap();
    assert_allocation(
        &allocation,
        &[
            ("A.X", "0.333333333333"),
            ("B.X", "0.333333333334"),
            ("C.X", "0.333333333333"),
        ],
        "0",
    );
}

#[test]
fn score_precision_checks_adjacent_normalized_boundaries() {
    for score in ["1e27", "1e-12"] {
        let rows = candidates(&[("A.X", Some(score))]);
        let allocation = construct(
            &rows,
            Selection::All,
            Weighting::Score,
            &constraints("1.0000000000000", "1", "0"),
        )
        .unwrap();
        assert_allocation(&allocation, &[("A.X", "1")], "0");
    }
    for score in ["1e28", "1e-13"] {
        let rows = candidates(&[("A.X", Some(score))]);
        assert_eq!(
            construct(
                &rows,
                Selection::All,
                Weighting::Score,
                &constraints("1", "1", "0")
            ),
            Err(PortfolioError::InvalidInput("candidate score precision")),
        );
    }
}

#[test]
fn invalid_candidates_and_budgets_return_distinct_failures() {
    let rows = candidates(&[("A.X", Some("1")), ("B.X", None)]);
    let limits = constraints("1", "1", "0");
    let duplicates = candidates(&[("A.X", None), ("A.X", Some("1"))]);
    for (input, selection, weighting, expected) in [
        (
            &duplicates[..],
            Selection::TopK(1),
            Weighting::Equal,
            PortfolioError::InvalidInput("duplicate candidate instrument"),
        ),
        (
            &[][..],
            Selection::All,
            Weighting::Equal,
            PortfolioError::InsufficientCandidates {
                required: 1,
                available: 0,
            },
        ),
        (
            &rows[..],
            Selection::TopK(0),
            Weighting::Equal,
            PortfolioError::InvalidInput("TopK requires k > 0"),
        ),
        (
            &rows[..],
            Selection::TopK(2),
            Weighting::Equal,
            PortfolioError::InsufficientCandidates {
                required: 2,
                available: 1,
            },
        ),
        (
            &rows[1..],
            Selection::All,
            Weighting::Score,
            PortfolioError::InsufficientCandidates {
                required: 1,
                available: 0,
            },
        ),
    ] {
        assert_eq!(
            construct(input, selection, weighting, &limits),
            Err(expected)
        );
    }

    for (value, reason) in [
        ("-1", "negative selected score"),
        ("0", "selected scores sum to zero"),
    ] {
        let rows = candidates(&[("A.X", Some(value)), ("B.X", None)]);
        assert_eq!(
            construct(&rows, Selection::All, Weighting::Score, &limits),
            Err(PortfolioError::InvalidInput(reason))
        );
    }

    for (limits, reason) in [
        (constraints("0", "1", "0"), "invested_weight outside (0, 1]"),
        (
            constraints("1.1", "1", "0"),
            "invested_weight outside (0, 1]",
        ),
        (constraints("1", "0", "0"), "max_weight outside (0, 1]"),
        (constraints("1", "1.1", "0"), "max_weight outside (0, 1]"),
        (
            constraints("1", "1", "-0.1"),
            "min_cash_weight outside [0, 1]",
        ),
        (
            constraints("1", "1", "1.1"),
            "min_cash_weight outside [0, 1]",
        ),
        (
            constraints("0.9000000000001", "1", "0"),
            "invested_weight precision",
        ),
    ] {
        assert_eq!(
            construct(&rows, Selection::All, Weighting::Equal, &limits),
            Err(PortfolioError::InvalidInput(reason))
        );
    }
}

#[test]
fn rank_weight_uses_selected_ranks_even_for_negative_scores() {
    let limits = constraints("0.9", "1", "0.1");
    for values in [
        [
            ("B.X", Some("-2")),
            ("C.X", Some("-1")),
            ("A.X", Some("-2")),
            ("D.X", None),
        ],
        [
            ("D.X", None),
            ("A.X", Some("8")),
            ("C.X", Some("9")),
            ("B.X", Some("8")),
        ],
    ] {
        let rows = candidates(&values);
        let allocation = construct(&rows, Selection::All, Weighting::Rank, &limits).unwrap();
        assert_allocation(
            &allocation,
            &[("A.X", "0.30"), ("B.X", "0.15"), ("C.X", "0.45")],
            "0.1",
        );
        let allocation = construct(&rows, Selection::TopK(2), Weighting::Rank, &limits).unwrap();
        assert_allocation(&allocation, &[("A.X", "0.30"), ("C.X", "0.60")], "0.1");
    }
    for (score, expected) in [
        (
            None,
            PortfolioError::InsufficientCandidates {
                required: 1,
                available: 0,
            },
        ),
        (
            Some("1e-13"),
            PortfolioError::InvalidInput("candidate score precision"),
        ),
    ] {
        assert_eq!(
            construct(
                &candidates(&[("A.X", score)]),
                Selection::All,
                Weighting::Rank,
                &limits
            ),
            Err(expected)
        );
    }
}

#[test]
fn capped_redistribution_is_opt_in_and_can_lock_more_than_one_weight() {
    let mut rows = candidates(&[("A.X", Some("8")), ("B.X", Some("1")), ("C.X", Some("1"))]);
    let limits = constraints("0.9", "0.4", "0.1");
    assert_eq!(
        construct(&rows, Selection::All, Weighting::Score, &limits),
        Err(PortfolioError::Infeasible("ideal weight exceeds maximum"))
    );
    let allocation = construct_capped(&rows, Selection::All, Weighting::Score, &limits).unwrap();
    assert_allocation(
        &allocation,
        &[("A.X", "0.4"), ("B.X", "0.25"), ("C.X", "0.25")],
        "0.1",
    );
    rows.reverse();
    assert_eq!(
        construct_capped(&rows, Selection::All, Weighting::Score, &limits),
        Ok(allocation)
    );

    let rows = candidates(&[
        ("A.X", Some("9")),
        ("B.X", Some("5")),
        ("C.X", Some("1")),
        ("D.X", Some("1")),
    ]);
    let limits = constraints("0.9", "0.3", "0.1");
    let allocation = construct_capped(&rows, Selection::All, Weighting::Score, &limits).unwrap();
    assert_allocation(
        &allocation,
        &[
            ("A.X", "0.3"),
            ("B.X", "0.3"),
            ("C.X", "0.15"),
            ("D.X", "0.15"),
        ],
        "0.1",
    );
    let rank_limits = constraints("0.9", "0.4", "0.1");
    let allocation =
        construct_capped(&rows[..3], Selection::All, Weighting::Rank, &rank_limits).unwrap();
    assert_allocation(
        &allocation,
        &[
            ("A.X", "0.4"),
            ("B.X", "0.333333333333"),
            ("C.X", "0.166666666667"),
        ],
        "0.1",
    );
}

#[test]
fn capped_redistribution_enforces_exact_capacity_and_quantum() {
    let rows = candidates(&[
        ("A.X", Some("8")),
        ("B.X", Some("1")),
        ("C.X", Some("1")),
        ("Z.X", Some("0")),
    ]);
    let limits = constraints("0.9", "0.3", "0.1");
    let allocation = construct_capped(&rows, Selection::All, Weighting::Score, &limits).unwrap();
    assert_allocation(
        &allocation,
        &[("A.X", "0.3"), ("B.X", "0.3"), ("C.X", "0.3")],
        "0.1",
    );
    let limits = constraints("0.900000000001", "0.3", "0");
    assert_eq!(
        construct_capped(&rows, Selection::All, Weighting::Score, &limits),
        Err(PortfolioError::Infeasible(
            "maximum weights cannot fill investment budget"
        ))
    );
    let limits = constraints("0.9", "1", "0.1");
    assert_eq!(
        construct_capped(&rows[3..], Selection::All, Weighting::Score, &limits),
        Err(PortfolioError::InvalidInput("selected scores sum to zero"))
    );

    let rows = candidates(&[
        ("D.X", Some("1")),
        ("C.X", Some("1")),
        ("A.X", Some("8")),
        ("B.X", Some("1")),
    ]);
    let limits = constraints("0.9", "0.4", "0.1");
    let allocation = construct_capped(&rows, Selection::All, Weighting::Score, &limits).unwrap();
    assert_allocation(
        &allocation,
        &[
            ("A.X", "0.4"),
            ("B.X", "0.166666666667"),
            ("C.X", "0.166666666667"),
            ("D.X", "0.166666666666"),
        ],
        "0.1",
    );
}
