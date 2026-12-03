use onlyalpha_wasm_guest::market::exports::onlyalpha::provider::market::*;

mod reference;
mod spot;

type Result<T> = std::result::Result<T, MarketError>;

struct Market;
enum Unsupported {}

impl Guest for Market {
    type EquityReferenceSet = Unsupported;
    type EquityFeeComposition = Unsupported;
    type CryptoReference = reference::ReferenceState;
    type CryptoBinding = reference::BindingState;
    type CryptoPolicy = reference::PolicyState;
    type SpotRules = spot::Rules;
    type SpotSimulation = spot::Simulation;

    fn metadata() -> Declaration {
        Declaration {
            plugin_id: "onlyalpha-market-crypto".into(),
            implementation: "rust-component".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            products: vec![
                "CRYPTO_SPOT".into(),
                "CRYPTO_USDM".into(),
                "BINANCE_SPOT_EXPERIMENTAL_NEXT_OPEN".into(),
            ],
        }
    }

    fn equity_references(_: Vec<EquityReference>) -> Result<EquityReferenceSet> {
        unsupported()
    }
    fn equity_rules_version(_: String) -> Result<String> {
        unsupported()
    }
    fn compile_equity(
        _: EquityReferenceSetBorrow<'_>,
        _: String,
        _: String,
        _: String,
    ) -> Result<EquityPolicy> {
        unsupported()
    }
    fn equity_settlement(
        _: EquityReferenceSetBorrow<'_>,
        _: String,
        _: String,
        _: String,
        _: Calendar,
    ) -> Result<SettlementDates> {
        unsupported()
    }
    fn equity_fees(
        _: String,
        _: BrokerFeeContract,
        _: Vec<FeeSchedule>,
        _: String,
    ) -> Result<EquityFeeComposition> {
        unsupported()
    }

    fn load_crypto_reference(value: ReferenceDocument) -> Result<CryptoReference> {
        reference::load(value)
    }
    fn bind_spot(public: CryptoReferenceBorrow<'_>, rates: FeeRates) -> Result<CryptoBinding> {
        reference::bind_spot(public, rates)
    }
    fn bind_usdm(
        public: CryptoReferenceBorrow<'_>,
        account: CryptoReferenceBorrow<'_>,
        settings: DerivativeSettings,
        rates: FeeRates,
    ) -> Result<CryptoBinding> {
        reference::bind_usdm(public, account, settings, rates)
    }
    fn continuous_calendar(id: String, venue: String) -> Result<Calendar> {
        reference::calendar(id, venue)
    }
    fn crypto_fees(
        binding: CryptoBindingBorrow<'_>,
        contract: BrokerFeeContract,
        schedules: Vec<FeeSchedule>,
    ) -> Result<FeeCatalog> {
        reference::fees(binding, contract, schedules)
    }
    fn load_spot_rules(evidence: SpotSymbolEvidence) -> Result<SpotRules> {
        spot::load(evidence)
    }
    fn bind_spot_simulation(
        rules: SpotRulesBorrow<'_>,
        config: SpotModelConfig,
    ) -> Result<SpotSimulation> {
        spot::bind(rules, config)
    }
}

impl GuestEquityReferenceSet for Unsupported {
    fn fingerprint(&self) -> String {
        match *self {}
    }
    fn resolve(&self, _: String, _: String) -> Result<ResolvedEquity> {
        match *self {}
    }
}

impl GuestEquityFeeComposition for Unsupported {
    fn catalog(&self) -> FeeCatalog {
        match *self {}
    }
    fn fingerprint(&self) -> String {
        match *self {}
    }
    fn bind(&self, _: FeeSubject, _: String) -> Result<FeeBinding> {
        match *self {}
    }
}

fn unsupported<T>() -> Result<T> {
    Err(MarketError {
        kind: ErrorKind::Unsupported,
        code: "MARKET_PRODUCT_UNSUPPORTED".into(),
    })
}

onlyalpha_wasm_guest::market::export!(Market with_types_in onlyalpha_wasm_guest::market);
