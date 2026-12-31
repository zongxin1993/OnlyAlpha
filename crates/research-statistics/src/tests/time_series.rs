use super::bootstrap::{quantize, sample, uniform};
use super::*;
use bigdecimal::num_bigint::BigInt;

fn plan(rows: usize) -> Plan {
    let end_ns = 10 * rows as i64;
    Plan {
        dataset: "a".repeat(64),
        feature_result: "b".repeat(64),
        target_result: "c".repeat(64),
        factor_revision: "d".repeat(64),
        approved_study: "e".repeat(64),
        start_ns: 0,
        end_ns,
        bar_ns: 10,
        horizon_bars: 1,
        expected_block_length: 2,
        replicates: 400,
        confidence_bps: 8000,
        seed: [7; 32],
        family: [Metric::Pearson, Metric::Spearman]
            .map(|metric| Comparison {
                start_ns: 0,
                end_ns,
                horizon_bars: 1,
                metric,
            })
            .to_vec(),
    }
}

fn observations(rows: usize) -> Vec<Observation> {
    (0..rows)
        .map(|i| Observation {
            timestamp_ns: 10 * i as i64,
            feature: Some((i % 7).to_string()),
            target: Some(((i * i + 2 * i) % 17).to_string()),
        })
        .collect()
}

// 模拟十纳秒网格和同一冻结研究的两个等长样本。
fn plans(start: i64, n: usize) -> [Plan; 2] {
    let mut dev = plan(n);
    let width = dev.end_ns;
    dev.start_ns = start;
    dev.end_ns = start + width;
    dev.family = [start, start + width]
        .into_iter()
        .flat_map(|at| {
            [Metric::Pearson, Metric::Spearman].map(|metric| Comparison {
                start_ns: at,
                end_ns: at + width,
                horizon_bars: 1,
                metric,
            })
        })
        .collect();
    let mut oos = dev.clone();
    oos.start_ns += width;
    oos.end_ns += width;
    oos.family.reverse();
    [dev, oos]
}

fn describe(start: i64, n: usize, rows: &[Observation]) -> Descriptive {
    let [dev, oos] = plans(start, n);
    let split = rows.partition_point(|r| r.timestamp_ns < oos.start_ns);
    Descriptive::new([(dev, &rows[..split]), (oos, &rows[split..])]).unwrap()
}

#[test]
fn descriptive_reuses_development_cutoffs_and_preserves_gaps() {
    let mut rows = observations(20);
    for (i, row) in rows.iter_mut().enumerate() {
        row.target = Some((i % 10).to_string());
        row.feature = Some(
            if i < 10 {
                i
            } else {
                [9, 0, 1, 9, 4, 8, 1, 0, 1, 1][i - 10]
            }
            .to_string(),
        );
    }
    rows[11].target = None;
    rows[12].feature = None;
    rows.remove(17);
    let result = describe(0, 10, &rows).distribution().unwrap();
    assert_eq!(result["boundaries"], json!(["1", "3", "5", "7"]));
    let dev = &result["samples"][0];
    assert_eq!(dev["adjacent_pairs"], "9");
    assert_eq!(dev["transition_rate"], "0.444444444444");
    assert_eq!(dev["autocorrelation"]["decimal_value"], "1");
    assert_eq!(dev["buckets"][4]["complete_pairs"], "1");
    assert_eq!(dev["spread"], "7.5");
    let oos = &result["samples"][1];
    assert_eq!(oos["missing_signals"], "2");
    assert_eq!(oos["missing_targets"], "1");
    assert_eq!(oos["boundary_exclusions"], "1");
    assert_eq!(oos["signal_count"], "8");
    assert_eq!(oos["adjacent_pairs"], "5");
    assert_eq!(oos["transitions"], "4");
    assert_eq!(oos["transition_rate"], "0.8");
    assert_eq!(
        oos["buckets"][0],
        json!({"level":"1","signal_count":"4","complete_pairs":"2","mean_return":"7"})
    );
    assert_eq!(oos["buckets"][4]["mean_return"], "2.666666666667");
    assert_eq!(oos["spread"], "-4.333333333333");
}

