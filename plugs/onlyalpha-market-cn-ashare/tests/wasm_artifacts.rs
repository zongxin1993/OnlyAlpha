//! The actual Rust WASM build enters the normal market-provider installation.
use onlyalpha_wasm_host::{
    Error, ResourceBudget, WasmPluginManager,
    market_provider::{MarketInstallation, wit::*},
    sha256_hex,
};
use std::{env, fs, path::PathBuf};
use wit_component::ComponentEncoder;

fn component() -> Vec<u8> {
    let directory = PathBuf::from(
        env::var_os("ONLYALPHA_WASM_CORE_DIR")
            .expect("provide the directory containing this source snapshot's built core Wasm"),
    );
    let module = fs::read(directory.join("onlyalpha_market_cn_ashare_component.wasm"))
        .expect("build the A-share component for wasm32-unknown-unknown first");
    let component = ComponentEncoder::default()
        .module(&module)
        .unwrap()
        .validate(true)
        .encode()
        .unwrap();
    println!(
        "A-share core={} component={}",
        sha256_hex(&module),
        sha256_hex(&component)
    );
    component
}

fn installation(digest: String) -> MarketInstallation {
    MarketInstallation {
        artifact_sha256: digest,
        declaration: Declaration {
            plugin_id: "onlyalpha-market-cn-ashare".into(),
            implementation: "rust-component".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            products: vec!["CN_A_SHARE_CASH".into()],
        },
        component_handles: 16,
    }
}

fn reference() -> EquityReference {
    EquityReference {
        instrument: "600000.XSHG".into(),
        exchange: EquityExchange::Sse,
        board: EquityBoard::SseMain,
        lot: "100".into(),
        tick: "0.01".into(),
        special_treatment: true,
        suspended: false,
        previous_close: "10.00".into(),
        effective_from: "2025-01-01".into(),
        effective_to: Some("2027-01-01".into()),
        source: "GOLDEN_DATASET".into(),
        source_version: "plugin-test-v1".into(),
        data_version: "plugin-test-v1".into(),
    }
}

#[test]
fn actual_market_component_compiles_equity_policy_and_releases_authority_after_unload() {
    let bytes = component();
    let manager = WasmPluginManager::new(ResourceBudget::default()).unwrap();
    assert!(matches!(
        manager.load_market_provider(&bytes, installation("0".repeat(64)), None),
        Err(Error::Sha256Mismatch { .. })
    ));
    for wrong_product in [false, true] {
        let mut expected = installation(sha256_hex(&bytes));
        if wrong_product {
            expected.declaration.products = vec!["OTHER".into()];
        } else {
            expected.declaration.plugin_id = "foreign".into();
        }
        assert!(
            manager
                .load_market_provider(&bytes, expected, None)
                .is_err()
        );
    }
    let mut session = manager
        .load_market_provider(&bytes, installation(sha256_hex(&bytes)), None)
        .unwrap();
    assert_eq!(
        session.equity_rules_version("2026-07-05").unwrap(),
        "2025.1"
    );
    assert_eq!(
        session.equity_rules_version("2026-07-06").unwrap(),
        "2026.07"
    );
    assert!(
        session
            .equity_references(&[reference(), reference()])
            .is_err()
    );
    let mut refs = session.equity_references(&[reference()]).unwrap();
    let resolved = refs.resolve("600000.XSHG", "2026-01-05").unwrap();
    assert_eq!(resolved.reference.previous_close, "10");
    assert!(refs.resolve("600000.XSHG", "2027-01-01").is_err());
    assert!(
        refs.compile("600000.XSHG", "2026-01-05", "2026.07")
            .is_err()
    );
    let policy = refs.compile("600000.XSHG", "2026-01-05", "2025.1").unwrap();
    assert_eq!(policy.reference_fingerprint, resolved.fingerprint);
    assert_eq!(policy.price_limit_rate, "0.05");
    assert_eq!(policy.lower_price, ("9.50".into(), 2));
    assert_eq!(policy.upper_price, ("10.50".into(), 2));
    assert_eq!(policy.buy_increment, "100");
    assert_eq!(policy.settlement.asset_trade_available, 1);
    let calendar = Calendar {
        id: "explicit-fixture-calendar".into(),
        venue: "XSHG".into(),
        timezone: "Asia/Shanghai".into(),
        profile: None,
        sessions: policy.sessions,
        holidays: vec!["2026-01-06".into()],
        weekend: vec![5, 6],
        special: vec![],
        version: "1".into(),
        effective_from: Some("2025-01-01".into()),
        effective_to: Some("2027-01-01".into()),
    };
    let dates = refs
        .settlement("600000.XSHG", "2026-01-05", "2025.1", &calendar)
        .unwrap();
    assert_eq!(dates.asset_booked, "2026-01-05");
    assert_eq!(dates.asset_trade_available, "2026-01-07");
    assert_eq!(dates.cash_trade_available, "2026-01-05");
    assert_eq!(dates.cash_withdrawable, "2026-01-07");
    drop(refs);
    fee_composition(&mut session);
    let mut refs = session.equity_references(&[reference()]).unwrap();
    manager.unload("onlyalpha-market-cn-ashare").unwrap();
    assert!(refs.resolve("600000.XSHG", "2026-01-05").is_err());
}

