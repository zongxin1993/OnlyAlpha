use onlyalpha_wasm_host::{
    ResourceBudget, WasmPluginManager,
    market_provider::{MarketInstallation, wit::*},
    sha256_hex,
};
use serde_json::{Value, json};
use std::{env, fs, path::PathBuf};
use wit_component::ComponentEncoder;

fn document(
    kind: CryptoReferenceKind,
    payload: &str,
    artifact: &str,
    reference: &str,
) -> ReferenceDocument {
    let resource = match kind {
        CryptoReferenceKind::Spot => "exact",
        CryptoReferenceKind::UsdmPublic => "public",
        CryptoReferenceKind::UsdmAccount => "account",
    };
    let provider = match kind {
        CryptoReferenceKind::Spot => "onlyalpha-plugin-binance-spot/reference@2",
        _ => "onlyalpha-plugin-binance-usdm/reference@2",
    };
    let bytes = json!({
        "schema_version":2,"resource_id":resource,"provider_id":provider,
        "payload":serde_json::from_str::<Value>(payload).unwrap(),
    })
    .to_string()
    .into_bytes();
    assert_eq!(sha256_hex(&bytes), artifact);
    ReferenceDocument {
        resource_id: resource.into(),
        kind,
        bytes,
        original_sha256: artifact.into(),
        reference_fingerprint: reference.into(),
    }
}

