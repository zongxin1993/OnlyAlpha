//! Typed host entry for the zero-import market-provider world.
use crate::io::Lease;
use crate::provider::{ProviderComponent, ProviderInstance, World, market::MarketProvider};
use crate::{Error, ResourceBudget, Result, WasmHostEngine};
use std::sync::Arc;
use wasmtime::component::ResourceAny;

pub use crate::provider::market::exports::onlyalpha::provider::market as wit;

/// Frozen artifact and declaration supplied by the installer.
pub struct MarketInstallation {
    pub artifact_sha256: String,
    pub declaration: wit::Declaration,
    pub component_handles: usize,
}

pub(crate) struct MarketDefinition {
    component: ProviderComponent,
    declaration: wit::Declaration,
    pub(crate) lease: Lease,
}

impl MarketDefinition {
    fn check_declaration(installation: &MarketInstallation) -> Result<()> {
        crate::contract::validate_non_empty_id(&installation.declaration.plugin_id, "plugin_id")?;
        crate::contract::validate_non_empty_id(
            &installation.declaration.implementation,
            "implementation",
        )?;
        crate::contract::validate_non_empty_id(&installation.declaration.version, "version")?;
        Ok(())
    }

    pub(crate) fn open_frozen(
        bytes: &[u8],
        installation: MarketInstallation,
        budget: ResourceBudget,
    ) -> Result<WasmMarketSession> {
        Self::check_declaration(&installation)?;
        let component = ProviderComponent::frozen_market(
            World::Market,
            bytes,
            &installation.artifact_sha256,
            budget,
            installation.component_handles,
        )?;
        Arc::new(Self {
            component,
            declaration: installation.declaration,
            lease: Lease::default(),
        })
        .open()
    }

    pub(crate) fn load(
        engine: Arc<WasmHostEngine>,
        bytes: &[u8],
        installation: MarketInstallation,
        budget: ResourceBudget,
    ) -> Result<Self> {
        Self::check_declaration(&installation)?;
        let component = ProviderComponent::compile(
            engine,
            World::Market,
            bytes,
            &installation.artifact_sha256,
            budget,
            installation.component_handles,
        )?;
        Ok(Self {
            component,
            declaration: installation.declaration,
            lease: Lease::default(),
        })
    }

    pub(crate) fn id(&self) -> &str {
        &self.declaration.plugin_id
    }

    pub(crate) fn artifact(&self) -> &str {
        self.component.artifact()
    }

    pub(crate) fn open(self: &Arc<Self>) -> Result<WasmMarketSession> {
        let mut instance = self.component.instantiate()?;
        let world = instance.bind(|store, instance| MarketProvider::new(store, instance))?;
        let actual =
            instance.call(|store| world.onlyalpha_provider_market().call_metadata(store))?;
        if actual != self.declaration {
            return Err(Error::BindingMismatch {
                plugin_id: self.id().to_owned(),
                detail: "actual market declaration differs from the installation".into(),
            });
        }
        Ok(WasmMarketSession {
            definition: Arc::clone(self),
            instance,
            world,
        })
    }
}

/// A market instance tied to the lifetime of the manager's installation grant.
pub struct WasmMarketSession {
    definition: Arc<MarketDefinition>,
    instance: ProviderInstance,
    world: MarketProvider,
}

impl WasmMarketSession {
    /// 按冻结原件新开一个零导入市场会话。逐次核对摘要、声明、world 和预算。
    /// 相同工件只复用编译码，每个会话各自拥有 Store 和资源句柄，随会话释放。
    pub fn open_frozen(
        bytes: &[u8],
        installation: MarketInstallation,
        budget: ResourceBudget,
    ) -> Result<Self> {
        MarketDefinition::open_frozen(bytes, installation, budget)
    }

    pub fn artifact_sha256(&self) -> &str {
        self.definition.artifact()
    }

    pub fn declaration(&self) -> &wit::Declaration {
        &self.definition.declaration
    }

    pub fn continuous_calendar(&mut self, id: &str, venue: &str) -> Result<wit::Calendar> {
        let market = self.world.onlyalpha_provider_market();
        self.definition.lease.with_current(|| {
            self.instance
                .call(|store| market.call_continuous_calendar(store, id, venue))?
                .map_err(guest_error)
        })
    }

