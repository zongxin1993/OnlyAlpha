#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn spot_probe_rejects_altered_economics() {
    use onlyalpha::{runtime_generation::Error, worker::verify_spot_probe};
    #[cfg(target_os = "macos")]
    let wasm = super::required("ONLYALPHA_BACKTEST_MARKET_WASM");
    #[cfg(target_os = "linux")]
    let wasm = "/artifacts/spot-probe.wasm";
    let mut bytes = std::fs::read(wasm).unwrap();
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
    assert_eq!(proof["artifact_size"], 2_281_870);
    assert_eq!(
        proof["artifact_sha256"],
        "0b3e233af00417c7268e75ad13fb484a2de19a4d583907084aba51d867530058"
    );
    bytes[0] ^= 1;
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
