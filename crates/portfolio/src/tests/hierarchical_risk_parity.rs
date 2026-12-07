use crate::{
    Allocation, Candidate, Constraints, PortfolioError, RiskWeighting, Selection,
    construct_risk_weighted,
};
use onlyalpha_domain::{identifiers::OnlyInstrumentId, numeric::OnlyDecimal};

fn decimal(value: &str) -> OnlyDecimal {
    value.parse().unwrap()
}

fn instruments(names: &[&str]) -> Vec<OnlyInstrumentId> {
    names.iter().map(|name| name.parse().unwrap()).collect()
}

fn candidates(axis: &[OnlyInstrumentId]) -> Vec<Candidate> {
    axis.iter()
        .cloned()
        .map(|instrument| Candidate {
            instrument,
            score: None,
        })
        .collect()
}

fn covariance<const N: usize>(rows: [[&str; N]; N]) -> Vec<Vec<OnlyDecimal>> {
    rows.map(|row| row.map(decimal).to_vec()).to_vec()
}

fn limits(invested_weight: &str, max_weight: &str, min_cash_weight: &str) -> Constraints {
    Constraints {
        invested_weight: decimal(invested_weight),
        max_weight: decimal(max_weight),
        min_cash_weight: decimal(min_cash_weight),
    }
}

fn hierarchical_risk_parity(
    candidates: &[Candidate],
    selection: Selection<'_>,
    axis: &[OnlyInstrumentId],
    covariance: &[Vec<OnlyDecimal>],
    constraints: &Constraints,
) -> Result<Allocation, PortfolioError> {
    construct_risk_weighted(
        candidates,
        selection,
        RiskWeighting::HierarchicalRiskParity {
            instruments: axis,
            covariance,
        },
        constraints,
    )
}

fn assert_allocation(allocation: Allocation, weights: &[(&str, &str)], cash: &str) {
    let expected: Vec<_> = weights
        .iter()
        .map(|(instrument, weight)| (instrument.parse().unwrap(), decimal(weight)))
        .collect();
    assert_eq!(allocation.weights, expected);
    assert_eq!(allocation.cash_weight, decimal(cash));
}

#[test]
fn divides_budget_inversely_to_cluster_variance() {
    let axis = instruments(&["A.X", "B.X", "C.X", "D.X"]);
    let candidates = candidates(&axis);
    let covariance = covariance([
        ["1", ".8", "0", "0"],
        [".8", "1", "0", "0"],
        ["0", "0", "1", ".2"],
        ["0", "0", ".2", "1"],
    ]);
    let allocation = hierarchical_risk_parity(
        &candidates,
        Selection::All,
        &axis,
        &covariance,
        &limits("1", ".3", "0"),
    )
    .unwrap();
    // Each child is internally equal weighted. The two cluster variances are .9 and .6.
    assert_allocation(
        allocation,
        &[("A.X", ".2"), ("B.X", ".2"), ("C.X", ".3"), ("D.X", ".3")],
        "0",
    );
    assert!(matches!(
        hierarchical_risk_parity(
            &candidates,
            Selection::All,
            &axis,
            &covariance,
            &limits("1", ".29", "0")
        ),
        Err(PortfolioError::Infeasible(_))
    ));
}

