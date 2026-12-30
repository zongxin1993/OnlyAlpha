use onlyalpha_research_statistics::time_series::{
    Comparison, Descriptive, Metric, Observation, Plan,
};
use serde_json::json;

// 模拟分钟观测，用反向的第二条信号核对公开接口对时间和分段的处理。
fn sample(reverse: bool) -> Descriptive {
    let bar = 60_000_000_000_i64;
    let width = 5 * bar;
    let plan = |start_ns| Plan {
        dataset: "1".repeat(64),
        feature_result: if reverse { "2" } else { "3" }.repeat(64),
        target_result: "4".repeat(64),
        factor_revision: if reverse { "5" } else { "6" }.repeat(64),
        approved_study: "7".repeat(64),
        start_ns,
        end_ns: start_ns + width,
        bar_ns: bar,
        horizon_bars: 1,
        expected_block_length: 2,
        replicates: 400,
        confidence_bps: 9500,
        seed: [3; 32],
        family: [0, width]
            .into_iter()
            .flat_map(|start_ns| {
                [Metric::Pearson, Metric::Spearman].map(|metric| Comparison {
                    start_ns,
                    end_ns: start_ns + width,
                    horizon_bars: 1,
                    metric,
                })
            })
            .collect(),
    };
    let rows = (0..10)
        .map(|i| {
            let x = if i < 5 { i } else { 9 - i };
            Observation {
                timestamp_ns: i * bar,
                feature: Some(if reverse { -x } else { x }.to_string()),
                target: Some(if i % 5 == 4 { "-0.5" } else { "0.01" }.to_owned()),
            }
        })
        .collect::<Vec<_>>();
    Descriptive::new([(plan(0), &rows[..5]), (plan(width), &rows[5..])]).unwrap()
}

#[test]
fn descriptive_report_purges_only_forward_returns_and_keeps_signal_endpoints() {
    let factor = sample(false);
    assert!(factor.same_signals(&sample(false)));
    assert!(!factor.same_signals(&sample(true)));
    assert!(factor.same_return_sample(&sample(true)));
    assert_eq!(
        factor.mean_returns(),
        [Some("0.01".into()), Some("0.01".into())]
    );
    let report = factor.distribution().unwrap();
    assert_eq!(report["boundaries"], json!(["0", "1", "2", "3"]));
    for (i, role) in ["DEVELOPMENT", "OUT_OF_SAMPLE"].into_iter().enumerate() {
        let row = &report["samples"][i];
        assert_eq!(row["role"], role);
        assert_eq!(row["boundary_exclusions"], "1");
        assert_eq!(row["adjacent_pairs"], "4");
        assert_eq!(row["transition_rate"], "1");
        assert_eq!(row["autocorrelation"]["decimal_value"], "1");
        assert!(row["buckets"][4 - 4 * i]["mean_return"].is_null());
        assert_eq!(row["buckets"][4 * i]["mean_return"], "0.01");
        assert!(row["spread"].is_null());
    }
    let correlations = factor.correlations(&sample(true)).unwrap();
    for row in correlations.as_array().unwrap() {
        assert_eq!(row["common_rows"], "5");
        assert_eq!(row["complete_pairs"], "5");
        for key in ["pearson", "spearman"] {
            assert_eq!(row[key], json!({"status":"VALID","decimal_value":"-1"}));
        }
    }
}