    pub fn spot_rules(mut self, evidence: &wit::SpotSymbolEvidence) -> Result<SpotRules> {
        let market = self.world.onlyalpha_provider_market();
        let handle = self.definition.lease.with_current(|| {
            self.instance
                .call(|store| market.call_load_spot_rules(store, evidence))?
                .map_err(guest_error)
        })?;
        Ok(SpotRules {
            session: self,
            handle,
        })
    }

    pub fn crypto_references(
        &mut self,
        public: &wit::ReferenceDocument,
        account: Option<&wit::ReferenceDocument>,
    ) -> Result<CryptoReferences<'_>> {
        let market = self.world.onlyalpha_provider_market();
        let (public, account) = self.definition.lease.with_current(|| {
            let public = self
                .instance
                .call(|store| market.call_load_crypto_reference(store, public))?
                .map_err(guest_error)?;
            let account = account
                .map(|document| {
                    self.instance
                        .call(|store| market.call_load_crypto_reference(store, document))?
                        .map_err(guest_error)
                })
                .transpose();
            match account {
                Ok(account) => Ok((public, account)),
                Err(error) => {
                    let _ = self.instance.call(|store| public.resource_drop(store));
                    Err(error)
                }
            }
        })?;
        Ok(CryptoReferences {
            session: self,
            public,
            account,
        })
    }

    pub fn equity_references(
        &mut self,
        rows: &[wit::EquityReference],
    ) -> Result<EquityReferences<'_>> {
        let market = self.world.onlyalpha_provider_market();
        let handle = self.definition.lease.with_current(|| {
            self.instance
                .call(|store| market.call_equity_references(store, rows))?
                .map_err(guest_error)
        })?;
        Ok(EquityReferences {
            session: self,
            handle,
        })
    }

    pub fn equity_rules_version(&mut self, day: &str) -> Result<String> {
        let market = self.world.onlyalpha_provider_market();
        let day = day.to_owned();
        self.definition.lease.with_current(|| {
            self.instance
                .call(|store| market.call_equity_rules_version(store, &day))?
                .map_err(guest_error)
        })
    }

    pub fn equity_fees(
        &mut self,
        venue: &str,
        contract: &wit::BrokerFeeContract,
        schedules: &[wit::FeeSchedule],
        source_ref: &str,
    ) -> Result<EquityFees<'_>> {
        let market = self.world.onlyalpha_provider_market();
        let handle = self.definition.lease.with_current(|| {
            self.instance
                .call(|store| {
                    market.call_equity_fees(store, venue, contract, schedules, source_ref)
                })?
                .map_err(guest_error)
        })?;
        Ok(EquityFees {
            session: self,
            handle,
        })
    }
}

/// References supplied together to one market instance for public or account-bound rules.
pub struct CryptoReferences<'a> {
    session: &'a mut WasmMarketSession,
    public: ResourceAny,
    account: Option<ResourceAny>,
}

impl CryptoReferences<'_> {
    pub fn resolve(
        &mut self,
        account: bool,
        instrument: &str,
        at: &str,
    ) -> Result<wit::CryptoReferenceView> {
        let handle = if account {
            self.account.ok_or_else(missing_crypto_account)?
        } else {
            self.public
        };
        let (instrument, at) = (instrument.to_owned(), at.to_owned());
        let market = self.session.world.onlyalpha_provider_market();
        self.session.definition.lease.with_current(|| {
            self.session
                .instance
                .call(|store| {
                    market
                        .crypto_reference()
                        .call_resolve(store, handle, &instrument, &at)
                })?
                .map_err(guest_error)
        })
    }

    pub fn bind_spot(&mut self, rates: &wit::FeeRates) -> Result<CryptoBinding<'_>> {
        let market = self.session.world.onlyalpha_provider_market();
        let handle = self.session.definition.lease.with_current(|| {
            self.session
                .instance
                .call(|store| market.call_bind_spot(store, self.public, rates))?
                .map_err(guest_error)
        })?;
        Ok(CryptoBinding {
            session: self.session,
            handle,
        })
    }

    pub fn bind_usdm(
        &mut self,
        settings: &wit::DerivativeSettings,
        rates: &wit::FeeRates,
    ) -> Result<CryptoBinding<'_>> {
        let account = self.account.ok_or_else(missing_crypto_account)?;
        let market = self.session.world.onlyalpha_provider_market();
        let handle = self.session.definition.lease.with_current(|| {
            self.session
                .instance
                .call(|store| market.call_bind_usdm(store, self.public, account, settings, rates))?
                .map_err(guest_error)
        })?;
        Ok(CryptoBinding {
            session: self.session,
            handle,
        })
    }
}

