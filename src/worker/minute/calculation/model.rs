//! 获批的单日限价模拟。成交柱取自正式来源，交易限制与费率是冻结模型参数。
use super::{MINUTE, Probe, Result, SPOT, TIMING, USDM, checked, require, timestamp};
use crate::admission::{SPOT_MINUTE_ENTRY, USDM_MINUTE_ENTRY};
use onlyalpha_broker::digest;
use onlyalpha_domain::{
    base::OnlyDomainModel, calendar::OnlyTradingCalendar, instrument::OnlyInstrument,
    market_rules::OnlyStaticLimitRules,
};
use onlyalpha_json::{Value, compact_text, json};

const CASH: &str = "1000.00000000";
const USDM_MODEL: &str = "ONLYALPHA_BINANCE_USDM_OFFICIAL_MINUTE_MODEL_V2";
const DAY: i64 = 1_796_083_200_000_000_000;
pub(super) const ACCOUNT: &str = "backtest-account";

fn spot_instrument() -> Value {
    let currency =
        |code: &str| json!({"schema_version":1,"code":code,"precision":8,"currency_type":"CRYPTO"});
    let step = json!({"schema_version":1,"value":"0.00001","precision":5});
    let symbol = json!({"schema_version":1,"value":"BTCUSDT"});
    json!({"schema_version":2,"model_type":"OnlyInstrument",
        "instrument_id":{"schema_version":1,"symbol":symbol,"venue":{"schema_version":1,"value":"BINANCE"}},
        "raw_symbol":symbol,"asset_class":"CRYPTOCURRENCY","instrument_type":"CRYPTO_SPOT","market_type":"CASH",
        "quote_currency":currency("USDT"),"settlement_currency":currency("USDT"),"price_precision":2,"quantity_precision":5,
        "tick_size":{"schema_version":1,"value":"0.01","precision":2},"step_size":step,
        "contract_multiplier":{"schema_version":1,"value":"1","precision":0},"base_currency":currency("BTC"),
        "margin_currency":null,"minimum_quantity":step,"maximum_quantity":null,"minimum_notional":null,"maximum_notional":null,
        "minimum_price":null,"maximum_price":null,"lot_size":null,"instrument_version":1,"activation_time":null,
        "effective_from":null,"effective_to":null,"timezone":"UTC","trading_calendar_id":null,"session_profile_id":null,"status":"ACTIVE"})
}

fn fee_catalog(taker: &str) -> Value {
    let family = "ONLYALPHA_OFFLINE_USDM_SIMULATION";
    let fee = |id: &str, kind: &str, rate: &str| {
        let zero = id == "zero";
        let term = if zero {
            json!({"kind":"FIXED","amount":"0"})
        } else {
            json!({"kind":"RATE","basis":"NOTIONAL","amount":rate})
        };
        json!({"direction":"CHARGE","scope":"FILL","minimum":null,"maximum":null,
            "quantum":"0.00000001","rounding":"HALF_EVEN","pipeline":"ROUND_THEN_BOUNDS",
            "side":null,"offset":null,"id":id,"type":kind,
            "authority":if zero {"BROKER"} else {"MARKET"},
            "resolution":if zero {"ORDER_FIXED"} else {"FILL_EFFECTIVE"},
            "terms":[term],"liquidity":if zero {None} else {Some(id.to_ascii_uppercase())}})
    };
    json!({"schema_version":1,"market_pack":{"id":family,"version":"1","families":[family]},
    "broker_contract":{"id":"ONLYALPHA_OFFLINE_SIMULATION_ZERO_COMMISSION","version":"1",
        "broker":"virtual","account":ACCOUNT,"families":["zero"]},
    "schedules":[
        {"namespace":"BROKER","family":"zero","version":"1","from":1,"to":null,
        "scope":{"broker":"virtual","account":ACCOUNT,"currency":"USDT"},"rules":[fee("zero","BROKER_COMMISSION","0")]},
        {"namespace":"MARKET","family":family,"version":"1","from":1,"to":null,
        "scope":{"market":"BINANCE_USDM","venue":"BINANCE","instrument_class":"DERIVATIVE","currency":"USDT"},
        "rules":[fee("maker","MAKER_FEE","0.0002"),fee("taker","TAKER_FEE",taker)]}
    ]})
}

pub(crate) fn calendar(profile: &str) -> Result<OnlyTradingCalendar> {
    let model_id = match profile {
        SPOT => "binance-spot-offline-minute-replay-v1",
        USDM => USDM_MODEL,
        _ => return Err("MINUTE_PROFILE".into()),
    };
    checked(OnlyTradingCalendar::from_record(&json!({
        "schema_version":1,"calendar_id":{"schema_version":1,"value":model_id},"venue_id":{"schema_version":1,"value":"BINANCE"},
        "timezone":{"schema_version":1,"name":"UTC"},"sessions":[{"schema_version":1,"name":"continuous","opens_at":"00:00:00",
        "closes_at":"00:00:00","session_type":"CONTINUOUS","belongs_to_trading_day_offset":0,"allows_orders":true,
        "allows_market_data":true}],"holidays":[],"weekend_days":[],"session_profile_id":null,"special_schedules":[],
        "calendar_version":1,"effective_from":null,"effective_to":null})))
}

