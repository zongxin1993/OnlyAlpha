#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn deployment_mutations_require_isolation_but_observation_uses_the_operator() {
    let generation = "a".repeat(64);
    let operation = "c14cc270-d1a5-4b87-8c42-3bc0c44437ac";
    let integration = "36b89a0d-7d17-4255-8b20-a314b41a3db4";
    let check = |arguments: &[&str], error: &str| {
        let output = Command::new(env!("CARGO_BIN_EXE_OnlyAlpha"))
            .env_clear()
            .env("ONLYALPHA_SEMANTIC_STORE_ROOT", env!("CARGO_MANIFEST_DIR"))
            .arg("runtime-generation")
            .args(arguments)
            .output()
            .expect("启动部署操作");
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout.is_empty());
        assert_eq!(String::from_utf8(output.stderr).unwrap().trim_end(), error);
    };
    let denied = "BACKTEST_DEPLOYMENT_ISSUER_DENIED";
    check(&["issue-backtest-release", &generation], denied);
    for profile in ["BTC_SPOT_MINUTE_BACKTEST_V1", "BTC_USDM_MINUTE_BACKTEST_V1"] {
        check(&["issue-backtest-release", &generation, profile], denied);
    }
    check(
        &[
            "issue-backtest-release",
            &generation,
            "BTC_USDM_MINUTE_BACKTEST_V2",
        ],
        "RESEARCH_RUNTIME_PROOF_INVALID",
    );
    for verb in ["grant-backtest-source", "revoke-backtest-source"] {
        check(
            &[
                verb,
                operation,
                "research",
                integration,
                &generation,
                "BINANCE",
                "test",
                "BTCUSDT",
            ],
            denied,
        );
    }
    let unavailable = "RESEARCH_RUNTIME_UNAVAILABLE";
    check(&["observe-backtest-release", &generation], unavailable);
    check(&["observe-backtest-source", operation], unavailable);
}
