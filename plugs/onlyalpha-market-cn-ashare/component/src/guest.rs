use onlyalpha_domain::{
    base::OnlyDomainModel, calendar::OnlyTradingCalendar, time::OnlyTradingDay, value::OnlyPrice,
};
use onlyalpha_market_cn_ashare::{
    CompiledPolicy, FeeComposition, FeePack as NativeFeePack, PolicyCompiler, Reference,
    ReferenceAuthority,
};
use onlyalpha_wasm_guest::market::exports::onlyalpha::provider::market::*;
use serde_json::{Value, json};

use onlyalpha_wasm_guest::market_fees as fees;

type Result<T> = std::result::Result<T, MarketError>;

struct Market;
struct References(ReferenceAuthority);
struct Fees {
    native: FeeComposition,
    catalog: FeeCatalog,
}

enum Unsupported {}

impl Guest for Market {
    type EquityReferenceSet = References;
    type EquityFeeComposition = Fees;
    type CryptoReference = Unsupported;
    type CryptoBinding = Unsupported;
    type CryptoPolicy = Unsupported;
    type SpotRules = Unsupported;
    type SpotSimulation = Unsupported;

    fn metadata() -> Declaration {
        Declaration {
            plugin_id: "onlyalpha-market-cn-ashare".into(),
            implementation: "rust-component".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            products: vec![onlyalpha_market_cn_ashare::PRODUCT_ID.into()],
        }
    }

    fn equity_references(rows: Vec<EquityReference>) -> Result<EquityReferenceSet> {
        if rows.is_empty() || rows.len() > 4096 {
            return Err(invalid("EQUITY_REFERENCE_COUNT"));
        }
        let rows = rows
            .into_iter()
            .map(reference)
            .collect::<Result<Vec<_>>>()?;
        let authority = ReferenceAuthority::new(rows).map_err(native_error)?;
        Ok(EquityReferenceSet::new(References(authority)))
    }

    fn equity_rules_version(day: String) -> Result<String> {
        PolicyCompiler::version_for(trading_day(&day)?)
            .map(str::to_owned)
            .map_err(native_error)
    }

    fn compile_equity(
        references: EquityReferenceSetBorrow<'_>,
        instrument: String,
        day: String,
        rules_version: String,
    ) -> Result<EquityPolicy> {
        let policy = compile(
            references.get::<References>(),
            &instrument,
            &day,
            &rules_version,
        )?;
        let record = policy.record();
        let prices = &record["price_policy"];
        let quantities = &record["quantity_policy"];
        Ok(EquityPolicy {
            instrument: text(&record["instrument_id"])?,
            day: text(&record["trading_day"])?,
            rules_version: text(&record["product_version"])?,
            compiler_fingerprint: text(&record["compiler_fingerprint"])?,
            reference_fingerprint: text(&record["reference_fingerprint"])?,
            fingerprint: policy.fingerprint(),
            suspended: record["status"] == "SUSPENDED",
            currency: text(&record["currency"])?,
            contract_multiplier: text(&record["contract_multiplier"])?,
            settlement: settlement_policy(&record["settlement_policy"])?,
            previous_close: text(&prices["previous_close"])?,
            price_limit_rate: text(&prices["daily_limit_rate"])?,
            lower_price: price(policy.price_limits().lower().as_ref())?,
            upper_price: price(policy.price_limits().upper().as_ref())?,
            tick: text(&prices["tick"])?,
            tick_rounding: EquityTickRounding::HalfUpToTick,
            minimum_buy: text(&quantities["minimum_buy_quantity"])?,
            buy_increment: text(&quantities["buy_quantity_increment"])?,
            sell_increment: text(&quantities["sell_quantity_increment"])?,
            round_lot: text(&quantities["round_lot_size"])?,
            odd_lot_liquidation: boolean(&quantities["odd_lot_liquidation_allowed"])?,
            odd_lot_full_available_only: boolean(
                &quantities["odd_lot_requires_all_unreserved_available"],
            )?,
            position: EquityPositionPolicy {
                mode: PositionMode::Netting,
                allow_flip: boolean(&record["position_policy"]["allow_flip"])?,
                short_selling: false,
            },
            dynamic_price_cage: EquityPriceCage::RealtimeQuoteAuthorityUnavailable,
            session_profile: policy.sessions().profile_id().to_string(),
            timezone: text(&record["session_timezone"])?,
            sessions: policy
                .sessions()
                .sessions()
                .iter()
                .map(|session| Session {
                    name: session.name().clone(),
                    opens_at: session.opens_at().to_string(),
                    closes_at: session.closes_at().to_string(),
                    kind: session.session_type().as_str().to_owned(),
                    trading_day_offset: *session.belongs_to_trading_day_offset(),
                    orders: *session.allows_orders(),
                    market_data: *session.allows_market_data(),
                })
                .collect(),
        })
    }

