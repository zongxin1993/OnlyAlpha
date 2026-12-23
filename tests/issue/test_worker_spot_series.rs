#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn official_spot_series_respects_the_registered_family_and_tail_budget() {
    use onlyalpha_calculation::factor_expr::FactorExpr;
    use onlyalpha_domain::time::OnlyTimestamp;
    use onlyalpha_json::{compact_bytes, json, parse_record};
    use onlyalpha_runtime::{
        OnlyAlphaRuntime, ResearchPanel,
        research::time_series::{Sampling, Study},
    };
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
    let digest = super::sha256(data.as_bytes());
    assert_eq!(pin["archives"]["spot"]["csv_sha256"], digest);
    assert_eq!(data.lines().count(), 1440);
    // 分批只影响读取。前两根单独读完后，原时间轴和预热只交给 Runtime 一次。
    let read = |batches: &[usize], change_first_oos: bool| {
        let mut rows = data.lines().enumerate();
        let mut times = Vec::new();
        let mut close = Vec::new();
        for &count in batches {
            let before = times.len();
            for (i, row) in rows.by_ref().take(count) {
                let fields = row.split(',').collect::<Vec<_>>();
                let opened = START + i as i64 * MINUTE;
                assert_eq!(fields[0].parse::<i64>().unwrap() * 1000, opened);
                assert_eq!(
                    (fields[6].parse::<i64>().unwrap() + 1) * 1000,
                    opened + MINUTE
                );
                times.push(OnlyTimestamp::from_unix_nanos((opened + MINUTE).into()));
                let price = if change_first_oos && i == 102 {
                    "60000"
                } else {
                    fields[4]
                };
                close.push(Some(price.parse().unwrap()));
            }
            assert_eq!(times.len() - before, count);
        }
        assert_eq!(times.len(), 202);
        // 受控副本单独标识，不签发正式 Dataset 授权。
        let snapshot = if change_first_oos {
            super::sha256(format!("{digest}:close[102]=60000").as_bytes())
        } else {
            digest.clone()
        };
        ResearchPanel::new(
            &snapshot,
            vec![(
                "BTCUSDT.BINANCE".parse().unwrap(),
                times,
                BTreeMap::from([("close".into(), close)]),
            )],
            2,
        )
        .unwrap()
    };
    let panel = read(&[2, 200], false);
    let runtime = OnlyAlphaRuntime::new().unwrap();
    let expression = FactorExpr::compile("Mean($close, 3)").unwrap();
    let run = |input: &ResearchPanel, replicates, seed| {
        let study = Study::new(
            START + 3 * MINUTE,
            START + 203 * MINUTE,
            MINUTE,
            1,
            Sampling {
                expected_block_length: 5,
                replicates,
                confidence_bps: 9500,
                seed: [seed; 32],
            },
        )
        .unwrap();
        runtime
            .run_time_series(input, &expression, expression.fingerprint(), &study)
            .unwrap()
    };

    // 从官方收盘价独立计算 Q12 均值、收益及中心化内积。每段末行均排除。
    // 每次抽完整对后重排平均秩，4096 次均无退化。排序后取一基第 25、4072 项。
    // 0x33 的第 0 轮前 12 个下标为 1..=9, 91, 92, 93。另以 0x34 独立核算对照。
    let point = [
        "-0.343477733114",
        "-0.236957328386",
        "-0.135104579267",
        "-0.246728509586",
    ];
    let bounds = [
        ("-0.519495764729", "-0.101594343154"),
        ("-0.450805473757", "-0.010708651675"),
        ("-0.366578212711", "0.096742486805"),
        ("-0.503493084991", "0.036769891249"),
    ];
    let alternate = [
        ("-0.519766606141", "-0.093373187333"),
        ("-0.453001181543", "-0.014146537593"),
        ("-0.377796608281", "0.093800462084"),
        ("-0.504996071201", "0.047993170345"),
    ];
    let segments = [("DEVELOPMENT", 3, 103), ("OUT_OF_SAMPLE", 103, 203)];
    let mut family = Vec::new();
    for (_, start, end) in segments {
        for metric in ["PEARSON", "SPEARMAN"] {
            family.push(
                json!({"start_ns":START+start*MINUTE, "end_ns":START+end*MINUTE,
                "horizon_bars":1, "metric":metric}),
            );
        }
    }
    let mut points = None;
    let mut original = None;
    let mut coarse = None;
    for (replicates, seed, expected) in [
        (400, 0x33, None),
        (4096, 0x33, Some(bounds)),
        (4096, 0x34, Some(alternate)),
    ] {
        let completion = run(&panel, replicates, seed);
        let mut members = completion.members();
        let study = &members["CAUSAL_EVIDENCE"]["study"];
        assert_eq!(study["family"], json!(family));
        assert_eq!(study["samples"].as_array().unwrap().len(), 2);
        assert_eq!(study["seed"], format!("{seed:02x}").repeat(32));
        assert_eq!(study["random_stream"], "SHA256_COUNTER_UNIFORM_V1");
        assert_eq!(members["CAUSAL_EVIDENCE"]["warmup"], 2);
        let rows = &members["CALCULATION_VALUES"];
        assert_eq!(rows.as_array().unwrap().len(), 202);
        assert!(rows[0]["feature"].is_null() && rows[1]["feature"].is_null());
        assert_eq!(rows[2]["feature"], "59491.31");
        assert_eq!(
            super::sha256(&compact_bytes(rows)),
            "9f06895005883ccb3c30ea0df1d1d503417d109576a5e68d93105614b442db16"
        );
        assert_eq!(members["STATISTICS"].as_array().unwrap().len(), 2);
        let mut observed = Vec::new();
        for (i, (role, start, end)) in segments.into_iter().enumerate() {
            let sample = &completion.samples()[i];
            let plan = sample.plan();
            assert_eq!(plan.seed, [seed; 32]);
            assert_eq!(plan.replicates, replicates);
            assert_eq!(plan.expected_block_length, 5);
            assert_eq!(plan.confidence_bps, 9500);
            assert_eq!((plan.bar_ns, plan.horizon_bars), (MINUTE, 1));
            assert_eq!(
                (plan.start_ns, plan.end_ns),
                (START + start * MINUTE, START + end * MINUTE)
            );
            assert_eq!(
                study["samples"][i],
                json!({"role":role,
                "start_ns":plan.start_ns, "end_ns":plan.end_ns})
            );
            let result = sample.to_record();
            assert_eq!(members["STATISTICS"][i], result);
            assert_eq!(result["plan"]["family"], study["family"]);
            assert_eq!(
                result["diagnostics"],
                json!({"expected_rows":100,"observed_rows":100,
                "complete_pairs":99,"boundary_exclusions":1,"missing_feature":0,
                "missing_target":0,"axis_gaps":0})
            );
            assert_eq!(sample.diagnostics().complete_pairs, 99);
            assert_eq!(sample.diagnostics().boundary_exclusions, 1);
            for metric in ["pearson", "spearman"] {
                let k = observed.len();
                assert_eq!(result[metric]["point"]["status"], "VALID");
                assert_eq!(result[metric]["point"]["decimal_value"], point[k]);
                observed.push(result[metric]["point"].clone());
                let interval = match expected {
                    None => json!({"status":"TAIL_RESOLUTION"}),
                    Some(limits) => json!({"status":"AVAILABLE",
                        "lower":limits[k].0,"upper":limits[k].1}),
                };
                assert_eq!(result[metric]["interval"], interval);
            }
        }
        if let Some(prior) = points.replace(observed) {
            assert_eq!(points.as_ref().unwrap(), &prior);
        }
        completion.verify_members(&members).unwrap();
        if replicates == 400 {
            coarse = Some(members.clone());
        } else if seed == 0x33 {
            let repeated = run(&read(&[202], false), replicates, seed);
            repeated.verify_members(&members).unwrap();
            let mut wrong = members.clone();
            wrong["STATISTICS"][0]["pearson"]["interval"]["upper"] = bounds[1].1.into();
            assert!(completion.verify_members(&wrong).is_err());
            let mut partial = members.clone();
            partial["CAUSAL_EVIDENCE"]["study"]["family"]
                .as_array_mut()
                .unwrap()
                .pop();
            assert!(completion.verify_members(&partial).is_err());
            original = Some(completion.members());
        } else if seed == 0x34 {
            assert!(
                completion
                    .verify_members(original.as_ref().unwrap())
                    .is_err()
            );
            let mut wrong = members.clone();
            wrong["STATISTICS"][0]["plan"]["seed"] = "33".repeat(32).into();
            assert!(completion.verify_members(&wrong).is_err());
        }
        members["STATISTICS"].as_array_mut().unwrap().swap(0, 1);
        assert!(completion.verify_members(&members).is_err());
    }

    let changed = run(&read(&[2, 200], true), 400, 0x33);
    let control = coarse.unwrap();
    assert!(changed.verify_members(&control).is_err());
    let altered = changed.members();
    let before = control["CALCULATION_VALUES"].as_array().unwrap();
    let after = altered["CALCULATION_VALUES"].as_array().unwrap();
    assert_eq!(before[..101], after[..101]);
    assert_eq!(before[101]["feature"], after[101]["feature"]);
    assert_ne!(before[101]["target"], after[101]["target"]);
    assert_ne!(before[102]["feature"], after[102]["feature"]);
    for (i, metric) in ["pearson", "spearman"].into_iter().enumerate() {
        assert_eq!(
            altered["STATISTICS"][0][metric]["point"]["decimal_value"],
            point[i]
        );
        assert_eq!(
            altered["STATISTICS"][1][metric]["point"]["decimal_value"],
            ["-0.043324722239", "-0.24329004329"][i]
        );
    }
    assert_eq!(changed.samples()[0].diagnostics().complete_pairs, 99);
}