#[test]
fn descriptive_handles_ties_empty_development_and_single_rounding() {
    let mut rows = observations(20);
    for (i, row) in rows.iter_mut().enumerate() {
        row.feature = Some(if i < 8 {
            "-0.00".into()
        } else {
            (i - 7).to_string()
        });
        row.target = Some(
            if i < 8 {
                "-0.0000000000015"
            } else {
                "-0.0000000000005"
            }
            .to_owned(),
        );
    }
    let result = describe(0, 10, &rows).distribution().unwrap();
    assert_eq!(result["boundaries"], json!(["0", "0", "0", "0"]));
    let dev = &result["samples"][0];
    assert_eq!(dev["buckets"][0]["signal_count"], "8");
    assert_eq!(dev["buckets"][0]["mean_return"], "-0.000000000002");
    assert!(dev["buckets"][1]["mean_return"].is_null());
    assert_eq!(dev["buckets"][4]["mean_return"], "0");
    assert_eq!(dev["spread"], "0.000000000001");
    assert!(result["samples"][1]["spread"].is_null());
    for row in &mut rows[..10] {
        row.feature = None;
    }
    let result = describe(0, 10, &rows).distribution().unwrap();
    assert_eq!(result["boundaries"], json!([]));
    let oos = &result["samples"][1];
    assert_eq!(oos["signal_count"], "10");
    assert_eq!(oos["autocorrelation"]["decimal_value"], "1");
    assert_eq!(oos["buckets"].as_array().unwrap().len(), 5);
    assert!(
        oos["buckets"]
            .as_array()
            .unwrap()
            .iter()
            .all(|b| b["signal_count"] == "0" && b["mean_return"].is_null())
    );
    assert!(oos["transition_rate"].is_null());
}

#[test]
fn horizon_views_distinguish_signal_changes_from_return_sample_changes() {
    let mut rows = observations(20);
    for row in &mut rows {
        row.target = Some("1".into());
    }
    rows[0].feature = None;
    rows[9].target = Some("90".into());
    for row in &mut rows[10..] {
        row.target = None;
    }
    let original = describe(0, 10, &rows);
    assert_eq!(original.mean_returns(), [Some("1".into()), None]);
    rows[9].feature = None;
    let tail = describe(0, 10, &rows);
    assert!(!original.same_signals(&tail));
    assert!(original.same_return_sample(&tail));
    rows[2].target = Some("1.5".into());
    let changed = describe(0, 10, &rows);
    assert!(tail.same_signals(&changed));
    assert!(!tail.same_return_sample(&changed));
    assert_eq!(changed.mean_returns()[0].as_deref(), Some("1.0625"));
    // 相同数量、相同收益、不同入样时刻。
    rows[2].target = Some("1".into());
    rows[0].feature = Some("0".into());
    rows[1].feature = None;
    assert!(!tail.same_return_sample(&describe(0, 10, &rows)));
}

#[test]
fn descriptive_pairs_features_by_role_and_time_even_without_targets() {
    let mut rows = observations(11);
    for (i, row) in rows.iter_mut().enumerate() {
        row.feature = Some([0, 1, 1, 2, 3, 4, 4, 4, 4, 4, 4][i].to_string());
        row.target = None;
    }
    let left = describe(0, 5, &rows[..10]);
    for (i, row) in rows.iter_mut().enumerate() {
        row.feature = Some(i.to_string());
    }
    rows[7].feature = None;
    rows.remove(8);
    let right = describe(10, 5, &rows[1..]);
    let pairs = left.correlations(&right).unwrap();
    let dev = &pairs[0];
    assert_eq!(dev["start_ns"], "10");
    assert_eq!(dev["end_ns"], "50");
    assert_eq!(dev["complete_pairs"], "4");
    assert_eq!(dev["pearson"]["decimal_value"], "0.943879807449");
    assert_eq!(dev["spearman"]["decimal_value"], "0.948683298051");
    assert_eq!(pairs[1]["common_rows"], "3");
    assert_eq!(pairs[1]["complete_pairs"], "2");
    assert_eq!(
        pairs[1]["pearson"],
        json!({"status":"ZERO_VARIANCE_FEATURE","decimal_value":null})
    );
    assert_eq!(
        right.correlations(&left).unwrap()[1]["spearman"]["status"],
        "ZERO_VARIANCE_TARGET"
    );
    let disjoint = left.correlations(&describe(50, 5, &rows[5..])).unwrap();
    for sample in disjoint.as_array().unwrap() {
        assert!(sample["start_ns"].is_null() && sample["end_ns"].is_null());
        assert_eq!(sample["common_rows"], "0");
        assert_eq!(sample["spearman"]["status"], "INSUFFICIENT_PAIRS");
    }
}