#[test]
fn clusters_by_the_distance_between_columns_and_is_axis_invariant() {
    let axis = instruments(&["A.X", "B.X", "C.X", "D.X"]);
    let candidates = candidates(&axis);
    let covariance = covariance([
        ["1", ".04", "-.19", ".55"],
        [".04", "1", "-.86", "-.63"],
        ["-.19", "-.86", "1", ".54"],
        [".55", "-.63", ".54", "1"],
    ]);
    let expected = [
        ("A.X", ".156779661017"),
        ("B.X", ".343220338983"),
        ("C.X", ".156779661017"),
        ("D.X", ".343220338983"),
    ];
    let permuted = [3, 0, 2, 1];
    let permuted_axis: Vec<_> = permuted.iter().map(|&i| axis[i].clone()).collect();
    let permuted_covariance: Vec<Vec<_>> = permuted
        .iter()
        .map(|&i| permuted.iter().map(|&j| covariance[i][j].clone()).collect())
        .collect();
    let mut reversed_candidates = candidates.clone();
    reversed_candidates.reverse();
    for (rows, axis, matrix) in [
        (&candidates, &axis, &covariance),
        (&reversed_candidates, &permuted_axis, &permuted_covariance),
    ] {
        let allocation =
            hierarchical_risk_parity(rows, Selection::All, axis, matrix, &limits("1", "1", "0"))
                .unwrap();
        // Column distance merges C/D first. The leaf split is A/C | D/B.
        // Cluster variances .405 and .185 give the exact shares 37/236 and 81/236.
        assert_allocation(allocation, &expected, "0");
    }
}

#[test]
fn resolves_a_tie_that_changes_the_leaf_bisection_by_instrument_id() {
    let axis = instruments(&["A.X", "B.X", "C.X", "D.X"]);
    let covariance = covariance([
        ["1", ".1", ".6", ".6"],
        [".1", "1", ".1", ".1"],
        [".6", ".1", "1", ".3"],
        [".6", ".1", ".3", "1"],
    ]);
    let allocation = hierarchical_risk_parity(
        &candidates(&axis),
        Selection::All,
        &axis,
        &covariance,
        &limits("1", "1", "0"),
    )
    .unwrap();
    // A/C and A/D tie. Merging A/C first gives A/C | D/B and .8/.55 variances.
    assert_allocation(
        allocation,
        &[
            ("A.X", ".203703703704"),
            ("B.X", ".296296296296"),
            ("C.X", ".203703703704"),
            ("D.X", ".296296296296"),
        ],
        "0",
    );
}

#[test]
fn does_not_publish_with_an_unproved_cluster_order() {
    let axis = instruments(&["A.X", "B.X", "C.X", "D.X"]);
    let rows = candidates(&axis);
    let constraints = limits("1", ".72", "0");
    let tied = covariance([
        ["9e27", "4.5e27", "3e27", "0"],
        ["4.5e27", "9e27", "0", "0"],
        ["3e27", "0", "4e27", "0"],
        ["0", "0", "0", "1e27"],
    ]);
    // With exactly equal correlations, the canonical first merge A/B is admissible.
    assert!(hierarchical_risk_parity(&rows, Selection::All, &axis, &tied, &constraints).is_ok());

    let mut almost_tied = tied;
    let covariance_ab = decimal("4499999999999999999999999999");
    almost_tied[0][1] = covariance_ab.clone();
    almost_tied[1][0] = covariance_ab;
    // A/C is strictly closer. Its bisection assigns D about .736, exceeding the cap.
    // A numerical implementation may reject the unresolved order before the cap check.
    assert!(matches!(
        hierarchical_risk_parity(&rows, Selection::All, &axis, &almost_tied, &constraints),
        Err(PortfolioError::Numeric(_) | PortfolioError::Infeasible(_))
    ));
}

#[test]
fn overlapping_nonminimum_intervals_do_not_make_the_closest_pair_ambiguous() {
    let edge = |leaves, lower, upper, equality_group| super::ColumnDistance {
        leaves,
        interval: super::DistanceInterval {
            lower: decimal(lower),
            upper: decimal(upper),
        },
        equality_group,
    };
    let distances = [
        edge((0, 1), "1", "2", 0),
        edge((0, 2), "3", "8", 1),
        edge((1, 2), "4", "7", 2),
    ];
    assert_eq!(
        super::closest_clusters(&[0, 1, 2], &distances).unwrap(),
        (0, 1)
    );
}

