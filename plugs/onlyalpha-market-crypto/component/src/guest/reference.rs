use bigdecimal::BigDecimal;
use onlyalpha_domain::{
    calendar::OnlyTradingSession, identifiers::OnlyInstrumentId, time::OnlyUtcDateTime,
};
use onlyalpha_market_crypto::{
    market_policy::{CompiledPolicy, MarketBinding, Product},
    reference::{Kind, Reference},
    spot::continuous_calendar,
};
use onlyalpha_wasm_guest::{
    market::exports::onlyalpha::provider::market::*,
    market_fees::{catalog, contract_record, schedule_record},
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

type Result<T> = std::result::Result<T, MarketError>;

pub(super) struct ReferenceState {
    resource_id: String,
    native: Reference,
}

pub(super) struct BindingState {
    product: Product,
    native: MarketBinding,
}

pub(super) struct PolicyState {
    native: CompiledPolicy,
    description: CompiledCrypto,
}

pub(super) fn load(document: ReferenceDocument) -> Result<CryptoReference> {
    let native = Reference::document(
        &document.bytes,
        &document.original_sha256,
        &document.resource_id,
    )
    .map_err(native_error)?;
    if !matches!(
        (native.kind(), document.kind),
        (Kind::Spot, CryptoReferenceKind::Spot)
            | (Kind::Public, CryptoReferenceKind::UsdmPublic)
            | (Kind::Account, CryptoReferenceKind::UsdmAccount)
    ) {
        return Err(error(ErrorKind::Conflict, "REFERENCE_KIND_MISMATCH"));
    }
    if native.fingerprint() != document.reference_fingerprint {
        return Err(native_error("REFERENCE_FINGERPRINT_CONFLICT"));
    }
    Ok(CryptoReference::new(ReferenceState {
        resource_id: document.resource_id,
        native,
    }))
}

impl GuestCryptoReference for ReferenceState {
    fn fingerprint(&self) -> String {
        self.native.fingerprint().to_owned()
    }

    fn resolve(&self, instrument: String, at: String) -> Result<CryptoReferenceView> {
        validate_instrument(&instrument)?;
        let row = self
            .native
            .resolve(&instrument, instant(&at)?)
            .map_err(native_error)?;
        let (kind, effective_from, effective_to) = match self.native.kind() {
            Kind::Spot => (
                CryptoReferenceKind::Spot,
                record_instant(self.native.payload(), "observed_at")?,
                None,
            ),
            Kind::Public => (
                CryptoReferenceKind::UsdmPublic,
                record_instant(row, "coverage_start")?,
                optional_instant(row, "coverage_end")?,
            ),
            Kind::Account => (
                CryptoReferenceKind::UsdmAccount,
                record_instant(row, "coverage_start")?,
                optional_instant(row, "coverage_end")?,
            ),
        };
        Ok(CryptoReferenceView {
            kind,
            resource_id: self.resource_id.clone(),
            fingerprint: record_text(row, "content_fingerprint")?,
            instrument: record_text(row, "instrument_id")?,
            effective_from,
            effective_to,
        })
    }
}

pub(super) fn bind_spot(
    public: CryptoReferenceBorrow<'_>,
    rates: FeeRates,
) -> Result<CryptoBinding> {
    let public = public.get::<ReferenceState>();
    let config = json!({
        "reference_resource_id": public.resource_id,
        "expected_reference_fingerprint": public.native.fingerprint(),
        "maker_fee_rate": rates.maker,
        "taker_fee_rate": rates.taker,
    });
    let resources = BTreeMap::from([(public.resource_id.clone(), public.native.clone())]);
    bind(Product::Spot, &config, &resources)
}

pub(super) fn bind_usdm(
    public: CryptoReferenceBorrow<'_>,
    account: CryptoReferenceBorrow<'_>,
    settings: DerivativeSettings,
    rates: FeeRates,
) -> Result<CryptoBinding> {
    let public = public.get::<ReferenceState>();
    let account = account.get::<ReferenceState>();
    if public.resource_id == account.resource_id {
        return Err(native_error("REFERENCE_BINDING_MISMATCH"));
    }
    let position = match settings.position {
        PositionMode::Netting => "NETTING",
        PositionMode::Hedging => "HEDGING",
    };
    let margin = match settings.margin {
        MarginMode::Cross => "CROSS",
        MarginMode::Isolated => "ISOLATED",
    };
    let config = json!({
        "public_reference_resource_id": public.resource_id,
        "expected_public_reference_fingerprint": public.native.fingerprint(),
        "account_reference_resource_id": account.resource_id,
        "expected_account_reference_fingerprint": account.native.fingerprint(),
        "requested_position_mode": position,
        "requested_margin_mode": margin,
        "requested_leverage": settings.leverage,
        "maker_fee_rate": rates.maker,
        "taker_fee_rate": rates.taker,
    });
    let resources = BTreeMap::from([
        (public.resource_id.clone(), public.native.clone()),
        (account.resource_id.clone(), account.native.clone()),
    ]);
    bind(Product::Usdm, &config, &resources)
}

fn bind(
    product: Product,
    config: &Value,
    resources: &BTreeMap<String, Reference>,
) -> Result<CryptoBinding> {
    let native = MarketBinding::resolve(product, config, resources).map_err(native_error)?;
    Ok(CryptoBinding::new(BindingState { product, native }))
}

impl GuestCryptoBinding for BindingState {
    fn fingerprint(&self) -> String {
        self.native.fingerprint().to_owned()
    }

    fn compile(&self, instrument: String, at: String) -> Result<CryptoPolicy> {
        validate_instrument(&instrument)?;
        let native = self
            .native
            .compile(&instrument, instant(&at)?)
            .map_err(native_error)?;
        let description = describe(self.product, &native)?;
        Ok(CryptoPolicy::new(PolicyState {
            native,
            description,
        }))
    }
}

fn describe(product: Product, policy: &CompiledPolicy) -> Result<CompiledCrypto> {
    let record = policy.record();
    let as_of = record_instant(record, "as_of")?;
    let fingerprint = record_text(record, "policy_fingerprint")?;
    let bytes = policy
        .compiled_policy_json()
        .map_err(native_error)?
        .into_bytes();
    let (product, currency, multiplier, valid_from, valid_to, maximum_notional, perpetual) =
        match product {
            Product::Spot => (
                "BINANCE_SPOT".into(),
                record_text(record, "quote_currency")?,
                "1".into(),
                as_of.clone(),
                None,
                optional_text(record, "maximum_notional")?,
                None,
            ),
            Product::Usdm => {
                let limits = policy.static_limit_rules().map_err(native_error)?;
                (
                    record_text(record, "market_product")?,
                    record_text(record, "settlement_currency")?,
                    record_text(record, "contract_multiplier")?,
                    limits.effective_from().to_string(),
                    limits.effective_to().map(|end| end.to_string()),
                    limits.maximum_notional().as_ref().map(ToString::to_string),
                    Some(perpetual_terms(record)?),
                )
            }
        };
    Ok(CompiledCrypto {
        limits: LimitRules {
            instrument: record_text(record, "instrument_id")?,
            valid_from,
            valid_to,
            binding_fingerprint: record_text(record, "binding_fingerprint")?,
            policy_fingerprint: fingerprint.clone(),
            tick: record_text(record, "price_tick")?,
            step: record_text(record, "quantity_step")?,
            minimum_price: optional_text(record, "minimum_price")?,
            maximum_price: optional_text(record, "maximum_price")?,
            minimum_quantity: optional_text(record, "minimum_quantity")?,
            maximum_quantity: optional_text(record, "maximum_quantity")?,
            minimum_notional: optional_text(record, "minimum_notional")?,
            maximum_notional,
            multiplier,
        },
        as_of,
        product,
        provider_status: record_text(record, "provider_status")?,
        settlement_currency: currency,
        perpetual,
        original: CompiledBody {
            bytes,
            sha: fingerprint,
        },
    })
}

fn perpetual_terms(record: &Value) -> Result<PerpetualTerms> {
    let position = match record["position_mode"].as_str() {
        Some("NETTING") => PositionMode::Netting,
        Some("HEDGING") => PositionMode::Hedging,
        _ => return Err(missing_field()),
    };
    let margin = match record["margin_mode"].as_str() {
        Some("CROSS") => MarginMode::Cross,
        Some("ISOLATED") => MarginMode::Isolated,
        _ => return Err(missing_field()),
    };
    let funding = &record["funding_schedule"];
    Ok(PerpetualTerms {
        contract_type: record_text(record, "contract_type")?,
        settings: DerivativeSettings {
            position,
            margin,
            leverage: record_text(record, "leverage")?,
        },
        segments: record["margin_segments"]
            .as_array()
            .filter(|segments| !segments.is_empty())
            .ok_or_else(missing_field)?
            .iter()
            .map(margin_segment)
            .collect::<Result<_>>()?,
        funding: FundingSchedule {
            interval_seconds: funding["interval_seconds"]
                .as_u64()
                .ok_or_else(missing_field)?,
            boundary_offset_seconds: funding["boundary_offset_seconds"]
                .as_u64()
                .ok_or_else(missing_field)?,
            valuation_price_kind: record_text(funding, "valuation_price_kind")?,
            provider_version: record_text(funding, "provider_semantic_version")?,
        },
    })
}

fn margin_segment(record: &Value) -> Result<MarginSegment> {
    Ok(MarginSegment {
        lower_bound: record_text(record, "lower_bound")?,
        upper_bound: optional_text(record, "upper_bound")?,
        initial_slope: record_text(record, "initial_slope")?,
        initial_intercept: record_text(record, "initial_intercept")?,
        maintenance_slope: record_text(record, "maintenance_slope")?,
        maintenance_intercept: record_text(record, "maintenance_intercept")?,
    })
}

impl GuestCryptoPolicy for PolicyState {
    fn description(&self) -> CompiledCrypto {
        self.description.clone()
    }

    fn validate_limit(&self, limit_price: String, order_quantity: String) -> Result<()> {
        self.native
            .validate_limit(&decimal(&limit_price)?, &decimal(&order_quantity)?)
            .map_err(native_error)
    }

    fn margin_at(&self, notional: String) -> Result<MarginRequirement> {
        if self.description.perpetual.is_none() {
            return Err(error(ErrorKind::Unsupported, "MARKET_MARGIN_UNSUPPORTED"));
        }
        let (initial, maintenance) = self
            .native
            .margin_requirement(&decimal(&notional)?)
            .map_err(native_error)?;
        Ok(MarginRequirement {
            initial: initial.to_plain_string(),
            maintenance: maintenance.to_plain_string(),
        })
    }
}

pub(super) fn fees(
    binding: CryptoBindingBorrow<'_>,
    contract: BrokerFeeContract,
    schedules: Vec<FeeSchedule>,
) -> Result<FeeCatalog> {
    let binding = binding.get::<BindingState>();
    let contract = contract_record(contract);
    let schedules: Vec<_> = schedules.into_iter().map(schedule_record).collect();
    let native = binding
        .native
        .fee_catalog(&contract, &schedules)
        .map_err(native_error)?;
    catalog(&native.record())
}

pub(super) fn calendar(id: String, venue: String) -> Result<Calendar> {
    let native = continuous_calendar(&id, &venue)
        .map_err(|_| error(ErrorKind::Invalid, "MARKET_CALENDAR_INVALID"))?;
    Ok(Calendar {
        id: native.calendar_id().to_string(),
        venue: native.venue_id().to_string(),
        timezone: native.timezone().name().to_owned(),
        profile: native
            .session_profile_id()
            .as_ref()
            .map(ToString::to_string),
        sessions: native.sessions().iter().map(calendar_session).collect(),
        holidays: native.holidays().iter().map(ToString::to_string).collect(),
        weekend: native
            .weekend_days()
            .iter()
            .map(|&day| u8::try_from(day).map_err(|_| missing_field()))
            .collect::<Result<_>>()?,
        special: native
            .special_schedules()
            .iter()
            .map(|schedule| Schedule {
                day: schedule.trading_day().value().to_string(),
                closed: *schedule.is_closed(),
                sessions: schedule.sessions().iter().map(calendar_session).collect(),
            })
            .collect(),
        version: native.calendar_version().to_string(),
        effective_from: native.effective_from().map(|date| date.to_string()),
        effective_to: native.effective_to().map(|date| date.to_string()),
    })
}

fn calendar_session(session: &OnlyTradingSession) -> Session {
    Session {
        name: session.name().clone(),
        opens_at: session.opens_at().to_string(),
        closes_at: session.closes_at().to_string(),
        kind: session.session_type().as_str().to_owned(),
        trading_day_offset: *session.belongs_to_trading_day_offset(),
        orders: *session.allows_orders(),
        market_data: *session.allows_market_data(),
    }
}

fn validate_instrument(instrument: &str) -> Result<()> {
    instrument
        .parse::<OnlyInstrumentId>()
        .map(|_| ())
        .map_err(|_| native_error("REFERENCE_INSTRUMENT_INVALID"))
}

fn instant(value: &str) -> Result<OnlyUtcDateTime> {
    value
        .parse()
        .map_err(|_| native_error("REFERENCE_TIME_INVALID"))
}

fn record_text(record: &Value, field: &str) -> Result<String> {
    record[field]
        .as_str()
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .ok_or_else(missing_field)
}

fn optional_text(record: &Value, field: &str) -> Result<Option<String>> {
    match record.get(field) {
        Some(Value::Null) => Ok(None),
        Some(_) => record_text(record, field).map(Some),
        None => Err(missing_field()),
    }
}

fn record_instant(record: &Value, field: &str) -> Result<String> {
    Ok(instant(&record_text(record, field)?)?.to_string())
}

fn optional_instant(record: &Value, field: &str) -> Result<Option<String>> {
    optional_text(record, field)?
        .map(|value| instant(&value).map(|at| at.to_string()))
        .transpose()
}

fn decimal(value: &str) -> Result<BigDecimal> {
    if value.len() > 128 {
        return Err(native_error("REFERENCE_DECIMAL_BOUND"));
    }
    let number: BigDecimal = value
        .parse()
        .map_err(|_| native_error("REFERENCE_DECIMAL_INVALID"))?;
    if number.as_bigint_and_exponent().1.unsigned_abs() > 128 {
        return Err(native_error("REFERENCE_DECIMAL_BOUND"));
    }
    Ok(number)
}

fn missing_field() -> MarketError {
    error(ErrorKind::Unavailable, "MARKET_NATIVE_FIELD_INVALID")
}

fn native_error(code: &str) -> MarketError {
    let kind = match code {
        "REFERENCE_JSON_LIMIT" | "MARKET_POLICY_BODY_LIMIT" | "REFERENCE_DECIMAL_BOUND" => {
            ErrorKind::ResourceLimit
        }
        "REFERENCE_NOT_FOUND_AT_TIME" => ErrorKind::NotFound,
        "REFERENCE_HISTORICAL_COVERAGE_UNPROVEN"
        | "REFERENCE_JSON_UNAVAILABLE"
        | "MARKET_POLICY_BODY_UNAVAILABLE"
        | "MARKET_NOT_TRADABLE" => ErrorKind::Unavailable,
        "REFERENCE_BLOB_MISMATCH"
        | "REFERENCE_DOCUMENT_IDENTITY"
        | "REFERENCE_PROVIDER_MISMATCH"
        | "REFERENCE_FINGERPRINT_CONFLICT"
        | "REFERENCE_BINDING_MISMATCH"
        | "ACCOUNT_EFFECTIVE_TRADING_PROFILE_MISMATCH" => ErrorKind::Conflict,
        _ => ErrorKind::Invalid,
    };
    error(kind, code)
}

fn error(kind: ErrorKind, code: &str) -> MarketError {
    MarketError {
        kind,
        code: code.into(),
    }
}