#[test]
fn descriptive_rejects_changed_plan_discontinuous_or_unverified_rows() {
    let [dev, oos] = plans(0, 5);
    let mut rows = observations(10);
    let new = |plan, rows: &[Observation]| {
        Descriptive::new([(dev.clone(), &rows[..5]), (plan, &rows[5..])])
    };
    assert!(new(oos.clone(), &rows).is_ok());
    let mut other = oos.clone();
    other.dataset = "1".repeat(64);
    assert!(new(other, &rows).is_err());
    assert!(new(dev.clone(), &rows).is_err());
    rows[9].target = Some("3e-2".into());
    assert!(new(oos.clone(), &rows).is_err());
    rows[9].target = None;
    rows[8].timestamp_ns = 90;
    assert!(new(oos, &rows).is_err());
}

#[test]
fn blend_requires_canonical_nonzero_weights_and_exact_unit_gross() {
    let validate = Descriptive::validate_weights;
    assert!(validate(&["0.5", "-0.5"]).is_ok());
    assert!(validate(&["0.125"; 8]).is_ok());
    assert!(validate(&["-0.999999999999999999", "0.000000000000000001"]).is_ok());
    for invalid in [
        "0.50",
        "+0.5",
        "00.5",
        "5e-1",
        "0.5 ",
        ".5",
        "0.5000000000000000001",
        "0.499999999999999999",
        "0.500000000000000001",
        "0.5.1",
        "０.５",
    ] {
        assert!(validate(&[invalid, "0.5"]).is_err(), "{invalid}");
    }
    assert!(validate(&["0", "0.5", "0.5"]).is_err());
    assert!(validate(&["-0.0", "0.5", "0.5"]).is_err());
    assert!(validate(&["1"]).is_err());
    assert!(
        validate(&[
            "0.1", "0.1", "0.1", "0.1", "0.1", "0.1", "0.1", "0.1", "0.2"
        ])
        .is_err()
    );
    assert!(Descriptive::blend(&[]).is_err());
}

#[test]
fn blend_rounds_the_full_signed_sum_once_at_q18() {
    let constant = |value: &str| {
        let mut rows = observations(10);
        for row in &mut rows {
            row.feature = Some(value.to_owned());
        }
        describe(0, 5, &rows)
    };
    let maximum = "99999999999999999999.999999999999999999";
    let small = "0.000000000000000001";
    for (a, b, expected) in [
        (maximum, maximum, maximum),
        (small, small, small),
        (small, "0", "0"),
        ("-0.000000000000000003", "0", "-0.000000000000000002"),
        ("0.000000000000000005", "0", "0.000000000000000002"),
    ] {
        let report = Descriptive::blend(&[(&constant(a), "0.5"), (&constant(b), "0.5")]).unwrap();
        assert_eq!(
            Descriptive::weighted_signal(&[(a, "0.5"), (b, "0.5")]).unwrap(),
            expected
        );
        assert_eq!(
            report["combination"]["boundaries"],
            json!([expected, expected, expected, expected])
        );
    }
    let inputs = [constant("3"), constant("20"), constant("8")];
    let weighted = [
        (&inputs[0], "0.2"),
        (&inputs[1], "0.3"),
        (&inputs[2], "-0.5"),
    ];
    let report = Descriptive::blend(&weighted).unwrap();
    assert_eq!(
        Descriptive::weighted_signal(&[("3", "0.2"), ("20", "0.3"), ("8", "-0.5")]).unwrap(),
        "2.6"
    );
    assert!(Descriptive::weighted_signal(&[("0", "0.5"), ("0", "-0.4")]).is_err());
    assert!(Descriptive::weighted_signal(&[("0", "0.5"), ("1e-5", "-0.5")]).is_err());
    assert_eq!(
        report["combination"]["boundaries"],
        json!(["2.6", "2.6", "2.6", "2.6"])
    );
    let reversed = Descriptive::blend(&[weighted[2], weighted[1], weighted[0]]).unwrap();
    assert_eq!(reversed["combination"], report["combination"]);
    assert_eq!(reversed["components"][2], report["components"][0]);
    assert_eq!(reversed["components"][0], report["components"][2]);
}