fn fee_composition(session: &mut onlyalpha_wasm_host::market_provider::WasmMarketSession) {
    let contract = BrokerFeeContract {
        id: "explicit-account-commission".into(),
        version: "1".into(),
        broker: "broker".into(),
        account: "account".into(),
        families: vec!["commission".into()],
    };
    let subject = FeeSubject {
        context: FeeContext {
            engine: "engine".into(),
            runtime: "runtime".into(),
            account: "account".into(),
            broker: "broker".into(),
            gateway: "gateway".into(),
            generation: "a".repeat(64),
            runtime_kind: "BACKTEST".into(),
            cluster: "cluster".into(),
            revision: "b".repeat(64),
            instrument: "600000.XSHG".into(),
            market: "CN_A_SHARE".into(),
            venue: "XSHG".into(),
            instrument_class: "CASH".into(),
            currency: Currency {
                code: "CNY".into(),
                precision: 2,
                kind: "FIAT".into(),
            },
            side: "SELL".into(),
            offset: "OPEN".into(),
        },
        order: "order".into(),
    };
    let schedule = FeeSchedule {
        family: "commission".into(),
        version: "1".into(),
        effective_from: 20250630,
        effective_to: None,
        scope: FeeScope::Broker(BrokerFeeScope {
            broker: "broker".into(),
            account: "account".into(),
            currency: "CNY".into(),
        }),
        rules: vec![FeeRule {
            id: "commission".into(),
            family_type: "BROKER_COMMISSION".into(),
            authority: "BROKER".into(),
            direction: "CHARGE".into(),
            scope: "ORDER_CUMULATIVE".into(),
            resolution: "ORDER_FIXED".into(),
            terms: vec![FeeTerm {
                kind: FeeTermKind::Rate,
                basis: Some(FeeBasisKind::Notional),
                amount: "0.0003".into(),
            }],
            minimum: Some("5".into()),
            maximum: None,
            quantum: "0.01".into(),
            rounding: "HALF_UP".into(),
            pipeline: "BOUNDS_THEN_ROUND".into(),
            side: None,
            offset: None,
            liquidity: None,
        }],
    };
    let source = "BROKER_CONTRACT:explicit-account-commission:1";
    assert!(session.equity_fees("XSHG", &contract, &[], source).is_err());
    let mut fees = session
        .equity_fees("XSHG", &contract, &[schedule], source)
        .unwrap();
    assert!(fees.bind(&subject, "2025-06-29").is_err());
    let bound = fees.bind(&subject, "2026-01-05").unwrap();
    assert_eq!(bound.day_index, 20260105);
    assert_eq!(bound.subject, subject);
    let catalog = fees.catalog().unwrap();
    assert_eq!(bound.catalog, catalog);
    let rules: Vec<_> = catalog
        .schedules
        .iter()
        .flat_map(|schedule| &schedule.rules)
        .collect();
    assert!(
        rules
            .iter()
            .any(|rule| rule.family_type == "STAMP_DUTY" && rule.side.as_deref() == Some("SELL"))
    );
    assert!(rules.iter().any(|rule| rule.family_type == "TRANSFER_FEE"));
    assert!(rules.iter().any(
        |rule| rule.family_type == "BROKER_COMMISSION" && rule.minimum.as_deref() == Some("5")
    ));
}