    fn equity_settlement(
        references: EquityReferenceSetBorrow<'_>,
        instrument: String,
        day: String,
        rules_version: String,
        trading_calendar: Calendar,
    ) -> Result<SettlementDates> {
        let policy = compile(
            references.get::<References>(),
            &instrument,
            &day,
            &rules_version,
        )?;
        let version = trading_calendar
            .version
            .parse::<serde_json::Number>()
            .map_err(|_| invalid("EQUITY_CALENDAR_VERSION"))?;
        let profiles = trading_calendar.profile.map(identifier_record);
        let special = trading_calendar
            .special
            .into_iter()
            .map(|schedule| {
                json!({
                    "schema_version": 1,
                    "trading_day": { "schema_version": 1, "value": schedule.day },
                    "is_closed": schedule.closed,
                    "sessions": schedule.sessions.iter().map(session_record).collect::<Vec<_>>(),
                })
            })
            .collect::<Vec<_>>();
        let calendar = OnlyTradingCalendar::from_record(&json!({
            "schema_version": 1,
            "calendar_id": identifier_record(trading_calendar.id),
            "venue_id": identifier_record(trading_calendar.venue),
            "timezone": { "schema_version": 1, "name": trading_calendar.timezone },
            "sessions": trading_calendar.sessions.iter().map(session_record).collect::<Vec<_>>(),
            "holidays": trading_calendar.holidays,
            "weekend_days": trading_calendar.weekend,
            "session_profile_id": profiles,
            "special_schedules": special,
            "calendar_version": version,
            "effective_from": trading_calendar.effective_from,
            "effective_to": trading_calendar.effective_to,
        }))
        .map_err(|_| invalid("EQUITY_CALENDAR_INVALID"))?;
        let dates = policy
            .settlement_schedule(&calendar)
            .map_err(native_error)?;
        let settlement = settlement_policy(&policy.record()["settlement_policy"])?;
        Ok(SettlementDates {
            policy_id: settlement.id,
            policy_version: settlement.version,
            asset_booked: text(&dates["asset_booked"])?,
            asset_trade_available: text(&dates["asset_trade_available"])?,
            cash_booked: text(&dates["cash_booked"])?,
            cash_trade_available: text(&dates["cash_trade_available"])?,
            cash_withdrawable: text(&dates["cash_withdrawable"])?,
            legal_settled: text(&dates["legal_settled"])?,
        })
    }

    fn equity_fees(
        venue: String,
        contract: BrokerFeeContract,
        schedules: Vec<FeeSchedule>,
        source_ref: String,
    ) -> Result<EquityFeeComposition> {
        if schedules.len() > 4096 {
            return Err(invalid("EQUITY_FEE_SCHEDULE_COUNT"));
        }
        let native = NativeFeePack::new().compose(&venue, &json!({
            "contract": fees::contract_record(contract),
            "schedules": schedules.into_iter().map(fees::schedule_record).collect::<Vec<_>>(),
            "source": source_ref,
        })).map_err(native_error)?;
        let catalog = fees::catalog(&native.catalog().record())?;
        Ok(EquityFeeComposition::new(Fees { native, catalog }))
    }

    fn load_crypto_reference(_: ReferenceDocument) -> Result<CryptoReference> {
        unsupported()
    }
    fn bind_spot(_: CryptoReferenceBorrow<'_>, _: FeeRates) -> Result<CryptoBinding> {
        unsupported()
    }
    fn bind_usdm(
        _: CryptoReferenceBorrow<'_>,
        _: CryptoReferenceBorrow<'_>,
        _: DerivativeSettings,
        _: FeeRates,
    ) -> Result<CryptoBinding> {
        unsupported()
    }
    fn continuous_calendar(_: String, _: String) -> Result<Calendar> {
        unsupported()
    }
    fn crypto_fees(
        _: CryptoBindingBorrow<'_>,
        _: BrokerFeeContract,
        _: Vec<FeeSchedule>,
    ) -> Result<FeeCatalog> {
        unsupported()
    }
    fn load_spot_rules(_: SpotSymbolEvidence) -> Result<SpotRules> {
        unsupported()
    }
    fn bind_spot_simulation(_: SpotRulesBorrow<'_>, _: SpotModelConfig) -> Result<SpotSimulation> {
        unsupported()
    }
}