#[test]
fn blend_intersects_roles_and_masks_every_series_before_binning() {
    let mut rows = observations(13);
    for (i, row) in rows.iter_mut().enumerate() {
        row.feature = Some(i.to_string());
        row.target = Some(i.to_string());
    }
    let left = describe(0, 6, &rows[..12]);
    for (i, row) in rows.iter_mut().enumerate() {
        row.feature = Some(format!("-{i}"));
    }
    rows[2].feature = None;
    rows[3].target = None;
    rows[6].target = Some("999".into()); // 右侧开发段与左侧样本外段不混用。
    rows.remove(8);
    let right = describe(10, 6, &rows[1..]);
    let report = Descriptive::blend(&[(&left, "0.5"), (&right, "-0.5")]).unwrap();
    // 两个信号 x 和 -x 各占一半，第二项取负，合成后正好得到 x。
    let combination = &report["combination"];
    assert_eq!(combination, &report["components"][0]);
    assert_eq!(combination["boundaries"], json!(["1", "3", "4", "5"]));
    assert_eq!(
        report["components"][1]["boundaries"],
        json!(["-5", "-4", "-3", "-1"])
    );
    for (view, slope) in [(combination, "1"), (&report["components"][1], "-1")] {
        for (role, start, end, count, mean) in [
            (0, "10", "60", "2", "2.5"),
            (1, "70", "120", "3", "8.666666666667"),
        ] {
            let row = &view["samples"][role];
            assert_eq!(row["start_ns"], start);
            assert_eq!(row["end_ns"], end);
            assert_eq!(row["signal_count"], "4");
            assert_eq!(row["missing_signals"], "1");
            assert_eq!(row["boundary_exclusions"], "1");
            assert_eq!(row["adjacent_pairs"], "2");
            assert_eq!(row["complete_pairs"], count);
            assert_eq!(row["mean_return"], mean);
            for key in ["pearson", "spearman"] {
                assert_eq!(row[key], json!({"status":"VALID","decimal_value":slope}));
            }
        }
        assert_eq!(view["samples"][0]["missing_targets"], "1");
        assert_eq!(view["samples"][1]["missing_targets"], "0");
    }
}

#[test]
fn blend_rejects_disjoint_axes_mixed_horizons_and_inconsistent_returns() {
    let mut rows = observations(10);
    let left = describe(0, 5, &rows);
    let rejects = |right: Descriptive| {
        assert!(Descriptive::blend(&[(&left, "0.3"), (&right, "0.7")]).is_err());
    };
    rejects(describe(1, 5, &[]));
    rejects(describe(50, 5, &[]));
    let [dev, oos] = plans(0, 5).map(|mut p| {
        p.horizon_bars = 2;
        p.expected_block_length = 3;
        for comparison in &mut p.family {
            comparison.horizon_bars = 2;
        }
        p
    });
    rejects(Descriptive::new([(dev, &rows[..5]), (oos, &rows[5..])]).unwrap());
    rows[1].target = Some("99".into());
    rejects(describe(0, 5, &rows));
    rows[1].feature = None;
    rejects(describe(0, 5, &rows));
    let empty = describe(0, 5, &[]);
    let result = Descriptive::blend(&[(&left, "0.5"), (&empty, "0.5")]).unwrap();
    assert_eq!(result["combination"]["boundaries"], json!([]));
    let sample = &result["components"][0]["samples"][0];
    assert_eq!(sample["signal_count"], "0");
    assert_eq!(sample["missing_signals"], "5");
    assert_eq!(sample["missing_targets"], "0");
    assert_eq!(sample["boundary_exclusions"], "0");
    assert_eq!(sample["complete_pairs"], "0");
    assert!(sample["mean_return"].is_null());
    assert_eq!(
        sample["pearson"],
        json!({"status":"INSUFFICIENT_PAIRS","decimal_value":null})
    );
}

#[test]
fn tied_ranks_use_only_pairs_whose_exit_precedes_the_boundary() {
    let mut rows = observations(5);
    for (i, x) in [1, 1, 2, 3, 999].into_iter().enumerate() {
        rows[i].feature = Some(x.to_string());
        rows[i].target = Some((i + 1).to_string());
    }
    let first = evaluate(&plan(5), &rows).unwrap();
    // 7 / sqrt(55) 和 9 / sqrt(90)。
    assert_eq!(first.pearson().point, Point::EstimateQ12(943_879_807_449));
    assert_eq!(first.spearman().point, Point::EstimateQ12(948_683_298_051));
    assert_eq!(first.pearson().interval, Interval::InsufficientPairs);
    assert_eq!(first.diagnostics().complete_pairs, 4);
    assert_eq!(first.diagnostics().boundary_exclusions, 1);
    rows[4].target = Some("-999".into());
    let second = evaluate(&plan(5), &rows).unwrap();
    assert_eq!(first.pearson(), second.pearson());
    assert_eq!(first.spearman(), second.spearman());
    assert_ne!(first.input_digest(), second.input_digest());
}

