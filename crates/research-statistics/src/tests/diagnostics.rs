use super::*;
use crate::EvaluationAxis;
use onlyalpha_domain::{identifiers::OnlyInstrumentId, time::OnlyTimestamp};

fn decimal(value: &str) -> Decimal {
    value.parse().unwrap()
}

fn matrix(rows: &[&[&str]]) -> Vec<Vec<Cell>> {
    (0..rows[0].len())
        .map(|instrument| {
            rows.iter()
                .map(|row| {
                    let value = row[instrument];
                    (!value.is_empty()).then(|| decimal(value))
                })
                .collect()
        })
        .collect()
}

struct Panel {
    instruments: Vec<OnlyInstrumentId>,
    timestamps: Vec<OnlyTimestamp>,
    values: Vec<Vec<Cell>>,
}

impl Panel {
    fn new(rows: &[&[&str]]) -> Self {
        let values = matrix(rows);
        Self {
            instruments: (0..values.len())
                .map(|i| format!("STOCK{i:02}.TEST").parse().unwrap())
                .collect(),
            timestamps: (0..rows.len())
                .map(|i| OnlyTimestamp::from_unix_nanos(i.into()))
                .collect(),
            values,
        }
    }

    fn factor(&self) -> SeriesRef<'_> {
        SeriesRef {
            axis: EvaluationAxis {
                snapshot: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                content_digest: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                instruments: &self.instruments,
                timestamps: &self.timestamps,
                warmup: 0,
            },
            name: "signal",
            fingerprint: "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc",
            values: &self.values,
        }
    }
}

#[test]
fn return_missingness_changes_coverage_but_leaves_signal_groups_and_weights_fixed() {
    use DiagnosticStatus::*;

    let panel = Panel::new(&[&["-2", "-1", "0", "1", "2"], &["-2", "-1", "0", "1", "2"]]);
    let a = matrix(&[
        &["-0.2", "-0.1", "", "0.1", "0.2"],
        &["-0.2", "-0.1", "0", "0.1", "0.2"],
    ]);
    let b = matrix(&[
        &["-0.2", "", "", "0.1", "0.2"],
        &["-0.2", "-0.1", "0", "0.1", "0.2"],
    ]);
    let targets = [
        DiagnosticsTarget {
            values: &a,
            available: None,
        },
        DiagnosticsTarget {
            values: &b,
            available: None,
        },
    ];
    let (signal, returns) = evaluate_diagnostics(
        panel.factor(),
        None,
        2,
        &[2],
        2,
        &[PriorObservation::NoPrehistory, PriorObservation::Present(0)],
        &targets,
    )
    .unwrap();
    let first = &returns[0].rows[0];
    assert_eq!(signal.rows[0].quantile_member_counts, [2, 3]);
    assert_eq!(first.quantiles[0].mean_return.value, Some(decimal("-0.15")));
    assert_eq!(first.quantiles[1].mean_return.value, Some(decimal("0.15")));
    assert_eq!(first.quantiles[1].observed_returns, 2);
    assert_eq!(first.spread.value, Some(decimal("0.3")));
    assert_eq!(first.weighted.nonzero_weight_count, 4);
    assert_eq!(first.weighted.missing_weight_count, 0);
    assert_eq!(
        first.weighted.portfolio_return.value,
        Some(decimal("0.166666666667"))
    );

    let second = &returns[1].rows[0];
    assert_eq!(second.quantiles[0].member_count, 2);
    assert_eq!(second.quantiles[0].observed_returns, 1);
    assert_eq!(second.quantiles[0].mean_return.value, Some(decimal("-0.2")));
    assert_eq!(second.spread.value, Some(decimal("0.35")));
    assert_eq!(
        second.weighted.portfolio_return.status,
        MissingWeightedReturns
    );
    assert_eq!(second.weighted.missing_weight_count, 1);
    assert_eq!(
        second.weighted.missing_weight_exposure,
        Some(decimal("0.166666666667"))
    );
    assert_eq!(returns[0].rows[1], returns[1].rows[1]);
    assert_eq!(
        signal.rows[1].top_k_turnover[0].members.turnover.value,
        Some(decimal("0"))
    );
}

