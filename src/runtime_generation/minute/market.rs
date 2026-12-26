//! 冻结模型与市场组件的实际加载证据。安装探针的参考时间不替代整日模拟的规则覆盖。
use super::{
    Error, JSON_LIMIT, Profile, Result, Value, compact_bytes, hash, json, parse_record, spot, text,
};
use onlyalpha_domain::numeric::OnlyDecimal;
use onlyalpha_wasm_host::{
    HOST_RUNTIME_VERSION, ResourceBudget,
    market_provider::{MarketInstallation, WasmMarketSession, wit},
};

const INSTRUMENT: &[u8] =
    include_bytes!("../../../test-data/crypto-backtest/usdm-instrument-v1.json");
const PUBLIC: &[u8] =
    include_bytes!("../../../test-data/crypto-backtest/usdm-reference-public.json");
const ACCOUNT: &[u8] =
    include_bytes!("../../../test-data/crypto-backtest/usdm-reference-account.json");

fn checked<T, E>(result: std::result::Result<T, E>) -> Result<T> {
    result.map_err(|_| Error::RuleInstallation)
}

pub(super) fn instrument_input(profile: Profile) -> Result<Value> {
    match profile {
        Profile::Spot => Ok(Value::Null),
        Profile::Usdm => checked(parse_record(INSTRUMENT, JSON_LIMIT)),
    }
}

fn spot_symbol(policy: &Value) -> Value {
    json!({
        "symbol":"BTCUSDT","status":"TRADING","baseAsset":"BTC","quoteAsset":"USDT",
        "baseAssetPrecision":8,"quoteAssetPrecision":8,"baseCommissionPrecision":8,"quoteCommissionPrecision":8,
        "isSpotTradingAllowed":true,"orderTypes":["MARKET","LIMIT"],
        "filters":[
            {"filterType":"PRICE_FILTER","minPrice":policy["minimum_price"],"maxPrice":policy["maximum_price"],
                "tickSize":policy["price_tick"]},
            {"filterType":"LOT_SIZE","minQty":policy["minimum_quantity"],"maxQty":policy["maximum_quantity"],
                "stepSize":policy["quantity_step"]},
            {"filterType":"NOTIONAL","minNotional":policy["minimum_notional"],"maxNotional":policy["maximum_notional"],
                "applyMinToMarket":true,"applyMaxToMarket":false,"avgPriceMins":0}
        ]
    })
}

pub(super) fn originals(profile: Profile, model: &Value, wasm: Vec<u8>) -> Result<[Vec<u8>; 4]> {
    if wasm.len() != spot::PROBE_SIZE || hash(&wasm) != spot::PROBE_SHA256 {
        return Err(Error::RuleInstallation);
    }
    Ok(match profile {
        Profile::Spot => [
            wasm,
            compact_bytes(&json!({"symbols":[spot_symbol(&model["policy"])]})),
            compact_bytes(&model["policy"]),
            compact_bytes(&model["instrument"]),
        ],
        Profile::Usdm => [wasm, PUBLIC.to_vec(), ACCOUNT.to_vec(), INSTRUMENT.to_vec()],
    })
}

fn decimal(value: &str) -> Result<OnlyDecimal> {
    checked(value.parse())
}

fn spot_installation(session: WasmMarketSession, public: &[u8], model: &Value) -> Result<Value> {
    let original_sha256 = hash(public);
    let evidence = wit::SpotSymbolEvidence {
        exchange_info: public.to_vec(),
        source_ref: format!("frozen-simulation#{original_sha256}"),
        original_sha256,
        captured_at: "2026-12-01T00:00:00Z".into(),
    };
    let mut rules = checked(session.spot_rules(&evidence))?;
    let snapshot = checked(rules.snapshot())?;
    let instrument = checked(rules.model_instrument())?;
    let policy = &model["policy"];
    if snapshot.source_ref != evidence.source_ref
        || snapshot.captured_at != evidence.captured_at
        || snapshot.symbol_json != compact_bytes(&spot_symbol(policy))
        || snapshot.symbol_sha256 != hash(&snapshot.symbol_json)
        || instrument.instrument != Profile::Spot.instrument()
        || instrument.raw_symbol != "BTCUSDT"
        || decimal(&instrument.tick.0)? != decimal(text(policy, "price_tick")?)?
        || decimal(&instrument.step.0)? != decimal(text(policy, "quantity_step")?)?
        || instrument.tick.1 != 2
        || instrument.step.1 != 5
        || model["fee_rate"] != "0"
    {
        return Err(Error::RuleInstallation);
    }
    Ok(
        json!({"purpose":"FROZEN_SIMULATION","source":snapshot.source_ref,"captured_at":snapshot.captured_at,
        "symbol_sha256":snapshot.symbol_sha256,"snapshot_fingerprint":snapshot.fingerprint}),
    )
}

fn document(kind: wit::CryptoReferenceKind, bytes: &[u8]) -> Result<wit::ReferenceDocument> {
    let doc = checked(parse_record(bytes, JSON_LIMIT))?;
    Ok(wit::ReferenceDocument {
        kind,
        resource_id: text(&doc, "resource_id")?.into(),
        bytes: bytes.to_vec(),
        original_sha256: hash(bytes),
        reference_fingerprint: text(&doc["payload"], "authority_fingerprint")?.into(),
    })
}