#[test]
fn segment_pair_counts_do_not_reuse_the_full_window() {
    let rows = observations(10);
    let whole = evaluate(&plan(10), &rows).unwrap();
    assert_eq!(whole.diagnostics().complete_pairs, 9);
    let mut segment = plan(5);
    for mut comparison in segment.family.clone() {
        comparison.start_ns = 50;
        comparison.end_ns = 100;
        segment.family.push(comparison);
    }
    let first = evaluate(&segment, &rows[..5]).unwrap();
    segment.start_ns = 50;
    segment.end_ns = 100;
    let last = evaluate(&segment, &rows[5..]).unwrap();
    assert_eq!(first.diagnostics().complete_pairs, 4);
    assert_eq!(last.diagnostics().complete_pairs, 4);
    assert_ne!(first.plan_digest(), last.plan_digest());
}

#[test]
fn long_window_uses_preregistered_family_and_reranks_each_paired_resample() {
    let rows = observations(100);
    let mut p = plan(100);
    p.expected_block_length = 5;
    p.confidence_bps = 9500;
    for mut c in p.family.clone() {
        c.start_ns = 1000;
        c.end_ns = 2000;
        p.family.push(c);
    }
    let coarse = evaluate(&p, &rows).unwrap();
    assert_eq!(coarse.pearson().interval, Interval::TailResolution);
    assert_eq!(coarse.spearman().interval, Interval::TailResolution);
    p.replicates = 4096;
    let report = evaluate(&p, &rows).unwrap();
    assert_eq!(report.diagnostics().complete_pairs, 99);
    assert_eq!(report.pearson().point, Point::EstimateQ12(-32_996_228_639));
    assert_eq!(report.spearman().point, Point::EstimateQ12(-31_031_788_244));
    // 独立向量以各列中心化整数的内积求相关，二分查找 Q12，取第 25、4072 项。
    assert_eq!(
        report.pearson().interval,
        Interval::Bounds {
            lower_q12: -250_997_337_850,
            upper_q12: 202_501_458_142
        }
    );
    assert_eq!(
        report.spearman().interval,
        Interval::Bounds {
            lower_q12: -249_359_369_302,
            upper_q12: 206_433_494_059
        }
    );
    assert_ne!(coarse.plan_digest(), report.plan_digest());
}

#[test]
fn decimal_38_18_rejects_corrupt_strings_even_in_excluded_tail() {
    let mut rows = observations(5);
    for bad in [
        "",
        "+1",
        "-",
        "1.",
        ".2",
        "1e0",
        " 1",
        "1 ",
        "1.0.0",
        "NaN",
        "０",
        "123456789012345678901",
        "0.0000000000000000001",
    ] {
        rows[4].target = Some(bad.into());
        assert_eq!(
            evaluate(&plan(5), &rows),
            Err(error("RESEARCH_TIME_SERIES_NUMBER")),
            "{bad}"
        );
    }
    for v in ["123456789012345678901", "0.0000000000000000001"] {
        assert!(calculation_value(&v.parse().unwrap()).is_err());
    }
    for (value, normalized) in [
        ("-0.0", "0"),
        ("1.0000000000000000000", "1"),
        (
            "-99999999999999999999.000000000000000001",
            "-99999999999999999999.000000000000000001",
        ),
    ] {
        assert_eq!(
            calculation_value(&value.parse().unwrap()).unwrap(),
            normalized
        );
    }
    for scale in [i64::MIN, i64::MAX] {
        assert!(calculation_value(&Decimal::new(1.into(), scale)).is_err());
    }
}

#[test]
fn normalized_values_share_identity_and_extreme_translations_keep_exact_moments() {
    let mut rows = observations(5);
    let original = evaluate(&plan(5), &rows).unwrap();
    rows[0].feature = Some("-00.000".into());
    rows[1].feature = Some("01.000".into());
    assert_eq!(evaluate(&plan(5), &rows).unwrap(), original);
    for (i, row) in rows.iter_mut().enumerate() {
        row.feature = Some(format!("99999999999999999999.99999999999999999{i}"));
    }
    let shifted = evaluate(&plan(5), &rows).unwrap();
    assert_ne!(shifted.input_digest(), original.input_digest());
    assert_eq!(shifted.pearson(), original.pearson());
    assert_eq!(shifted.spearman(), original.spearman());
    for row in &mut rows {
        row.feature.as_mut().unwrap().insert(0, '-');
    }
    let negative = evaluate(&plan(5), &rows).unwrap();
    for (positive, negative) in [
        (original.pearson(), negative.pearson()),
        (original.spearman(), negative.spearman()),
    ] {
        let Point::EstimateQ12(point) = positive.point else {
            panic!("样本的方差非零")
        };
        assert_eq!(negative.point, Point::EstimateQ12(-point));
    }
}

