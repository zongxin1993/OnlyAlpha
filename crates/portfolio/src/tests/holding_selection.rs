use super::*;

fn candidates(values: &[(&str, Option<&str>)]) -> Vec<Candidate> {
    values
        .iter()
        .map(|(instrument, score)| Candidate {
            instrument: format!("{instrument}.X").parse().unwrap(),
            score: score.map(|score| score.parse().unwrap()),
        })
        .collect()
}

fn holdings(values: &[&str]) -> Vec<OnlyInstrumentId> {
    values
        .iter()
        .map(|instrument| format!("{instrument}.X").parse().unwrap())
        .collect()
}

fn equal(candidates: &[Candidate], selection: Selection<'_>) -> Result<Allocation, PortfolioError> {
    construct(
        candidates,
        selection,
        Weighting::Equal,
        &Constraints {
            invested_weight: "0.9".parse().unwrap(),
            max_weight: "1".parse().unwrap(),
            min_cash_weight: "0.1".parse().unwrap(),
        },
    )
}

#[test]
fn dropout_limits_replacements_and_fills_empty_slots_separately() {
    let mut candidates = candidates(&[
        ("X", Some("5")),
        ("A", Some("4")),
        ("Y", Some("3")),
        ("B", Some("2")),
        ("C", Some("1")),
        ("N", None),
    ]);
    for (previous, limit, expected) in [
        (&["C", "B", "A"][..], 1, ["A", "B", "X"]),
        (&["B", "A", "C"][..], 0, ["A", "B", "C"]),
        (&["C"][..], 0, ["A", "C", "X"]),
        (&["C"][..], 1, ["A", "X", "Y"]),
        (&[][..], 0, ["A", "X", "Y"]),
    ] {
        let result = equal(
            &candidates,
            Selection::TopKDropout {
                k: 3,
                max_replacements: limit,
                holdings: &holdings(previous),
            },
        )
        .unwrap();
        let expected: Vec<_> = holdings(&expected)
            .into_iter()
            .map(|instrument| (instrument, "0.3".parse().unwrap()))
            .collect();
        assert_eq!(result.weights, expected);
        assert_eq!(result.cash_weight, "0.1".parse().unwrap());
        candidates.reverse();
    }
}

#[test]
fn dropout_retains_incumbents_at_a_tie_and_breaks_other_ties_by_id() {
    let ranked = candidates(&[
        ("C", Some("1")),
        ("B", Some("2")),
        ("D", Some("1")),
        ("A", Some("2")),
    ]);
    for (previous, expected) in [
        (["A", "B"], ["A", "B"]),
        (["B", "D"], ["A", "B"]),
        (["C", "D"], ["A", "C"]),
    ] {
        let result = equal(
            &ranked,
            Selection::TopKDropout {
                k: 2,
                max_replacements: 1,
                holdings: &holdings(&previous),
            },
        )
        .unwrap();
        assert_eq!(
            result
                .weights
                .into_iter()
                .map(|(id, _)| id)
                .collect::<Vec<_>>(),
            holdings(&expected)
        );
    }
    let tied = candidates(&[("A", Some("1")), ("B", Some("1"))]);
    let result = equal(
        &tied,
        Selection::TopKDropout {
            k: 1,
            max_replacements: 1,
            holdings: &holdings(&["B"]),
        },
    )
    .unwrap();
    assert_eq!(result.weights[0].0, holdings(&["B"])[0]);
}

#[test]
fn dropout_requires_covered_unique_holdings_and_enough_usable_candidates() {
    let candidates = candidates(&[("A", Some("1")), ("B", Some("2")), ("C", None)]);
    let run = |previous: &[&str], k, max_replacements| {
        equal(
            &candidates,
            Selection::TopKDropout {
                k,
                max_replacements,
                holdings: &holdings(previous),
            },
        )
    };
    for missing in ["C", "Z"] {
        assert_eq!(
            run(&[missing], 2, 1),
            Err(PortfolioError::MissingHoldingCoverage(
                holdings(&[missing]).remove(0)
            ))
        );
    }
    for result in [
        run(&["A", "A"], 2, 1),
        run(&["A", "B"], 1, 1),
        run(&[], 0, 0),
        run(&["A"], 1, 2),
    ] {
        assert!(matches!(result, Err(PortfolioError::InvalidInput(_))));
    }
    assert_eq!(
        run(&["A"], 3, 1),
        Err(PortfolioError::InsufficientCandidates {
            required: 3,
            available: 2,
        })
    );
}

#[test]
fn rank_buffer_retains_its_boundary_but_releases_lower_ranked_holdings() {
    let candidates = candidates(&[
        ("D", Some("1")),
        ("C", Some("1")),
        ("B", Some("2")),
        ("A", Some("3")),
    ]);
    for (previous, exit_rank, expected) in [
        (&["D", "C"][..], 3, ["A", "C"]),
        (&["D", "C"][..], 2, ["A", "B"]),
        (&[][..], 3, ["A", "B"]),
    ] {
        let allocation = equal(
            &candidates,
            Selection::RankBuffer {
                k: 2,
                exit_rank,
                holdings: &holdings(previous),
            },
        )
        .unwrap();
        let expected: Vec<_> = holdings(&expected)
            .into_iter()
            .map(|id| (id, "0.45".parse().unwrap()))
            .collect();
        assert_eq!(allocation.weights, expected);
        assert_eq!(allocation.cash_weight, "0.1".parse().unwrap());
    }
    assert_eq!(
        equal(
            &candidates,
            Selection::RankBuffer {
                k: 2,
                exit_rank: 3,
                holdings: &holdings(&["Z"]),
            },
        ),
        Err(PortfolioError::MissingHoldingCoverage(
            holdings(&["Z"]).remove(0)
        ))
    );
    assert!(matches!(
        equal(
            &candidates,
            Selection::RankBuffer {
                k: 2,
                exit_rank: 1,
                holdings: &[],
            }
        ),
        Err(PortfolioError::InvalidInput(_))
    ));
}

#[test]
fn holding_aware_allocations_reject_a_selected_asset_with_zero_weight() {
    let candidates = candidates(&[("A", Some("1")), ("B", Some("0"))]);
    let limits = Constraints {
        invested_weight: "1".parse().unwrap(),
        max_weight: "1".parse().unwrap(),
        min_cash_weight: "0".parse().unwrap(),
    };
    assert_eq!(
        construct(&candidates, Selection::TopK(2), Weighting::Score, &limits)
            .unwrap()
            .weights,
        vec![(holdings(&["A"]).remove(0), "1".parse().unwrap())]
    );
    for selection in [
        Selection::RankBuffer {
            k: 2,
            exit_rank: 2,
            holdings: &[],
        },
        Selection::TopKDropout {
            k: 2,
            max_replacements: 1,
            holdings: &[],
        },
    ] {
        for build in [construct, construct_capped] {
            assert_eq!(
                build(&candidates, selection, Weighting::Score, &limits),
                Err(PortfolioError::Infeasible("selected weight is zero"))
            );
        }
    }
}