#[test]
fn tied_quantiles_keep_boundary_members_together_and_top_k_uses_identity() {
    use DiagnosticStatus::*;

    let panel = Panel::new(&[
        &["1", "2", "2", "3"],
        &["1", "2", "2", "4"],
        &["5", "5", "5", "5"],
        &["1", "", "", ""],
    ]);
    let target = matrix(&[&["-0.1", "0.1", "0.2", "0.3"][..]; 4]);
    let selection = vec![
        vec![true, true, true, true],
        vec![true, false, true, true],
        vec![true, true, true, true],
        vec![true, true, true, true],
    ];
    let (signal, returns) = evaluate_diagnostics(
        panel.factor(),
        Some(&selection),
        3,
        &[2],
        2,
        &[
            PriorObservation::NoPrehistory,
            PriorObservation::Present(0),
            PriorObservation::Present(1),
            PriorObservation::Present(2),
        ],
        &[DiagnosticsTarget {
            values: &target,
            available: None,
        }],
    )
    .unwrap();
    assert_eq!(signal.rows[0].quantile_member_counts, [1, 2, 1]);
    let turnover = &signal.rows[1].top_k_turnover[0];
    assert_eq!(turnover.previous_boundary_tie_count, Some(2));
    assert_eq!(turnover.members.entrants, Some(1));
    assert_eq!(turnover.members.exits, Some(1));
    assert_eq!(turnover.members.turnover.value, Some(decimal("0.5")));

    let constant = &returns[0].rows[2];
    assert_eq!(signal.rows[2].quantile_member_counts, [0, 4, 0]);
    assert_eq!(constant.quantiles[0].mean_return.status, EmptyGroup);
    assert_eq!(constant.weighted.portfolio_return.status, ZeroGrossExposure);
    assert_eq!(constant.spread.status, IncompleteSpread);
    assert_eq!(
        returns[0].rows[3].quantiles[2].mean_return.status,
        InsufficientMembers
    );
    assert_eq!(
        signal.rows[3].top_k_turnover[0].members.turnover.status,
        InsufficientTopKMembers
    );
}

#[test]
fn lagged_ranks_are_formed_on_each_universe_and_never_bridge_missing_periods() {
    use DiagnosticStatus::*;

    let panel = Panel::new(&[
        &["1", "3", "4", "2", "0"],
        &["1", "2", "4", "0", "3"],
        &["1", "2", "4", "0", "3"],
        &["1", "2", "4", "0", "3"],
    ]);
    let selection = vec![
        vec![true, true, true, true, false],
        vec![true, true, true, false, true],
        vec![true, true, true, false, true],
        vec![false, false, false, false, true],
    ];
    let (signal, _) = evaluate_diagnostics(
        panel.factor(),
        Some(&selection),
        2,
        &[2],
        2,
        &[
            PriorObservation::NoPrehistory,
            PriorObservation::Missing,
            PriorObservation::Present(0),
            PriorObservation::GridUnavailable,
        ],
        &[],
    )
    .unwrap();
    assert_eq!(signal.rows[0].rank_autocorrelation.status, NoPrehistory);
    assert_eq!(
        signal.rows[1].rank_autocorrelation.status,
        PriorObservationMissing
    );
    assert_eq!(signal.rows[2].prior_observation_index, Some(0));
    assert_eq!(signal.rows[2].common_rank_count, Some(3));
    assert_eq!(
        signal.rows[2].rank_autocorrelation.value,
        Some(decimal("0.928571428571"))
    );
    assert_eq!(signal.rows[2].quantile_turnover[0].entrants, Some(1));
    assert_eq!(signal.rows[2].quantile_turnover[1].exits, Some(1));
    assert_eq!(signal.rows[3].rank_autocorrelation.status, GridUnavailable);
}