#[test]
fn actual_crypto_component_resolves_spot_and_binds_usdm_to_exact_account_settings() {
    let directory = PathBuf::from(
        env::var_os("ONLYALPHA_WASM_CORE_DIR").expect("provide the built core Wasm directory"),
    );
    let core = fs::read(directory.join("onlyalpha_market_crypto_component.wasm")).unwrap();
    let component = ComponentEncoder::default()
        .module(&core)
        .unwrap()
        .validate(true)
        .encode()
        .unwrap();
    let sha = sha256_hex(&component);
    println!("Crypto core={} component={sha}", sha256_hex(&core));
    let manager = WasmPluginManager::new(ResourceBudget::default()).unwrap();
    let mut session = manager
        .load_market_provider(
            &component,
            MarketInstallation {
                artifact_sha256: sha,
                declaration: Declaration {
                    plugin_id: "onlyalpha-market-crypto".into(),
                    implementation: "rust-component".into(),
                    version: env!("CARGO_PKG_VERSION").into(),
                    products: vec![
                        "CRYPTO_SPOT".into(),
                        "CRYPTO_USDM".into(),
                        "BINANCE_SPOT_EXPERIMENTAL_NEXT_OPEN".into(),
                    ],
                },
                component_handles: 16,
            },
            None,
        )
        .unwrap();
    let calendar = session.continuous_calendar("fixture", "BINANCE").unwrap();
    assert_eq!(calendar.timezone, "UTC");
    assert!(calendar.sessions[0].orders);
    let spot = document(
        CryptoReferenceKind::Spot,
        include_str!("fixtures/spot-resource.json"),
        "1e01aa21f4a7c17e64d53293a49c725fee45d71dd609fc3641a940c69a14dde5",
        "e4c82bd4451aa9e664123fd869a2606ec0374d15a483a18bf010351b0349abc6",
    );
    let rates = FeeRates {
        maker: "0.001".into(),
        taker: "0.001".into(),
    };
    {
        let at = "2026-08-28T10:00:00Z";
        let instrument = "BTCUSDT.BINANCE";
        let mut references = session.crypto_references(&spot, None).unwrap();
        assert!(
            references
                .resolve(false, instrument, "2026-08-28T09:59:59Z")
                .is_err()
        );
        assert_eq!(
            references
                .resolve(false, instrument, at)
                .unwrap()
                .fingerprint,
            "884c537478595e902c85370d2901be05fde8b706ae12b30cf30d631fca74abc1"
        );
        let mut binding = references.bind_spot(&rates).unwrap();
        let mut policy = binding.compile(instrument, at).unwrap();
        let limits = policy.description().unwrap().limits;
        assert_eq!(limits.tick, "0.01");
        assert_eq!(limits.step, "0.00001");
        policy.validate_limit("10", "1").unwrap();
        for (price, quantity) in [
            ("4", "1"),
            ("101", "1"),
            ("10.005", "1"),
            ("10", "1.000001"),
        ] {
            assert!(policy.validate_limit(price, quantity).is_err());
        }
        assert!(policy.margin_at("10").is_err());
    }
    let public = document(
        CryptoReferenceKind::UsdmPublic,
        include_str!("fixtures/usdm-public-resource.json"),
        "490c2425449b2d7515c776840a3969a178210e71d74f3b759a7747d97230a29c",
        "c6dc923c8046a2ea65702e00b6b287d87d565ab9de6e06a3cc0f280640ce88e8",
    );
    let account = document(
        CryptoReferenceKind::UsdmAccount,
        include_str!("fixtures/usdm-account-resource.json"),
        "ab96ebe19083a918d725b8e443f0c4b3ebeddccf43161a00188034eb0e4c1e23",
        "9b2e6c286c3e3f0ce34f4b364fab6df106debb300591f71d08569a9c3bc10737",
    );
    {
        let mut altered = account.clone();
        altered.bytes.push(b' ');
        assert!(session.crypto_references(&public, Some(&altered)).is_err());
    }
    let mut references = session.crypto_references(&public, Some(&account)).unwrap();
    let rates = FeeRates {
        maker: "0.0002".into(),
        taker: "0.0005".into(),
    };
    let mut settings = DerivativeSettings {
        position: PositionMode::Hedging,
        margin: MarginMode::Cross,
        leverage: "10".into(),
    };
    assert!(references.bind_usdm(&settings, &rates).is_err());
    settings.position = PositionMode::Netting;
    let mut binding = references.bind_usdm(&settings, &rates).unwrap();
    assert!(
        binding
            .compile("BTCUSDT-PERP.BINANCE", "2026-09-02T00:00:00Z")
            .is_err()
    );
    let mut policy = binding
        .compile("BTCUSDT-PERP.BINANCE", "2026-09-01T08:00:01Z")
        .unwrap();
    let description = policy.description().unwrap();
    assert_eq!(
        description.original.sha,
        "28646b75da194c9b7e596adadb4db5632872a2a9193faf41ecb0b278f3fdd509"
    );
    assert_eq!(
        sha256_hex(&description.original.bytes),
        description.original.sha
    );
    assert_eq!(
        description.perpetual.unwrap().funding.interval_seconds,
        14400
    );
    for (amount, initial, maintenance) in [
        ("99999.99", "9999.999", "399.99996"),
        ("100000", "10000", "400"),
        ("100000.01", "10000.001", "400.00005"),
        ("500000", "50000", "2400"),
    ] {
        let result = policy.margin_at(amount).unwrap();
        let decimal = |value: &str| value.parse::<bigdecimal::BigDecimal>().unwrap();
        assert_eq!(decimal(&result.initial), decimal(initial));
        assert_eq!(decimal(&result.maintenance), decimal(maintenance));
    }
    assert!(policy.margin_at("500000.01").is_err());
    drop(policy);
    let contract = BrokerFeeContract {
        id: "VIRTUAL_SIMULATION_ZERO".into(),
        version: "1".into(),
        broker: "virtual".into(),
        account: "account-1".into(),
        families: vec!["zero".into()],
    };
    let schedule = FeeSchedule {
        family: "zero".into(),
        version: "1".into(),
        effective_from: 0,
        effective_to: None,
        scope: FeeScope::Broker(BrokerFeeScope {
            broker: "virtual".into(),
            account: "account-1".into(),
            currency: "USDT".into(),
        }),
        rules: vec![FeeRule {
            id: "zero".into(),
            family_type: "BROKER_COMMISSION".into(),
            authority: "BROKER".into(),
            direction: "CHARGE".into(),
            scope: "FILL".into(),
            resolution: "ORDER_FIXED".into(),
            terms: vec![FeeTerm {
                kind: FeeTermKind::Fixed,
                basis: None,
                amount: "0".into(),
            }],
            minimum: None,
            maximum: None,
            quantum: "0.00000001".into(),
            rounding: "HALF_EVEN".into(),
            pipeline: "ROUND_THEN_BOUNDS".into(),
            side: None,
            offset: None,
            liquidity: None,
        }],
    };
    assert!(binding.fees(&contract, &[]).is_err());
    let catalog = binding.fees(&contract, &[schedule]).unwrap();
    let rules: Vec<_> = catalog
        .schedules
        .iter()
        .flat_map(|schedule| &schedule.rules)
        .collect();
    for (role, rate) in [("MAKER", "0.0002"), ("TAKER", "0.0005")] {
        assert!(rules.iter().any(|rule| {
            rule.liquidity.as_deref() == Some(role)
                && rule
                    .terms
                    .iter()
                    .any(|term| term.basis == Some(FeeBasisKind::Notional) && term.amount == rate)
        }));
    }
}