impl Drop for CryptoReferences<'_> {
    fn drop(&mut self) {
        for handle in [Some(self.public), self.account].into_iter().flatten() {
            let _ = self
                .session
                .instance
                .call(|store| handle.resource_drop(store));
        }
    }
}

/// A policy compiler bound to a frozen Crypto reference set and fee/account settings.
pub struct CryptoBinding<'a> {
    session: &'a mut WasmMarketSession,
    handle: ResourceAny,
}

impl CryptoBinding<'_> {
    pub fn fingerprint(&mut self) -> Result<String> {
        let market = self.session.world.onlyalpha_provider_market();
        self.session.definition.lease.with_current(|| {
            self.session
                .instance
                .call(|store| market.crypto_binding().call_fingerprint(store, self.handle))
        })
    }

    pub fn compile(&mut self, instrument: &str, at: &str) -> Result<CryptoPolicy<'_>> {
        let market = self.session.world.onlyalpha_provider_market();
        let (instrument, at) = (instrument.to_owned(), at.to_owned());
        let handle = self.session.definition.lease.with_current(|| {
            self.session
                .instance
                .call(|store| {
                    market
                        .crypto_binding()
                        .call_compile(store, self.handle, &instrument, &at)
                })?
                .map_err(guest_error)
        })?;
        Ok(CryptoPolicy {
            session: self.session,
            handle,
        })
    }

    pub fn fees(
        &mut self,
        contract: &wit::BrokerFeeContract,
        schedules: &[wit::FeeSchedule],
    ) -> Result<wit::FeeCatalog> {
        let market = self.session.world.onlyalpha_provider_market();
        self.session.definition.lease.with_current(|| {
            self.session
                .instance
                .call(|store| market.call_crypto_fees(store, self.handle, contract, schedules))?
                .map_err(guest_error)
        })
    }
}

impl Drop for CryptoBinding<'_> {
    fn drop(&mut self) {
        let _ = self
            .session
            .instance
            .call(|store| self.handle.resource_drop(store));
    }
}

/// Compiled Crypto policy for one instrument and effective instant.
pub struct CryptoPolicy<'a> {
    session: &'a mut WasmMarketSession,
    handle: ResourceAny,
}

impl CryptoPolicy<'_> {
    pub fn description(&mut self) -> Result<wit::CompiledCrypto> {
        let market = self.session.world.onlyalpha_provider_market();
        self.session.definition.lease.with_current(|| {
            self.session
                .instance
                .call(|store| market.crypto_policy().call_description(store, self.handle))
        })
    }

    pub fn validate_limit(&mut self, price: &str, quantity: &str) -> Result<()> {
        let market = self.session.world.onlyalpha_provider_market();
        let (price, quantity) = (price.to_owned(), quantity.to_owned());
        self.session.definition.lease.with_current(|| {
            self.session
                .instance
                .call(|store| {
                    market.crypto_policy().call_validate_limit(
                        store,
                        self.handle,
                        &price,
                        &quantity,
                    )
                })?
                .map_err(guest_error)
        })
    }

    pub fn margin_at(&mut self, notional: &str) -> Result<wit::MarginRequirement> {
        let market = self.session.world.onlyalpha_provider_market();
        let notional = notional.to_owned();
        self.session.definition.lease.with_current(|| {
            self.session
                .instance
                .call(|store| {
                    market
                        .crypto_policy()
                        .call_margin_at(store, self.handle, &notional)
                })?
                .map_err(guest_error)
        })
    }
}

impl Drop for CryptoPolicy<'_> {
    fn drop(&mut self) {
        let _ = self
            .session
            .instance
            .call(|store| self.handle.resource_drop(store));
    }
}

