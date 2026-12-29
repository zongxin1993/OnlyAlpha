#[test]
fn execution_capabilities_require_matching_probes() {
    let input = json!({"kind":"RESEARCH", "contract":"onlyalpha.research.input-admission/1"});
    let research =
        json!({"kind":"RESEARCH", "contract":"onlyalpha.research.time-series-execution/1"});
    let historical =
        json!({"kind":"BACKTEST", "contract":"onlyalpha.backtest.spot-next-open-execution/1"});
    let backtest =
        json!({"kind":"BACKTEST", "contract":"onlyalpha.backtest.spot-next-open-execution/2"});
    let original = json!({
        "contract":"ONLYALPHA_NATIVE_RUST_RESEARCH_PROBE_V1",
        "expression":"Mean($close, 3)", "input":["2","6","10","14"],
        "values":[null,null,"6","10"]
    });
    let input_only = declaration(&json!([input]), &original);
    let unproven = declaration(&json!([input, research, backtest]), &original);
    for kind in [Research, Backtest] {
        assert_eq!(execution_advertised(kind, &input_only), Ok(false));
        assert_eq!(execution_advertised(kind, &unproven), Err(Error::Corrupt));
    }

    // 目录、测试证据与声明一致也不能使退役能力重新获得资格。
    let descriptor = |jobs: &[(&Value, &Value)]| {
        let mut capabilities = vec![input.clone()];
        let mut executions = Vec::new();
        for &(pair, evidence) in jobs {
            capabilities.push(pair.clone());
            executions.push(json!({"capability":pair,"evidence":evidence}));
        }
        declaration(
            &Value::Array(capabilities),
            &json!({
                "contract":"ONLYALPHA_NATIVE_RUST_WORKER_PROBE_V1",
                "input_admission":original, "executions":executions,
            }),
        )
    };
    let series = untrusted_evidence("RESEARCH");
    let current = untrusted_evidence("BACKTEST");
    let mut old = current.clone();
    old["contract"] = json!("ONLYALPHA_SPOT_EXECUTION_PROBE_V1");
    old["artifact_size"] = json!(2_247_444);
    old["artifact_sha256"] =
        json!("1484c61ce4c208e6b151210b1df79200b02aa9acb9fab57e86e3fa394902c63d");
    let added = [
        "execution_config_version",
        "account_checkpoint_version",
        "final_quantity",
    ];
    for field in added {
        old.as_object_mut().unwrap().remove(field).unwrap();
    }
    let both = descriptor(&[(&research, &series), (&backtest, &current)]);
    assert_eq!(execution_advertised(Research, &both), Ok(true));
    assert_eq!(execution_advertised(Backtest, &both), Ok(true));
    let spot = descriptor(&[(&backtest, &current)]);
    assert_eq!(execution_advertised(Backtest, &spot), Ok(true));
    assert_eq!(execution_advertised(Research, &spot), Ok(false));
    let reject = |invalid: Value| {
        for kind in [Research, Backtest] {
            assert_eq!(execution_advertised(kind, &invalid), Err(Error::Corrupt));
        }
    };
    use onlyalpha::runtime_generation::backtest_execution_advertised;
    let cash_profile = "BTC_SPOT_MINUTE_BACKTEST_V1";
    let linear_profile = "BTC_USDM_MINUTE_BACKTEST_V1";
    let cash = json!({"kind":"BACKTEST","contract":"onlyalpha.backtest.minute-spot-execution/1"});
    let linear = json!({"kind":"BACKTEST","contract":"onlyalpha.backtest.minute-usdm-execution/2"});
    let minute = |spot: bool| {
        let mut proof = json!({
            "contract":if spot {"ONLYALPHA_MINUTE_SPOT_EXECUTION_PROBE_V1"}else{"ONLYALPHA_MINUTE_USDM_EXECUTION_PROBE_V2"},
            "profile":if spot {cash_profile}else{linear_profile},
            "market":if spot {"BINANCE_SPOT"}else{"BINANCE_USDM"},
            "execution_config_version":if spot {4}else{3},"account_checkpoint_version":5,
            "bars":12,"trades":2,"fill_sequences":[2,12],
            "fees":if spot {"0.00000000"}else{"0.12211000"},
            "funding":if spot {"NOT_APPLICABLE"}else{"-0.01090040"},
            "final_cash":if spot {"1000.02000000"}else{"999.88698960"},
            "artifact_size":current["artifact_size"],"artifact_sha256":current["artifact_sha256"],
            "altered_body_rejected":true,"altered_binding_rejected":true,
            "content_sha256":"a".repeat(64),"rule_binding_sha256":"b".repeat(64),
            "model_sha256":"c".repeat(64),"execution_market_sha256":"d".repeat(64),
        });
        if !spot {
            proof["liquidation"] = json!({"model":"ONLYALPHA_CROSS_MARK_V1","initial_cash":"15.00000000",
                "mark":"53700.00000001","fill_sequence":4,"fees":"0.11475000","final_cash":"0.18525000"});
        }
        proof
    };
    let a = minute(true);
    let b = minute(false);
    let just_cash = descriptor(&[(&cash, &a)]);
    assert_eq!(
        backtest_execution_advertised(cash_profile, &both),
        Ok(false)
    );
    assert_eq!(
        backtest_execution_advertised(linear_profile, &both),
        Ok(false)
    );
    assert_eq!(
        backtest_execution_advertised(cash_profile, &just_cash),
        Ok(true)
    );
    assert_eq!(
        backtest_execution_advertised(linear_profile, &just_cash),
        Ok(false)
    );
    assert_eq!(execution_advertised(Backtest, &just_cash), Ok(false));
    let complete = descriptor(&[
        (&research, &series),
        (&backtest, &current),
        (&cash, &a),
        (&linear, &b),
    ]);
    assert_eq!(
        backtest_execution_advertised(cash_profile, &complete),
        Ok(true)
    );
    assert_eq!(
        backtest_execution_advertised(linear_profile, &complete),
        Ok(true)
    );
    reject(descriptor(&[(&cash, &b)]));
    reject(descriptor(&[(&linear, &a)]));
    let retired =
        json!({"kind":"BACKTEST","contract":"onlyalpha.backtest.minute-usdm-execution/1"});
    reject(descriptor(&[(&retired, &b)]));
    let mut missing = b.clone();
    missing
        .as_object_mut()
        .unwrap()
        .remove("liquidation")
        .unwrap();
    reject(descriptor(&[(&linear, &missing)]));
    missing["contract"] = json!("ONLYALPHA_MINUTE_USDM_EXECUTION_PROBE_V1");
    reject(descriptor(&[(&retired, &missing)]));
    reject(descriptor(&[(&linear, &b), (&cash, &a)]));
    reject(descriptor(&[(&cash, &a), (&cash, &a)]));
    for (key, value) in [
        (
            "contract",
            json!("ONLYALPHA_MINUTE_USDM_EXECUTION_PROBE_V1"),
        ),
        ("liquidation", Value::Null),
        ("funding", json!("0.00000000")),
        ("execution_market_sha256", json!("x")),
        ("model_sha256", Value::Null),
        ("rule_binding_sha256", json!("")),
        ("artifact_sha256", old["artifact_sha256"].clone()),
    ] {
        let mut altered = b.clone();
        altered[key] = value;
        reject(descriptor(&[(&linear, &altered)]));
    }
    reject(descriptor(&[(&historical, &old)]));
    reject(descriptor(&[(&research, &series), (&historical, &old)]));
    reject(descriptor(&[(&historical, &current)]));
    reject(descriptor(&[(&backtest, &old)]));
    reject(descriptor(&[(&historical, &old), (&backtest, &current)]));
    reject(descriptor(&[(&backtest, &current), (&historical, &old)]));
    reject(descriptor(&[(&historical, &old), (&historical, &old)]));
    reject(descriptor(&[(&backtest, &current), (&research, &series)]));
    reject(descriptor(&[(&backtest, &current), (&backtest, &current)]));
    let mut unknown = backtest.clone();
    unknown["contract"] = json!("onlyalpha.backtest.spot-next-open-execution/99");
    reject(descriptor(&[(&research, &series), (&unknown, &current)]));
    let mut retired_component = current.clone();
    for field in ["artifact_size", "artifact_sha256"] {
        let mut spliced = current.clone();
        spliced[field] = old[field].clone();
        reject(descriptor(&[(&backtest, &spliced)]));
        retired_component[field] = old[field].clone();
    }
    reject(descriptor(&[(&backtest, &retired_component)]));
    reject(descriptor(&[
        (&research, &series),
        (&backtest, &retired_component),
    ]));
    for field in added {
        let mut missing = current.clone();
        missing.as_object_mut().unwrap().remove(field).unwrap();
        reject(descriptor(&[(&backtest, &missing)]));
        let mut extra = old.clone();
        extra[field] = current[field].clone();
        reject(descriptor(&[(&historical, &extra)]));
    }
    for (field, value) in [
        ("contract", old["contract"].clone()),
        ("execution_config_version", json!(4)),
        ("account_checkpoint_version", json!(5)),
        ("final_quantity", json!("0.01")),
        ("extra", json!(false)),
    ] {
        let mut altered = current.clone();
        altered[field] = value;
        reject(descriptor(&[(&backtest, &altered)]));
    }
    old["contract"] = current["contract"].clone();
    reject(descriptor(&[(&backtest, &old)]));
    reject(descriptor(&[(&historical, &old)]));

    // A declaration with one job pair cannot be substituted for the other.
    for (pair, missing) in [(&research, Backtest), (&backtest, Research)] {
        let evidence = untrusted_evidence(pair["kind"].as_str().unwrap());
        let proof = json!({
            "contract":"ONLYALPHA_NATIVE_RUST_WORKER_PROBE_V1",
            "input_admission":original,
            "executions":[{"capability":pair,"evidence":evidence}],
        });
        let partial = declaration(&json!([input, pair]), &proof);
        assert_eq!(execution_advertised(missing, &partial), Ok(false));
        let replaced = declaration(&json!([input, research, backtest]), &proof);
        assert_eq!(
            execution_advertised(missing, &replaced),
            Err(Error::Corrupt)
        );
        let mut divergent = partial.clone();
        divergent["catalog"]["installed_probe"]["executions"][0]["evidence"] = json!({});
        assert_eq!(
            execution_advertised(missing, &divergent),
            Err(Error::Corrupt)
        );
        let wrong_numeric = if missing == Backtest {
            ("complete_pairs", json!([5, 4]))
        } else {
            ("fill_sequences", json!([3, 5]))
        };
        for (field, value) in [
            ("altered_body_rejected", json!(false)),
            ("altered_binding_rejected", json!(false)),
            ("content_sha256", json!("missing")),
            wrong_numeric,
        ] {
            let mut bad = proof.clone();
            bad["executions"][0]["evidence"][field] = value;
            let invalid = declaration(&json!([input, pair]), &bad);
            assert_eq!(execution_advertised(missing, &invalid), Err(Error::Corrupt));
        }
    }

    // Even a consistent pair in every copy must be one of the finite contracts.
    for entries in [
        json!([{"kind":"BACKTEST","contract":"onlyalpha.research.time-series-execution/1"}]),
        json!([{"kind":"RESEARCH","contract":"onlyalpha.research.time-series-execution/2"}]),
        json!([{"kind":"BACKTEST","contract":"onlyalpha.backtest.spot-next-open-execution/3"}]),
        json!([research, research]),
        json!([backtest, backtest]),
    ] {
        let jobs = entries
            .as_array()
            .unwrap()
            .iter()
            .map(|pair| {
                (
                    pair,
                    if pair["kind"] == "RESEARCH" {
                        &series
                    } else {
                        &current
                    },
                )
            })
            .collect::<Vec<_>>();
        reject(descriptor(&jobs));
    }
}