#[test]
fn monotonicity_compares_layer_means_over_common_dates_only() {
    let panel = Panel::new(&[&["1", "2", "3", "4", "5", "6"][..]; 3]);
    let target = matrix(&[
        &["0.1", "0.1", "0.3", "0.3", "0.4", "0.4"],
        &["0.9", "0.9", "0.9", "0.9", "", ""],
        &["0.3", "0.3", "0.2", "0.2", "0.1", "0.1"],
    ]);
    let (_, returns) = evaluate_diagnostics(
        panel.factor(),
        None,
        3,
        &[],
        2,
        &[PriorObservation::GridUnavailable; 3],
        &[DiagnosticsTarget {
            values: &target,
            available: Some(&[true, true, false]),
        }],
    )
    .unwrap();
    let report = &returns[0];
    let monotonicity = &report.monotonicity;
    assert_eq!(monotonicity.common_periods, 1);
    assert_eq!(
        monotonicity.mean_returns,
        [
            Some(decimal("0.1")),
            Some(decimal("0.3")),
            Some(decimal("0.4"))
        ]
    );
    assert_eq!(monotonicity.spearman.value, Some(decimal("1")));
    assert_eq!(monotonicity.adjacent_increases, 2);
    assert_eq!(report.quantile_statistics[0].mean, Some(decimal("0.5")));
    assert_eq!(
        report.rows[1].quantiles[2].mean_return.status,
        DiagnosticStatus::NoObservedReturns
    );
    assert_eq!(
        report.rows[2].weighted.portfolio_return.status,
        DiagnosticStatus::ReturnUnavailable
    );
    assert_eq!(report.rows[2].quantiles[0].observed_returns, 0);
}

#[test]
fn empty_prior_and_disjoint_universes_have_distinct_states() {
    use DiagnosticStatus::*;

    let panel = Panel::new(&[&["1", "2", "", ""], &["", "", "", ""], &["", "", "3", "4"]]);
    let (signal, _) = evaluate_diagnostics(
        panel.factor(),
        None,
        2,
        &[1],
        2,
        &[
            PriorObservation::NoPrehistory,
            PriorObservation::Present(0),
            PriorObservation::Present(0),
        ],
        &[],
    )
    .unwrap();
    assert_eq!(
        signal.rows[1].quantile_turnover[1].turnover.status,
        CurrentGroupEmpty
    );
    assert_eq!(
        signal.rows[2].rank_autocorrelation.status,
        InsufficientCommonMembers
    );
    assert_eq!(
        signal.rows[2].top_k_turnover[0].members.turnover.value,
        Some(decimal("1"))
    );
}

#[test]
fn permuting_untied_members_preserves_diagnostics_and_decreasing_monotonicity() {
    let panel = Panel::new(&[&["1", "2", "3", "4"], &["4", "3", "2", "1"]]);
    let permuted = Panel::new(&[&["3", "1", "4", "2"], &["2", "4", "1", "3"]]);
    let returns = matrix(&[&["0.4", "0.3", "0.2", "0.1"], &["0.1", "0.2", "0.3", "0.4"]]);
    let permuted_returns = matrix(&[&["0.2", "0.4", "0.1", "0.3"], &["0.3", "0.1", "0.4", "0.2"]]);
    let evaluate = |panel: &Panel, values: &[Vec<Cell>]| {
        evaluate_diagnostics(
            panel.factor(),
            None,
            2,
            &[2],
            2,
            &[PriorObservation::NoPrehistory, PriorObservation::Present(0)],
            &[DiagnosticsTarget {
                values,
                available: None,
            }],
        )
        .unwrap()
    };
    let original = evaluate(&panel, &returns);
    assert_eq!(original, evaluate(&permuted, &permuted_returns));
    assert_eq!(
        original.1[0].monotonicity.spearman.value,
        Some(decimal("-1"))
    );
    assert_eq!(original.1[0].monotonicity.adjacent_decreases, 1);
    assert_eq!(
        original.0.rows[1].rank_autocorrelation.value,
        Some(decimal("-1"))
    );
}