fn missing_crypto_account() -> Error {
    Error::GuestError {
        code: "CRYPTO_ACCOUNT_REFERENCE_REQUIRED".into(),
        message: "missing account reference".into(),
    }
}

/// A frozen Spot rule capture in a single market instance.
pub struct SpotRules {
    session: WasmMarketSession,
    handle: ResourceAny,
}

impl SpotRules {
    pub fn snapshot(&mut self) -> Result<wit::SpotRuleSnapshot> {
        let market = self.session.world.onlyalpha_provider_market();
        self.session.definition.lease.with_current(|| {
            self.session
                .instance
                .call(|store| market.spot_rules().call_snapshot(store, self.handle))
        })
    }

    pub fn model_instrument(&mut self) -> Result<wit::SpotInstrumentModel> {
        let market = self.session.world.onlyalpha_provider_market();
        self.session.definition.lease.with_current(|| {
            self.session
                .instance
                .call(|store| {
                    market
                        .spot_rules()
                        .call_model_instrument(store, self.handle)
                })?
                .map_err(guest_error)
        })
    }

    pub fn bind(mut self, config: &wit::SpotModelConfig) -> Result<SpotSimulation> {
        let market = self.session.world.onlyalpha_provider_market();
        let handle = self.session.definition.lease.with_current(|| {
            self.session
                .instance
                .call(|store| market.call_bind_spot_simulation(store, self.handle, config))?
                .map_err(guest_error)
        })?;
        Ok(SpotSimulation {
            rules: self,
            handle,
        })
    }
}

impl Drop for SpotRules {
    fn drop(&mut self) {
        let _ = self
            .session
            .instance
            .call(|store| self.handle.resource_drop(store));
    }
}

/// A Spot simulation bound to frozen rules and a single execution configuration.
pub struct SpotSimulation {
    rules: SpotRules,
    handle: ResourceAny,
}

impl SpotSimulation {
    pub fn binding(&mut self) -> Result<wit::SpotModelBinding> {
        let session = &mut self.rules.session;
        let market = session.world.onlyalpha_provider_market();
        session.definition.lease.with_current(|| {
            session
                .instance
                .call(|store| market.spot_simulation().call_binding(store, self.handle))
        })
    }

    pub fn quote(
        &mut self,
        price: &wit::Price,
        size: &wit::Quantity,
        context: &wit::SimulationContext,
    ) -> Result<wit::SimulationQuote> {
        self.quote_result(price, size, context)?
            .map_err(guest_error)
    }

    /// Keep the component result distinct from sandbox and lease failures.
    pub(crate) fn quote_result(
        &mut self,
        price: &wit::Price,
        size: &wit::Quantity,
        context: &wit::SimulationContext,
    ) -> Result<std::result::Result<wit::SimulationQuote, wit::MarketError>> {
        let session = &mut self.rules.session;
        let market = session.world.onlyalpha_provider_market();
        session.definition.lease.with_current(|| {
            session.instance.call(|store| {
                market
                    .spot_simulation()
                    .call_quote(store, self.handle, price, size, context)
            })
        })
    }

    pub fn admit(
        &mut self,
        order: &wit::SpotOrder,
        reference: &wit::Price,
        context: &wit::SimulationContext,
    ) -> Result<wit::SimulationAdmission> {
        let session = &mut self.rules.session;
        let market = session.world.onlyalpha_provider_market();
        session.definition.lease.with_current(|| {
            session
                .instance
                .call(|store| {
                    market.spot_simulation().call_admit(
                        store,
                        self.handle,
                        order,
                        reference,
                        context,
                    )
                })?
                .map_err(guest_error)
        })
    }

    pub fn fill(
        &mut self,
        order: &wit::SpotOrder,
        price: &wit::Price,
        size: &wit::Quantity,
        context: &wit::SimulationContext,
        trade_id: &str,
    ) -> Result<wit::SimulationFill> {
        let session = &mut self.rules.session;
        let market = session.world.onlyalpha_provider_market();
        session.definition.lease.with_current(|| {
            session
                .instance
                .call(|store| {
                    market.spot_simulation().call_fill(
                        store,
                        self.handle,
                        order,
                        price,
                        size,
                        context,
                        trade_id,
                    )
                })?
                .map_err(guest_error)
        })
    }
}

