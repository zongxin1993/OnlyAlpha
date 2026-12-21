#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn official_spot_series_respects_the_registered_family_and_tail_budget() {
    use onlyalpha_calculation::factor_expr::FactorExpr;
    use onlyalpha_domain::time::OnlyTimestamp;
    use onlyalpha_json::parse_record;
    use onlyalpha_runtime::{
        OnlyAlphaRuntime, ResearchPanel,
        research::time_series::{Sampling, Study},
    };
    use sha2::{Digest, Sha256};
    use std::{collections::BTreeMap, fs, path::PathBuf};
    const START: i64 = 1_796_083_200_000_000_000;
    const MINUTE: i64 = 60_000_000_000;
    let pin = parse_record(
        include_bytes!("../../test-data/crypto-backtest/usdm-official-day-sources-2026-12-01.json"),
        64 * 1024,
    )
    .unwrap();
    #[cfg(target_os = "macos")]
    let csv = PathBuf::from(super::required("ONLYALPHA_BACKTEST_DAY_EVIDENCE_DIR"))
        .join("spot/original.csv");
    #[cfg(target_os = "linux")]
    let csv = PathBuf::from("/inputs/day/spot/original.csv");
    assert!(fs::metadata(&csv).unwrap().len() < 1024 * 1024);
    let data = fs::read_to_string(csv).unwrap();
    let digest = Sha256::digest(data.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    assert_eq!(pin["archives"]["spot"]["csv_sha256"], digest);
    assert_eq!(data.lines().count(), 1440);
    let mut times = Vec::new();
    let mut close = Vec::new();
    for (i, row) in data.lines().take(202).enumerate() {
        let fields = row.split(',').collect::<Vec<_>>();
        let opened = START + i as i64 * MINUTE;
        assert_eq!(fields[0].parse::<i64>().unwrap() * 1000, opened);
        assert_eq!(
            (fields[6].parse::<i64>().unwrap() + 1) * 1000,
            opened + MINUTE
        );
        times.push(OnlyTimestamp::from_unix_nanos((opened + MINUTE).into()));
        close.push(Some(fields[4].parse().unwrap()));
    }
    // 离线计算使用原件摘要标识此面板，不能用它签发正式 Dataset 授权。
    let panel = ResearchPanel::new(
        &digest,
        vec![(
            "BTCUSDT.BINANCE".parse().unwrap(),
            times,
            BTreeMap::from([("close".into(), close)]),
        )],
        2,
    )
    .unwrap();
    let runtime = OnlyAlphaRuntime::new().unwrap();
    let expression = FactorExpr::compile("Mean($close, 3)").unwrap();
    let mut points = None;
    for (replicates, expected) in [(400, "TAIL_RESOLUTION"), (4096, "AVAILABLE")] {
        let study = Study::new(
            START + 3 * MINUTE,
            START + 203 * MINUTE,
            MINUTE,
            1,
            Sampling {
                expected_block_length: 5,
                replicates,
                confidence_bps: 9500,
                seed: [0x33; 32],
            },
        )
        .unwrap();
        let completion = runtime
            .run_time_series(&panel, &expression, expression.fingerprint(), &study)
            .unwrap();
        let mut members = completion.members();
        assert_eq!(members["CALCULATION_VALUES"].as_array().unwrap().len(), 202);
        let mut observed = Vec::new();
        for sample in completion.samples() {
            assert_eq!(sample.diagnostics().complete_pairs, 99);
            assert_eq!(sample.diagnostics().boundary_exclusions, 1);
            let result = sample.to_record();
            for metric in ["pearson", "spearman"] {
                assert_eq!(result[metric]["point"]["status"], "VALID");
                observed.push(result[metric]["point"].clone());
                assert_eq!(result[metric]["interval"]["status"], expected);
            }
        }
        if let Some(prior) = points.replace(observed) {
            assert_eq!(points.as_ref().unwrap(), &prior);
        }
        members["STATISTICS"].as_array_mut().unwrap().swap(0, 1);
        assert!(completion.verify_members(&members).is_err());
    }
}