pub(super) fn assemble(
    profile: &str,
    original: &Value,
    start_ns: i64,
    end_ns: i64,
    probe: Option<Probe>,
) -> Result<Value> {
    let cash = match probe {
        Some(Probe::Liquidation) if profile == USDM => "15.00000000",
        Some(Probe::Liquidation) => return Err("MINUTE_PROFILE".into()),
        _ => CASH,
    };
    let expected = if probe.is_some() {
        (DAY + 954 * MINUTE, DAY + 966 * MINUTE)
    } else {
        (DAY, DAY + 1440 * MINUTE)
    };
    require((start_ns, end_ns) == expected, "MINUTE_WINDOW")?;
    let (instrument, market, entry, matching, quantity, fee, model_id) = match profile {
        SPOT if original.is_null() => (
            spot_instrument(),
            "BINANCE_SPOT",
            SPOT_MINUTE_ENTRY,
            "NEXT_BAR_CASH_SPOT",
            "0.00200",
            "0",
            "binance-spot-offline-minute-replay-v1",
        ),
        USDM => (
            original.clone(),
            "BINANCE_USDM",
            USDM_MINUTE_ENTRY,
            "NEXT_BAR_LINEAR_PERPETUAL_CROSS_V1",
            "0.002",
            "0.0005",
            USDM_MODEL,
        ),
        _ => return Err("MINUTE_PROFILE".into()),
    };
    let spot = profile == SPOT;
    let id = if spot {
        "BTCUSDT.BINANCE"
    } else {
        "BTCUSDT-PERP.BINANCE"
    };
    let parsed = checked(OnlyInstrument::from_record(&instrument))?;
    require(
        parsed.to_record() == instrument
            && parsed.specification().instrument_id().to_string() == id
            && instrument["quote_currency"]["code"] == "USDT"
            && instrument["quote_currency"]["precision"] == 8
            && instrument["settlement_currency"] == instrument["quote_currency"]
            && instrument["status"] == "ACTIVE"
            && instrument["contract_multiplier"]["value"] == "1"
            && instrument["price_precision"] == 2
            && (spot
                || (instrument["instrument_type"] == "CRYPTO_PERPETUAL"
                    && instrument["contract_type"] == "LINEAR"
                    && instrument["quantity_precision"] == 3
                    && instrument["tick_size"]["value"] == "0.10"
                    && instrument["step_size"]["value"] == "0.001")),
        "MINUTE_INSTRUMENT",
    )?;
    let calendar = calendar(profile)?;
    let start = checked(timestamp(start_ns).to_datetime_exact())?.to_string();
    let end = checked(timestamp(if spot { end_ns } else { end_ns + 1000 }).to_datetime_exact())?
        .to_string();
    let mut policy = json!({"compiled_policy_version":2,"market_product":market,
        "instrument_id":id,"provider_status":"TRADING","scenario":model_id,
        "rules_authority":{"author":"OnlyAlpha","source":"ONLYALPHA_OFFLINE_SIMULATION","purpose":"OFFICIAL_MINUTE_MODEL"},
        "coverage_start":start,"coverage_end":end,"account_coverage_start":start,"account_coverage_end":end,"as_of":start,
        "price_tick":instrument["tick_size"]["value"],"quantity_step":instrument["step_size"]["value"],
        "minimum_price":instrument["tick_size"]["value"],"minimum_quantity":instrument["step_size"]["value"],
        "minimum_notional":"5","maximum_price":null,"maximum_quantity":null,"maximum_notional":null,
        "contract_multiplier":"1","settlement_currency":"USDT","continuous_24x7":true,"timezone":"UTC"});
    if spot {
        policy["maximum_price"] = json!("1000000");
        policy["maximum_quantity"] = json!("9000");
        policy["maximum_notional"] = json!("9000000");
    } else {
        policy["position_mode"] = json!("NETTING");
        policy["margin_mode"] = json!("CROSS");
        policy["contract_type"] = json!("LINEAR");
        policy["leverage"] = json!("10");
        policy["funding_schedule"] = json!({"interval_seconds":28800,"boundary_offset_seconds":0,
            "valuation_price_kind":"MARK","provider_semantic_version":TIMING});
        policy["margin_segments"] = json!([{"lower_bound":"0","upper_bound":"100000","initial_slope":"0.10",
            "initial_intercept":"0","maintenance_slope":"0.004","maintenance_intercept":"0"}]);
    }
    policy["rules_sha256"] = json!(digest(&policy));
    policy["market_reference"] = json!(digest(&instrument));
    policy["account_reference"] = json!(digest(&json!([ACCOUNT, cash, fee])));
    policy["binding_fingerprint"] = json!(digest(&json!([profile, probe.is_some(), policy])));
    let rules = checked(OnlyStaticLimitRules::from_compiled_policy_json(
        &compact_text(&policy),
        &digest(&policy),
    ))?;
    let mut model = json!({"profile":profile,"market":market,"instrument":instrument,"entry_point":entry,
        "open_at_ns":DAY + 955*MINUTE,"close_at_ns":DAY + 965*MINUTE,
        "quantity":quantity,"buy_limit":"61050.00","sell_limit":"61060.00","initial_cash":cash,
        "fee_rate":fee,"fee_catalog":if spot {Value::Null} else {fee_catalog(fee)},
        "venue_config":{"matching":{"type":matching},"latency":{"submit_ns":0,"acceptance_ns":0,"fill_ns":0}},
        "calendar":calendar.to_record(),"limit_rules":rules.to_record(),"policy":policy});
    if !spot {
        // 该批公开行情不提供逐账户 ADL 事件。冻结空序列，不从行情推测。
        model["forced_reductions"] =
            json!({"schema_version":1,"model":"ONLYALPHA_CROSS_MARK_V1","adl_events":[]});
    }
    Ok(model)
}