impl Drop for SpotSimulation {
    fn drop(&mut self) {
        let _ = self
            .rules
            .session
            .instance
            .call(|store| self.handle.resource_drop(store));
    }
}

/// Reference set owned by one market instance. Its handle cannot cross stores.
pub struct EquityReferences<'a> {
    session: &'a mut WasmMarketSession,
    handle: ResourceAny,
}

impl EquityReferences<'_> {
    pub fn fingerprint(&mut self) -> Result<String> {
        let market = self.session.world.onlyalpha_provider_market();
        self.session.definition.lease.with_current(|| {
            self.session.instance.call(|store| {
                market
                    .equity_reference_set()
                    .call_fingerprint(store, self.handle)
            })
        })
    }

    pub fn resolve(&mut self, instrument: &str, day: &str) -> Result<wit::ResolvedEquity> {
        let market = self.session.world.onlyalpha_provider_market();
        let (instrument, day) = (instrument.to_owned(), day.to_owned());
        self.session.definition.lease.with_current(|| {
            self.session
                .instance
                .call(|store| {
                    market.equity_reference_set().call_resolve(
                        store,
                        self.handle,
                        &instrument,
                        &day,
                    )
                })?
                .map_err(guest_error)
        })
    }

    pub fn compile(
        &mut self,
        instrument: &str,
        day: &str,
        version: &str,
    ) -> Result<wit::EquityPolicy> {
        let market = self.session.world.onlyalpha_provider_market();
        let (instrument, day) = (instrument.to_owned(), day.to_owned());
        self.session.definition.lease.with_current(|| {
            self.session
                .instance
                .call(|store| {
                    market.call_compile_equity(store, self.handle, &instrument, &day, version)
                })?
                .map_err(guest_error)
        })
    }

    pub fn settlement(
        &mut self,
        instrument: &str,
        day: &str,
        version: &str,
        calendar: &wit::Calendar,
    ) -> Result<wit::SettlementDates> {
        let market = self.session.world.onlyalpha_provider_market();
        let (instrument, day) = (instrument.to_owned(), day.to_owned());
        self.session.definition.lease.with_current(|| {
            self.session
                .instance
                .call(|store| {
                    market.call_equity_settlement(
                        store,
                        self.handle,
                        &instrument,
                        &day,
                        version,
                        calendar,
                    )
                })?
                .map_err(guest_error)
        })
    }
}

impl Drop for EquityReferences<'_> {
    fn drop(&mut self) {
        let _ = self
            .session
            .instance
            .call(|store| self.handle.resource_drop(store));
    }
}

/// Frozen fee composition produced by the market plugin for one broker contract.
pub struct EquityFees<'a> {
    session: &'a mut WasmMarketSession,
    handle: ResourceAny,
}

impl EquityFees<'_> {
    pub fn catalog(&mut self) -> Result<wit::FeeCatalog> {
        let market = self.session.world.onlyalpha_provider_market();
        self.session.definition.lease.with_current(|| {
            self.session.instance.call(|store| {
                market
                    .equity_fee_composition()
                    .call_catalog(store, self.handle)
            })
        })
    }

    pub fn fingerprint(&mut self) -> Result<String> {
        let market = self.session.world.onlyalpha_provider_market();
        self.session.definition.lease.with_current(|| {
            self.session.instance.call(|store| {
                market
                    .equity_fee_composition()
                    .call_fingerprint(store, self.handle)
            })
        })
    }

    pub fn bind(&mut self, subject: &wit::FeeSubject, day: &str) -> Result<wit::FeeBinding> {
        let market = self.session.world.onlyalpha_provider_market();
        let day = day.to_owned();
        self.session.definition.lease.with_current(|| {
            self.session
                .instance
                .call(|store| {
                    market
                        .equity_fee_composition()
                        .call_bind(store, self.handle, subject, &day)
                })?
                .map_err(guest_error)
        })
    }
}

impl Drop for EquityFees<'_> {
    fn drop(&mut self) {
        let _ = self
            .session
            .instance
            .call(|store| self.handle.resource_drop(store));
    }
}

pub(crate) fn guest_error(error: wit::MarketError) -> Error {
    Error::GuestError {
        code: error.code,
        message: format!("{:?}", error.kind),
    }
}