#[test]
fn axis_rejects_duplicates_reversals_and_out_of_grid_rows() {
    let mut rows = observations(5);
    for timestamp in [-10, 10, 21, 30, 50] {
        rows[2].timestamp_ns = timestamp;
        assert_eq!(
            evaluate(&plan(5), &rows),
            Err(error("RESEARCH_TIME_SERIES_AXIS"))
        );
    }
}

#[test]
fn only_interior_grid_gaps_and_incomplete_pairs_block_inference() {
    let mut rows = observations(45);
    rows.remove(44);
    rows.remove(0);
    rows[0].feature = None;
    rows[42].target = None;
    let edges = evaluate(&plan(45), &rows).unwrap();
    assert_eq!(
        edges.diagnostics(),
        &Diagnostics {
            expected_rows: 45,
            observed_rows: 43,
            axis_gaps: 2,
            boundary_exclusions: 0,
            complete_pairs: 41,
            missing_feature: 1,
            missing_target: 1,
        }
    );
    assert!(matches!(edges.pearson().interval, Interval::Bounds { .. }));
    rows[10].target = None;
    let missing = evaluate(&plan(45), &rows).unwrap();
    assert_eq!(missing.pearson().interval, Interval::MissingPairs);
    assert_eq!(missing.diagnostics().complete_pairs, 40);
    rows.remove(10);
    let gap = evaluate(&plan(45), &rows).unwrap();
    assert_eq!(gap.spearman().interval, Interval::MissingGrid);
    assert_eq!(gap.pearson().point, missing.pearson().point);
    assert_ne!(gap.input_digest(), missing.input_digest());
}

#[test]
fn short_constant_and_underblocked_samples_do_not_manufacture_uncertainty() {
    let p = plan(41);
    assert_eq!(
        evaluate(&p, &[]).unwrap().pearson().point,
        Point::InsufficientPairs
    );
    let mut rows = observations(41);
    let mut longer_blocks = p.clone();
    longer_blocks.expected_block_length = 5;
    assert_eq!(
        evaluate(&longer_blocks, &rows).unwrap().pearson().interval,
        Interval::InsufficientBlocks
    );
    for row in &mut rows {
        row.target = Some("42".into());
    }
    let report = evaluate(&p, &rows).unwrap();
    assert_eq!(report.pearson().point, Point::ZeroVarianceTarget);
    assert_eq!(report.spearman().interval, Interval::PointUnavailable);
    for row in &mut rows {
        row.feature = Some("1".into());
    }
    assert_eq!(
        evaluate(&p, &rows).unwrap().pearson().point,
        Point::ZeroVarianceBoth
    );
    rows[0].target = Some("23".into());
    assert_eq!(
        evaluate(&p, &rows).unwrap().spearman().point,
        Point::ZeroVarianceFeature
    );
}

#[test]
fn no_replacement_for_degenerate_draws_and_no_zero_width_for_constant_ranks() {
    let p = plan(41);
    let mut rows = observations(41);
    for (i, row) in rows.iter_mut().enumerate() {
        row.feature = Some(if i == 39 { "1" } else { "0" }.to_owned());
        row.target = Some((i * i).to_string());
    }
    let report = evaluate(&p, &rows).unwrap();
    assert_eq!(
        report.pearson().interval,
        Interval::DegenerateReplicates(151)
    );
    assert_eq!(
        report.spearman().interval,
        Interval::DegenerateReplicates(151)
    );
    let record = report.to_record();
    p.verify_segment(&rows, &record).unwrap();
    for metric in ["pearson", "spearman"] {
        for interval in [
            json!({"status":"DEGENERATE_REPLICATES","undefined_replicates":150}),
            json!({"status":"DEGENERATE_DISTRIBUTION"}),
            json!({"status":"AVAILABLE","lower":"0","upper":"1"}),
        ] {
            let mut corrupted = record.clone();
            corrupted[metric]["interval"] = interval;
            assert_eq!(
                p.verify_segment(&rows, &corrupted),
                Err(error("RESEARCH_TIME_SERIES_RESULT_MISMATCH")),
                "{metric} {:?}",
                corrupted[metric]["interval"]
            );
        }
    }
    for (i, row) in rows.iter_mut().enumerate() {
        row.feature = Some(i.to_string());
    }
    let report = evaluate(&p, &rows).unwrap();
    assert!(matches!(report.pearson().interval, Interval::Bounds { .. }));
    assert_eq!(report.spearman().interval, Interval::DegenerateDistribution);
    p.verify_segment(&rows, &report.to_record()).unwrap();
}

