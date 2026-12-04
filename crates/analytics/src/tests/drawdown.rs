use super::*;

const DAY: i128 = 86_400_000_000_000;

fn value(value: &str) -> Metric<OnlyDecimal> {
    Metric::Value(value.parse().unwrap())
}

fn daily(equities: &[&str]) -> Vec<EquityPoint> {
    equities
        .iter()
        .enumerate()
        .map(|(index, amount)| EquityPoint {
            time_nanos: index as i128 * DAY,
            sequence: index as u64,
            equity: amount.parse().unwrap(),
        })
        .collect()
}

#[test]
fn distinguishes_recovered_open_and_same_time_intervals() {
    let points = daily(&["100", "120", "90", "120"]);
    let report = analyze_equity(&points).unwrap();
    assert_eq!(report.maximum_drawdown, value("-0.25"));
    assert_eq!(report.basis, DrawdownBasis::RawEquity);
    assert_eq!(report.observation_count, 4);
    let interval = report.interval.unwrap();
    assert_eq!((interval.peak.sequence, interval.trough.sequence), (1, 2));
    assert_eq!(interval.recovery.unwrap().sequence, 3);
    assert_eq!(interval.duration_nanos, 2 * DAY);
    assert_eq!(interval.recovery_time_nanos, Some(DAY));
    let open = analyze_equity(&points[..3]).unwrap().interval.unwrap();
    assert_eq!(open.duration_nanos, DAY);
    assert_eq!(open.recovery, None);
    assert_eq!(open.recovery_time_nanos, None);

    let mut points = daily(&["100", "80", "100"]);
    for point in &mut points {
        point.time_nanos = 0;
    }
    let report = analyze_equity(&points).unwrap();
    assert_eq!(report.maximum_drawdown, value("-0.2"));
    let interval = report.interval.unwrap();
    assert_eq!(interval.recovery.unwrap().sequence, 2);
    assert_eq!(
        (interval.duration_nanos, interval.recovery_time_nanos),
        (0, Some(0))
    );
}

#[test]
fn chooses_latest_equal_peak_and_earliest_equal_trough() {
    let points = daily(&["100", "80", "100", "100", "80", "80", "100"]);
    let interval = analyze_equity(&points).unwrap().interval.unwrap();
    assert_eq!((interval.peak.sequence, interval.trough.sequence), (0, 1));
    assert_eq!(interval.recovery.unwrap().sequence, 2);
    let points = daily(&["100", "100", "80", "80", "110", "111"]);
    let interval = analyze_equity(&points).unwrap().interval.unwrap();
    assert_eq!((interval.peak.sequence, interval.trough.sequence), (1, 2));
    assert_eq!(interval.recovery.unwrap().sequence, 4);
    assert_eq!(interval.recovery_time_nanos, Some(2 * DAY));
}

#[test]
fn selects_the_deeper_interval_before_rounding_depth() {
    let points = daily(&[
        "100",
        "99.999999999999999999",
        "100",
        "99.999999999999999998",
        "100",
    ]);
    let report = analyze_equity(&points).unwrap();
    assert_eq!(report.maximum_drawdown, value("0"));
    assert_eq!(report.interval.unwrap().trough.sequence, 3);
}

#[test]
fn distinguishes_empty_nonpositive_and_nondeclining_paths() {
    for (values, expected) in [
        (&[][..], Metric::Unavailable(UnavailableReason::EmptySample)),
        (
            &["-1", "0"][..],
            Metric::Unavailable(UnavailableReason::NoPositiveBasis),
        ),
        (&["0", "1", "2"][..], value("0")),
        (&["100", "200"][..], value("0")),
    ] {
        let report = analyze_equity(&daily(values)).unwrap();
        assert_eq!(report.maximum_drawdown, expected);
        assert_eq!(report.interval, None);
    }
    let report = analyze_equity(&daily(&["0", "1", "-1"])).unwrap();
    assert_eq!(report.maximum_drawdown, value("-2"));
    assert_eq!(report.interval.unwrap().peak.sequence, 1);
}

#[test]
fn rejects_invalid_order_and_unrepresentable_durations() {
    let mut points = daily(&["100", "80"]);
    points[1].sequence = 0;
    assert!(matches!(
        analyze_equity(&points),
        Err(AnalyticsError::InvalidInput(_))
    ));
    points[1].sequence = 1;
    points[1].time_nanos = -1;
    assert!(matches!(
        analyze_equity(&points),
        Err(AnalyticsError::InvalidInput(_))
    ));
    points[0].time_nanos = i128::MIN;
    points[1].time_nanos = i128::MAX;
    assert!(matches!(
        analyze_equity(&points),
        Err(AnalyticsError::Numeric(_))
    ));
}