impl GuestEquityReferenceSet for References {
    fn fingerprint(&self) -> String {
        self.0.fingerprint()
    }

    fn resolve(&self, instrument: String, day: String) -> Result<ResolvedEquity> {
        let instrument = instrument
            .parse()
            .map_err(|_| invalid("EQUITY_INSTRUMENT_INVALID"))?;
        let reference = self
            .0
            .resolve(&instrument, trading_day(&day)?)
            .map_err(native_error)?;
        let raw = reference.record();
        let exchange = match raw["exchange"].as_str() {
            Some("SSE") => EquityExchange::Sse,
            Some("SZSE") => EquityExchange::Szse,
            _ => return Err(invalid("EQUITY_EXCHANGE_INVALID")),
        };
        let board = match raw["board"].as_str() {
            Some("SSE_MAIN") => EquityBoard::SseMain,
            Some("SZSE_MAIN") => EquityBoard::SzseMain,
            Some("STAR") => EquityBoard::Star,
            Some("CHINEXT") => EquityBoard::Chinext,
            _ => return Err(invalid("EQUITY_BOARD_INVALID")),
        };
        Ok(ResolvedEquity {
            fingerprint: reference.fingerprint(),
            reference: EquityReference {
                instrument: reference.instrument().to_string(),
                exchange,
                board,
                lot: text(&raw["lot_size"])?,
                tick: text(&raw["price_tick"])?,
                special_treatment: boolean(&raw["st_status"])?,
                suspended: boolean(&raw["suspended"])?,
                previous_close: text(&raw["previous_close"])?,
                effective_from: text(&raw["effective_from"])?,
                effective_to: optional_text(&raw["effective_to"])?,
                source: text(&raw["source"])?,
                source_version: text(&raw["source_version"])?,
                data_version: text(&raw["data_version"])?,
            },
        })
    }
}

impl GuestEquityFeeComposition for Fees {
    fn catalog(&self) -> FeeCatalog {
        self.catalog.clone()
    }
    fn fingerprint(&self) -> String {
        self.native.fingerprint()
    }

    fn bind(&self, subject: FeeSubject, day: String) -> Result<FeeBinding> {
        let binding = self
            .native
            .bind(fees::subject_record(&subject), trading_day(&day)?)
            .map_err(native_error)?;
        Ok(FeeBinding {
            catalog: self.catalog.clone(),
            subject,
            day_index: binding.record()["day"]
                .as_u64()
                .ok_or_else(|| invalid("EQUITY_FEE_DAY"))?,
        })
    }
}

impl GuestCryptoReference for Unsupported {
    fn fingerprint(&self) -> String {
        match *self {}
    }
    fn resolve(&self, _: String, _: String) -> Result<CryptoReferenceView> {
        match *self {}
    }
}
impl GuestCryptoBinding for Unsupported {
    fn fingerprint(&self) -> String {
        match *self {}
    }
    fn compile(&self, _: String, _: String) -> Result<CryptoPolicy> {
        match *self {}
    }
}
impl GuestCryptoPolicy for Unsupported {
    fn description(&self) -> CompiledCrypto {
        match *self {}
    }
    fn validate_limit(&self, _: String, _: String) -> Result<()> {
        match *self {}
    }
    fn margin_at(&self, _: String) -> Result<MarginRequirement> {
        match *self {}
    }
}
impl GuestSpotRules for Unsupported {
    fn snapshot(&self) -> SpotRuleSnapshot {
        match *self {}
    }
    fn model_instrument(&self) -> Result<SpotInstrumentModel> {
        match *self {}
    }
}
impl GuestSpotSimulation for Unsupported {
    fn binding(&self) -> SpotModelBinding {
        match *self {}
    }
    fn quote(&self, _: Price, _: Quantity, _: SimulationContext) -> Result<SimulationQuote> {
        match *self {}
    }
    fn admit(&self, _: SpotOrder, _: Price, _: SimulationContext) -> Result<SimulationAdmission> {
        match *self {}
    }
    fn fill(
        &self,
        _: SpotOrder,
        _: Price,
        _: Quantity,
        _: SimulationContext,
        _: String,
    ) -> Result<SimulationFill> {
        match *self {}
    }
}