#[test]
fn plan_denies_bad_bindings_scopes_and_unbounded_work_before_any_sampling() {
    let mut p = plan(4096);
    p.replicates = 2048;
    p.validate().unwrap();
    p.replicates += 1;
    assert_eq!(p.validate(), Err(error("RESEARCH_RESOURCE_BUDGET")));
    plan(4097).validate().unwrap();
    let mut largest = plan(16_384);
    largest.replicates = 512;
    largest.validate().unwrap();
    largest.replicates += 1;
    assert_eq!(largest.validate(), Err(error("RESEARCH_RESOURCE_BUDGET")));
    assert_eq!(
        plan(16_385).validate(),
        Err(error("RESEARCH_RESOURCE_BUDGET"))
    );
    let bad_cases: &[fn(&mut Plan)] = &[
        |p| p.dataset = "A".repeat(64),
        |p| p.feature_result.truncate(63),
        |p| p.target_result = "z".repeat(64),
        |p| p.factor_revision.clear(),
        |p| p.approved_study += "a",
        |p| p.family.clear(),
        |p| p.family.truncate(1),
        |p| p.family.push(p.family[0]),
        |p| p.family[0].start_ns = -10,
        |p| p.family[0].horizon_bars = 2,
        |p| {
            p.family.push(Comparison {
                start_ns: 0,
                end_ns: 0,
                ..p.family[0]
            })
        },
        |p| {
            p.family.push(Comparison {
                horizon_bars: 0,
                ..p.family[0]
            })
        },
        |p| {
            p.family.push(Comparison {
                end_ns: 301,
                ..p.family[0]
            })
        },
        |p| p.bar_ns = 0,
        |p| p.bar_ns = -10,
        |p| p.start_ns = i64::MIN,
        |p| p.end_ns = i64::MAX,
        |p| p.horizon_bars = 0,
        |p| p.horizon_bars = usize::MAX,
        |p| p.expected_block_length = 1,
        |p| {
            p.horizon_bars = 2;
            for c in &mut p.family {
                c.horizon_bars = 2;
            }
        },
        |p| p.replicates = 399,
        |p| p.replicates = 8193,
        |p| p.confidence_bps = 7999,
        |p| p.confidence_bps = 9901,
    ];
    for change in bad_cases {
        let mut p = plan(100);
        change(&mut p);
        assert!(p.digest().is_err(), "{p:?}");
        assert!(evaluate(&p, &[]).is_err());
    }
    let mut p = plan(100);
    for k in 1..=30 {
        p.family.push(Comparison {
            start_ns: 10 * k,
            ..p.family[0]
        });
    }
    p.validate().unwrap();
    p.family.push(Comparison {
        start_ns: 310,
        ..p.family[0]
    });
    assert!(p.validate().is_err());
}

#[test]
fn stored_segment_rechecks_bindings_input_and_estimates_without_resampling() {
    let p = plan(5);
    let rows = observations(5);
    let valid = evaluate(&p, &rows).unwrap().to_record();
    p.verify_segment(&rows, &valid).unwrap();
    let changes: &[fn(&mut Value)] = &[
        |v| v["plan"]["family"][0]["metric"] = json!("SPEARMAN"),
        |v| v["plan_digest"] = json!("a".repeat(64)),
        |v| v["input_digest"] = json!("a".repeat(64)),
        |v| v["diagnostics"]["complete_pairs"] = json!(5),
        |v| v["correction"] = json!("NONE"),
        |v| v["pearson"]["point"]["status"] = json!("UNKNOWN"),
        |v| v["spearman"]["point"]["decimal_value"] = json!("0"),
        |v| v["pearson"]["interval"]["status"] = json!("TAIL_RESOLUTION"),
        |v| v["pearson"]["interval"]["lower"] = json!("0"),
    ];
    for change in changes {
        let mut corrupted = valid.clone();
        change(&mut corrupted);
        assert!(p.verify_segment(&rows, &corrupted).is_err(), "{corrupted}");
    }
    let mut changed = rows;
    changed[4].target = None;
    assert!(p.verify_segment(&changed, &valid).is_err());
}