fn usdm_installation(
    mut session: WasmMarketSession,
    objects: &[Vec<u8>; 4],
    model: &Value,
) -> Result<Value> {
    // 安装样本的覆盖截至 9 月 2 日，只验证限价、费率与保证金能力。12 月的资金费时点和
    // 上限取自单独冻结的模拟政策，不能将安装样本签成历史规则。
    const AT: &str = "2026-09-01T08:00:01Z";
    let public = document(wit::CryptoReferenceKind::UsdmPublic, &objects[1])?;
    let account = document(wit::CryptoReferenceKind::UsdmAccount, &objects[2])?;
    let mut references = checked(session.crypto_references(&public, Some(&account)))?;
    let settings = wit::DerivativeSettings {
        position: wit::PositionMode::Netting,
        margin: wit::MarginMode::Cross,
        leverage: "10".into(),
    };
    let rates = wit::FeeRates {
        maker: "0.0002".into(),
        taker: "0.0005".into(),
    };
    let mut binding = checked(references.bind_usdm(&settings, &rates))?;
    let mut compiled = checked(binding.compile(Profile::Usdm.instrument(), AT))?;
    let description = checked(compiled.description())?;
    let policy = &model["policy"];
    if description.original.sha != hash(&description.original.bytes)
        || description.perpetual.is_none()
        || decimal(&description.limits.tick)? != decimal(text(policy, "price_tick")?)?
        || decimal(&description.limits.step)? != decimal(text(policy, "quantity_step")?)?
        || policy["position_mode"] != "NETTING"
        || policy["margin_mode"] != "CROSS"
        || policy["leverage"] != settings.leverage
        || model["fee_rate"] != rates.taker
        || policy["funding_schedule"]["interval_seconds"] != 28800
    {
        return Err(Error::RuleInstallation);
    }
    for price in ["buy_limit", "sell_limit"] {
        checked(compiled.validate_limit(text(model, price)?, text(model, "quantity")?))?;
    }
    let margin = checked(compiled.margin_at("120"))?;
    if decimal(&margin.initial)? != decimal("12")?
        || decimal(&margin.maintenance)? != decimal("0.48")?
    {
        return Err(Error::RuleInstallation);
    }
    Ok(
        json!({"purpose":"INSTALLATION_PROBE_ONLY","as_of":AT,"compiled_sha256":description.original.sha,
        "public":public.reference_fingerprint,"account":account.reference_fingerprint,
        "maker":rates.maker,"taker":rates.taker,"leverage":settings.leverage,
        "margin_at_120":{"initial":margin.initial,"maintenance":margin.maintenance}}),
    )
}

pub(super) fn install(profile: Profile, model: &Value, objects: &[Vec<u8>; 4]) -> Result<Value> {
    let budget = ResourceBudget {
        max_fuel_per_call: 50_000_000,
        ..ResourceBudget::default()
    };
    let declaration = wit::Declaration {
        plugin_id: "onlyalpha-market-crypto".into(),
        implementation: "rust-component".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        products: vec![
            "CRYPTO_SPOT".into(),
            "CRYPTO_USDM".into(),
            "BINANCE_SPOT_EXPERIMENTAL_NEXT_OPEN".into(),
        ],
    };
    let product = match profile {
        Profile::Spot => "CRYPTO_SPOT",
        Profile::Usdm => "CRYPTO_USDM",
    };
    let installation = json!({"world":"onlyalpha:provider/market-provider@1.0.0","host":HOST_RUNTIME_VERSION,
        "plugin_id":declaration.plugin_id,"implementation":declaration.implementation,"version":declaration.version,
        "products":declaration.products,"product":product,"artifact_sha256":spot::PROBE_SHA256,
        "artifact_size":objects[0].len(),"component_handles":16,"budget":budget.to_record()});
    let mut session = checked(WasmMarketSession::open_frozen(
        &objects[0],
        MarketInstallation {
            artifact_sha256: spot::PROBE_SHA256.into(),
            declaration,
            component_handles: 16,
        },
        budget,
    ))?;
    let id = text(&model["policy"], "scenario")?;
    let calendar = checked(session.continuous_calendar(id, "BINANCE"))?;
    if calendar.id != id
        || calendar.venue != "BINANCE"
        || calendar.timezone != "UTC"
        || !matches!(calendar.sessions.as_slice(),[row] if row.orders && row.market_data && row.kind=="CONTINUOUS")
        || !calendar.holidays.is_empty()
        || !calendar.weekend.is_empty()
        || !calendar.special.is_empty()
    {
        return Err(Error::RuleInstallation);
    }
    let reference = match profile {
        Profile::Spot => spot_installation(session, &objects[1], model)?,
        Profile::Usdm => usdm_installation(session, objects, model)?,
    };
    Ok(
        json!({"basis":"FROZEN_SIMULATION","installation":installation,"reference":reference,
        "calendar_id":id,"timezone":calendar.timezone,"rule_version":model["policy"]["scenario"]}),
    )
}