#[test]
fn halves_odd_leaf_order_and_uses_inverse_variances_within_each_child() {
    let axis = instruments(&["A.X", "B.X", "C.X"]);
    let covariance = covariance([["1", "1", "1.5"], ["1", "4", "3"], ["1.5", "3", "9"]]);
    let allocation = hierarchical_risk_parity(
        &candidates(&axis),
        Selection::All,
        &axis,
        &covariance,
        &limits("1", "1", "0"),
    )
    .unwrap();
    // All correlations are .5, so A | B/C. B/C uses proportions 9:4,
    // giving its variance as 684/169 and the final weights (684,117,52)/853.
    assert_allocation(
        allocation,
        &[
            ("A.X", ".801875732708"),
            ("B.X", ".137162954279"),
            ("C.X", ".060961313013"),
        ],
        "0",
    );
}

#[test]
fn top_k_projects_the_covariance_and_allocates_the_full_budget_to_one_asset() {
    let axis = instruments(&["A.X", "B.X"]);
    let rows = [
        Candidate {
            instrument: axis[0].clone(),
            score: Some(decimal("0")),
        },
        Candidate {
            instrument: axis[1].clone(),
            score: Some(decimal("1")),
        },
    ];
    // A's zero variance is outside the selected submatrix.
    let covariance = covariance([["0", "0"], ["0", "7"]]);
    let allocation = hierarchical_risk_parity(
        &rows,
        Selection::TopK(1),
        &axis,
        &covariance,
        &limits(".8", ".8", ".2"),
    )
    .unwrap();
    assert_allocation(allocation, &[("B.X", ".8")], ".2");
}

#[test]
fn rejects_continuous_upper_bound_breaches_and_nonpositive_quantized_weights() {
    let axis = instruments(&["A.X", "B.X"]);
    let rows = candidates(&axis);
    let almost_equal = covariance([["1", "0"], ["0", "1.0000000000001"]]);
    let equal = covariance([["1", "0"], ["0", "1"]]);
    // A's continuous weight exceeds the cap even though both would round to .5.
    for (matrix, constraints) in [
        (&almost_equal, limits("1", ".5", "0")),
        (&equal, limits("1e-12", "1", "0")),
        (&equal, limits(".9", "1", ".2")),
    ] {
        assert!(matches!(
            hierarchical_risk_parity(&rows, Selection::All, &axis, matrix, &constraints),
            Err(PortfolioError::Infeasible(_))
        ));
    }
}

#[test]
fn rejects_invalid_covariance_and_holding_sensitive_selection() {
    let axis = instruments(&["A.X", "B.X"]);
    let rows = candidates(&axis);
    let constraints = limits("1", "1", "0");
    let valid = covariance([["1", "0"], ["0", "1"]]);
    let wrong_axis = instruments(&["A.X", "C.X"]);
    let duplicate_axis = instruments(&["A.X", "A.X"]);
    let singular = covariance([["1", "1"], ["1", "1"]]);
    let indefinite = covariance([["1", "2"], ["2", "1"]]);
    let asymmetric = covariance([["1", "0"], [".2", "1"]]);
    let weak_pivot = covariance([["1", ".9999999999999"], [".9999999999999", "1"]]);

    for (axis, matrix) in [
        (&wrong_axis, &valid),
        (&duplicate_axis, &valid),
        (&axis, &singular),
        (&axis, &indefinite),
        (&axis, &asymmetric),
    ] {
        assert!(matches!(
            hierarchical_risk_parity(&rows, Selection::All, axis, matrix, &constraints),
            Err(PortfolioError::InvalidInput(_))
        ));
    }
    assert!(matches!(
        hierarchical_risk_parity(&rows, Selection::All, &axis, &weak_pivot, &constraints),
        Err(PortfolioError::Numeric(_))
    ));
    for selection in [
        Selection::TopKDropout {
            k: 2,
            max_replacements: 1,
            holdings: &[],
        },
        Selection::RankBuffer {
            k: 2,
            exit_rank: 3,
            holdings: &[],
        },
    ] {
        assert!(matches!(
            hierarchical_risk_parity(&rows, selection, &axis, &valid, &constraints),
            Err(PortfolioError::InvalidInput(_))
        ));
    }
}