fn reference(row: EquityReference) -> Result<Reference> {
    let exchange = match row.exchange {
        EquityExchange::Sse => "SSE",
        EquityExchange::Szse => "SZSE",
    };
    let board = match row.board {
        EquityBoard::SseMain => "SSE_MAIN",
        EquityBoard::SzseMain => "SZSE_MAIN",
        EquityBoard::Star => "STAR",
        EquityBoard::Chinext => "CHINEXT",
    };
    Reference::from_record(&json!({
        "instrument_id":row.instrument,"exchange":exchange,"security_type":"COMMON_STOCK",
        "board":board,"lot_size":row.lot,"price_tick":row.tick,"st_status":row.special_treatment,
        "suspended":row.suspended,"previous_close":row.previous_close,"effective_from":row.effective_from,
        "effective_to":row.effective_to,"source":row.source,"source_version":row.source_version,
        "data_version":row.data_version,
    })).map_err(native_error)
}

fn compile(
    references: &References,
    instrument: &str,
    day: &str,
    version: &str,
) -> Result<CompiledPolicy> {
    let instrument = instrument
        .parse()
        .map_err(|_| invalid("EQUITY_INSTRUMENT_INVALID"))?;
    PolicyCompiler::new(version)
        .map_err(native_error)?
        .compile(&references.0, &instrument, trading_day(day)?)
        .map_err(native_error)
}

fn trading_day(day: &str) -> Result<OnlyTradingDay> {
    OnlyTradingDay::from_record(&json!({"schema_version":1,"value":day}))
        .map_err(|_| invalid("EQUITY_TRADING_DAY_INVALID"))
}

fn identifier_record(value: String) -> Value {
    json!({"schema_version":1,"value":value})
}

fn session_record(session: &Session) -> Value {
    json!({
        "schema_version":1, "name":session.name, "opens_at":session.opens_at, "closes_at":session.closes_at,
        "session_type":session.kind,"belongs_to_trading_day_offset":session.trading_day_offset,
        "allows_orders":session.orders,"allows_market_data":session.market_data,
    })
}

fn settlement_policy(raw: &Value) -> Result<SettlementPolicy> {
    let lag = |key: &str| {
        raw[key]
            .as_u64()
            .and_then(|value| u16::try_from(value).ok())
            .ok_or_else(|| invalid("EQUITY_SETTLEMENT_LAG"))
    };
    Ok(SettlementPolicy {
        id: text(&raw["id"])?,
        version: text(&raw["version"])?,
        asset_booked: lag("asset_booked")?,
        asset_trade_available: lag("asset_trade_available")?,
        cash_booked: lag("cash_booked")?,
        cash_trade_available: lag("cash_trade_available")?,
        cash_withdrawable: lag("cash_withdrawable")?,
        legal_settled: lag("legal_settled")?,
    })
}

fn price(value: Option<&OnlyPrice>) -> Result<Price> {
    let value = value.ok_or_else(|| invalid("EQUITY_PRICE_LIMIT_UNAVAILABLE"))?;
    Ok((value.value().to_string(), value.precision()))
}

fn text(value: &Value) -> Result<String> {
    value
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| invalid("EQUITY_RECORD_TEXT"))
}
fn optional_text(value: &Value) -> Result<Option<String>> {
    (!value.is_null()).then(|| text(value)).transpose()
}
fn boolean(value: &Value) -> Result<bool> {
    value
        .as_bool()
        .ok_or_else(|| invalid("EQUITY_RECORD_BOOLEAN"))
}
fn invalid(code: &str) -> MarketError {
    MarketError {
        kind: ErrorKind::Invalid,
        code: code.into(),
    }
}
fn native_error(error: onlyalpha_market_cn_ashare::Error) -> MarketError {
    invalid(&error.0)
}
fn unsupported<T>() -> Result<T> {
    Err(MarketError {
        kind: ErrorKind::Unsupported,
        code: "MARKET_PRODUCT_UNSUPPORTED".into(),
    })
}

onlyalpha_wasm_guest::market::export!(Market with_types_in onlyalpha_wasm_guest::market);
