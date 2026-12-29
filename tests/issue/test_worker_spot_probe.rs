#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn spot_probe_rejects_altered_economics() {
    use onlyalpha::{
        runtime_generation::{Error, verify_minute_probes},
        worker::verify_spot_probe,
    };
    let mut bytes = std::fs::read(crate::spot_probe_path()).unwrap();
    let proof = verify_spot_probe(&bytes).unwrap();
    assert_eq!(proof["contract"], "ONLYALPHA_SPOT_EXECUTION_PROBE_V2");
    assert_eq!(proof["execution_config_version"], 5);
    assert_eq!(proof["account_checkpoint_version"], 6);
    assert_eq!(proof["bars"], 6);
    assert_eq!(proof["trades"], 2);
    assert_eq!(proof["fill_sequences"], onlyalpha_json::json!([4, 6]));
    assert_eq!(proof["final_cash"], "9999.99760000");
    assert_eq!(proof["final_quantity"], "0");
    assert_eq!(proof["fees"], "0.00200000");
    assert_eq!(proof["altered_body_rejected"], true);
    assert_eq!(proof["altered_binding_rejected"], true);
    assert_eq!(proof["content_sha256"].as_str().unwrap().len(), 64);
    assert_eq!(proof["artifact_size"], 2_281_310);
    assert_eq!(
        proof["artifact_sha256"],
        "cfedbbd9c01408d280376dd6710595ffcdb985eb8d9481422d7d51b444fec42b"
    );
    let [cash, linear] = verify_minute_probes(&bytes).unwrap();
    assert_eq!(cash["profile"], "BTC_SPOT_MINUTE_BACKTEST_V1");
    assert_eq!(cash["fees"], "0.00000000");
    assert_eq!(cash["funding"], "NOT_APPLICABLE");
    assert_eq!(cash["final_cash"], "1000.02000000");
    assert_eq!(linear["profile"], "BTC_USDM_MINUTE_BACKTEST_V1");
    assert_eq!(
        linear["contract"],
        "ONLYALPHA_MINUTE_USDM_EXECUTION_PROBE_V2"
    );
    assert_eq!(
        linear["liquidation"],
        onlyalpha_json::json!({"model":"ONLYALPHA_CROSS_MARK_V1","initial_cash":"15.00000000",
            "mark":"53700.00000001","fill_sequence":4,"fees":"0.11475000","final_cash":"0.18525000"})
    );
    assert!(cash.get("liquidation").is_none());
    // 两次限价各成交 0.002，价差 10。永续各扣 0.05% 和一次持仓资金费。
    assert_eq!(linear["fees"], "0.12211000");
    assert_eq!(linear["funding"], "-0.01090040");
    assert_eq!(linear["final_cash"], "999.88698960");
    for evidence in [&cash, &linear] {
        assert_eq!(evidence["bars"], 12);
        assert_eq!(evidence["trades"], 2);
        assert_eq!(evidence["fill_sequences"], onlyalpha_json::json!([2, 12]));
        assert_eq!(evidence["artifact_sha256"], proof["artifact_sha256"]);
        assert_eq!(evidence["altered_body_rejected"], true);
        assert_eq!(evidence["altered_binding_rejected"], true);
    }
    for key in [
        "content_sha256",
        "execution_market_sha256",
        "rule_binding_sha256",
        "model_sha256",
    ] {
        assert_eq!(cash[key].as_str().unwrap().len(), 64);
        assert_eq!(linear[key].as_str().unwrap().len(), 64);
        assert_ne!(cash[key], linear[key]);
    }
    bytes[0] ^= 1;
    assert!(matches!(
        verify_minute_probes(&bytes),
        Err(Error::RuleInstallation)
    ));
    assert!(matches!(
        verify_spot_probe(&bytes),
        Err(Error::RuleInstallation)
    ));
    bytes[0] ^= 1;
    bytes.pop();
    assert!(matches!(
        verify_spot_probe(&bytes),
        Err(Error::RuleInstallation)
    ));

    #[cfg(target_os = "macos")]
    check_unbound_requests();
}