#[test]
fn replay_binds_every_predeclared_choice_and_full_record() {
    let p = plan(41);
    let rows = observations(41);
    let report = evaluate(&p, &rows).unwrap();
    let mut reversed = p.clone();
    reversed.family.reverse();
    assert_eq!(evaluate(&reversed, &rows).unwrap(), report);
    assert_eq!(report.plan_digest(), p.digest().unwrap());
    let record = report.to_record();
    p.verify_segment(&rows, &record).unwrap();
    for interval in [
        json!({"status":"AVAILABLE","lower":"0.3","upper":"0.2"}),
        json!({"status":"AVAILABLE","lower":"-1.1","upper":"0.2"}),
        json!({"status":"AVAILABLE","lower":"-0.0000000000001","upper":"1"}),
        json!({"status":"AVAILABLE","lower":"-0.1","upper":"1e0"}),
        json!({"status":"DEGENERATE_REPLICATES","undefined_replicates":0}),
        json!({"status":"DEGENERATE_REPLICATES","undefined_replicates":401}),
        json!({"status":"UNKNOWN"}),
    ] {
        let mut corrupted = record.clone();
        corrupted["pearson"]["interval"] = interval;
        assert!(p.verify_segment(&rows, &corrupted).is_err());
    }
    assert_eq!(record["plan"], p.to_record().unwrap());
    assert_eq!(
        record["plan"]["method"],
        "ONLYALPHA_TIME_SERIES_ASSOCIATION_V1"
    );
    assert_eq!(record["plan"]["random_stream"], "SHA256_COUNTER_UNIFORM_V1");
    assert_eq!(record["diagnostics"]["complete_pairs"], 40);
    assert_eq!(record["selection_scope"], "REGISTERED_FAMILY_ONLY");
    assert_eq!(record["across_study_selection"], "UNCORRECTED");
    let changes: &[fn(&mut Plan)] = &[
        |p| p.dataset = "0".repeat(64),
        |p| p.feature_result = "0".repeat(64),
        |p| p.target_result = "0".repeat(64),
        |p| p.approved_study = "0".repeat(64),
        |p| p.factor_revision = "0".repeat(64),
        |p| p.seed[31] ^= 1,
        |p| p.expected_block_length += 1,
        |p| p.replicates += 1,
        |p| p.confidence_bps += 1,
        |p| {
            p.family.push(Comparison {
                start_ns: 10,
                ..p.family[0]
            })
        },
    ];
    for change in changes {
        let mut changed = p.clone();
        change(&mut changed);
        assert_ne!(report.plan_digest(), changed.digest().unwrap());
    }
    let mut forged = record.clone();
    forged["pearson"]["point"]["decimal_value"] = "0".into();
    assert!(report.verify_record(&forged).is_err());
    report.verify_record(&record).unwrap();
}

#[test]
fn counter_stream_consumes_conditional_draws_and_wraps_around() {
    // 直接按契约独立计算的前两组抽样索引。第一组首项 11 的后继是 0。
    for (replicate, indices) in [
        [11, 0, 1, 2, 0, 1, 11, 0, 1, 2, 3, 4],
        [5, 6, 7, 4, 5, 4, 9, 4, 5, 0, 3, 4],
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(sample(&[7; 32], replicate, 12, 3).unwrap(), indices);
    }
}

#[test]
fn integer_square_rounds_once_with_even_midpoints_and_both_signs() {
    let denominator = BigInt::from(2_000_000_000_000_i64).pow(2);
    for (c, expected) in [(1, 0), (3, 2), (5, 2), (-7, -4), (-9, -4)] {
        assert_eq!(quantize(c.into(), denominator.clone()).unwrap(), expected);
    }
}

#[test]
fn bounded_uniform_selection_discards_the_biased_prefix_without_resetting_the_counter() {
    // 2^64 mod 10 = 6，前 63 次拒绝，第 64 次恰好可取。
    let mut draws = [5; 65]
        .into_iter()
        .enumerate()
        .map(|(i, x)| if i == 63 { 6 } else { x });
    assert_eq!(uniform(10, || draws.next().unwrap()).unwrap(), 6);
    assert_eq!(draws.count(), 1);
    let mut attempts = 0;
    assert!(
        uniform(10, || {
            attempts += 1;
            0
        })
        .is_err()
    );
    assert_eq!(attempts, 64);
}

#[test]
fn longer_horizons_purge_multiple_rows_and_keep_cross_zero_axes() {
    let mut p = plan(5);
    p.start_ns = -30;
    p.end_ns = 20;
    p.horizon_bars = 3;
    p.expected_block_length = 4;
    for c in &mut p.family {
        c.start_ns = p.start_ns;
        c.end_ns = p.end_ns;
        c.horizon_bars = 3;
    }
    let mut rows = observations(5);
    for row in &mut rows {
        row.timestamp_ns -= 30;
    }
    rows[4].target = None;
    let report = evaluate(&p, &rows).unwrap();
    assert_eq!(report.diagnostics().boundary_exclusions, 3);
    assert_eq!(report.diagnostics().complete_pairs, 2);
    assert_eq!(report.diagnostics().missing_target, 0);
    assert_eq!(
        report.pearson().point,
        Point::EstimateQ12(1_000_000_000_000)
    );
}
