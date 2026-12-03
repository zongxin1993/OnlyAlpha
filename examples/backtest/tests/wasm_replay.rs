use onlyalpha_wasm_host::sha256_hex;
use std::{env, fs, path::PathBuf, process::Command};
use wit_component::ComponentEncoder;

#[test]
fn archive_and_current_market_component_replay_through_the_cli() {
    let inputs = PathBuf::from(
        env::var_os("ONLYALPHA_BACKTEST_INPUT_DIR").expect("provide offline replay inputs"),
    );
    let csv = inputs.join("BTCUSDT-1m-2024-01.csv");
    let exchange = inputs.join("exchangeInfo.json");
    let captured_at = fs::read_to_string(inputs.join("exchangeInfo.at")).unwrap();
    assert_eq!(
        sha256_hex(&fs::read(&csv).unwrap()),
        "acdcd5dee054732c93d60094c4be319447661dd5cc341fd206a6d9f87eb48c21"
    );
    let exchange_sha = sha256_hex(&fs::read(&exchange).unwrap());
    assert_eq!(
        exchange_sha,
        env::var("ONLYALPHA_BACKTEST_RULES_SHA256").unwrap()
    );
    let core_dir = PathBuf::from(
        env::var_os("ONLYALPHA_WASM_CORE_DIR").expect("provide component build directory"),
    );
    let core = fs::read(core_dir.join("onlyalpha_market_crypto_component.wasm")).unwrap();
    let component = ComponentEncoder::default()
        .module(&core)
        .unwrap()
        .validate(true)
        .encode()
        .unwrap();
    let component_path = inputs.join(format!(
        "onlyalpha-market-crypto-replay-{}.wasm",
        std::process::id()
    ));
    fs::write(&component_path, &component).unwrap();
    let digest = sha256_hex(&component);
    println!(
        "Crypto core={} component={digest} rule-capture={exchange_sha} at={}",
        sha256_hex(&core),
        captured_at.trim()
    );
    let expected = env::var("ONLYALPHA_BACKTEST_MARKET_SHA256")
        .expect("provide the independently confirmed Crypto component SHA-256");
    assert_eq!(digest, expected);
    let replay = |pin: &str| {
        Command::new(env!("CARGO_BIN_EXE_onlyalpha-backtest-example"))
            .arg(&csv)
            .arg(&exchange)
            .arg(captured_at.trim())
            .arg(&component_path)
            .arg(pin)
            .output()
            .unwrap()
    };
    let wrong = replay(&"0".repeat(64));
    let first = replay(&expected);
    let second = replay(&expected);
    fs::remove_file(&component_path).unwrap();
    assert!(!wrong.status.success());
    assert!(
        String::from_utf8_lossy(&wrong.stderr)
            .to_lowercase()
            .contains("sha256")
    );
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    assert!(
        second.status.success(),
        "{}",
        String::from_utf8_lossy(&second.stderr)
    );
    assert_eq!(first.stdout, second.stdout);
    let output = String::from_utf8(first.stdout).unwrap();
    println!("{output}");
    assert!(output.contains(&format!("Crypto WASM 工件 {digest}")));
    assert!(output.contains("首笔成交 42459.31 USDT，时间 1704068460000000000 ns"));
    // Independently computed from the official CSV's 5- and 20-close windows,
    // succeeding opening prices, 0.01 BTC whole lots and the declared fee.
    assert!(output.contains("成交 6 笔，期末现金 9999.16808620 USDT"));
    assert!(output.contains("期末权益 9999.16808620 USDT，累计费用 2.54891380 USDT"));
}
