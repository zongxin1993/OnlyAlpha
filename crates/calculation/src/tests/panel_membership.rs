use crate::factor_expr::FactorExpr;
use onlyalpha_operators::algebra::Decimal;
use std::collections::BTreeMap;

type Cell = Option<Decimal>;
type Series = BTreeMap<String, Vec<Cell>>;

fn d(value: &str) -> Cell {
    Some(value.parse().unwrap())
}

fn prices() -> Vec<Series> {
    [["1", "2", "4"], ["2", "5", "20"], ["999", "1000", "2000"]]
        .into_iter()
        .map(|prices| BTreeMap::from([("close".into(), prices.into_iter().map(d).collect())]))
        .collect()
}

fn row(panel: &[Series], time: usize) -> Vec<BTreeMap<String, Cell>> {
    panel
        .iter()
        .map(|columns| BTreeMap::from([("close".into(), columns["close"][time].clone())]))
        .collect()
}

#[test]
fn both_kernels_match_independent_dynamic_membership_values() {
    let panel = prices();
    let rotating = [
        vec![true, true, false],
        vec![false, true, true],
        vec![false, true, true],
    ];
    let sparse = [
        vec![true, true, false],
        vec![false; 3],
        vec![false, false, true],
    ];
    let cases = [
        (
            "CSDemean(CSRank($close))",
            &rotating,
            [
                vec![d("-0.5"), d("0.5"), None],
                vec![None, d("-0.5"), d("0.5")],
                vec![None, d("-0.5"), d("0.5")],
            ],
        ),
        (
            "CSRank(1)",
            &sparse,
            [
                vec![d("0.5"), d("0.5"), None],
                vec![None; 3],
                vec![None, None, d("0.5")],
            ],
        ),
        (
            "CSDemean(Mean($close,2))",
            &rotating,
            [
                vec![None; 3],
                vec![None, d("-498"), d("498")],
                vec![None, d("-743.75"), d("743.75")],
            ],
        ),
        (
            "Mean(CSDemean(CSRank($close)),2)",
            &rotating,
            [
                vec![None; 3],
                vec![None, d("0"), None],
                vec![None, d("-0.5"), d("0.5")],
            ],
        ),
    ];
    for (expression, members, expected) in cases {
        let factor = FactorExpr::compile(expression).unwrap();
        let vector = factor
            .evaluate_panel_with_membership(&panel, members)
            .unwrap();
        let mut event = factor.panel_event_executor(3).unwrap();
        for (time, mask) in members.iter().enumerate() {
            let vector_row: Vec<_> = vector.iter().map(|series| series[time].clone()).collect();
            let mut replay = factor.panel_event_executor(3).unwrap();
            let checkpoint = event.capture_state();
            let market = row(&panel, time);
            assert!(event.step_with_membership(&market, &[true]).is_err());
            assert_eq!(event.capture_state(), checkpoint);
            replay.restore_state(checkpoint).unwrap();
            assert_eq!(vector_row, expected[time]);
            assert_eq!(
                event.step_with_membership(&market, mask).unwrap(),
                expected[time]
            );
            assert_eq!(
                replay.step_with_membership(&market, mask).unwrap(),
                expected[time]
            );
        }
    }
}

#[test]
fn unknown_membership_keeps_market_windows_and_never_makes_up_a_section() {
    let panel = prices();
    let factor = FactorExpr::compile("CSDemean(Mean($close,2))").unwrap();
    let pure = FactorExpr::compile("Mean($close,2)").unwrap();
    let mut event = factor.panel_event_executor(3).unwrap();
    let mut pure = pure.panel_event_executor(3).unwrap();
    let first = row(&panel, 0);
    let gap = row(&panel, 1);
    let resumed = row(&panel, 2);
    event
        .step_with_membership(&first, &[true, true, false])
        .unwrap();
    pure.step_with_membership(&first, &[true, true, false])
        .unwrap();
    assert_eq!(
        event.step_without_cross_section(&gap).unwrap(),
        vec![None; 3]
    );
    assert_eq!(
        pure.step_without_cross_section(&gap).unwrap(),
        [d("1.5"), d("3.5"), d("999.5")]
    );
    let mut recovered = factor.panel_event_executor(3).unwrap();
    recovered.restore_state(event.capture_state()).unwrap();
    assert_eq!(
        recovered
            .step_with_membership(&resumed, &[false, true, true])
            .unwrap(),
        [None, d("-743.75"), d("743.75")]
    );
}
