//! 已签发的限价模拟。成交柱取自正式来源，交易限制与费率是冻结模型参数。
use super::{MINUTE, Result, SPOT, TIMING, USDM, checked, require, timestamp};
use crate::admission::{SPOT_BLEND_ENTRY, SPOT_MINUTE_ENTRY, USDM_BLEND_ENTRY, USDM_MINUTE_ENTRY};
use onlyalpha_broker::digest;
use onlyalpha_domain::{
    base::OnlyDomainModel, calendar::OnlyTradingCalendar, instrument::OnlyInstrument,
    market_rules::OnlyStaticLimitRules,
};
use onlyalpha_json::{Value, compact_text, json};

const CASH: &str = "1000.00000000";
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
        USDM => TIMING,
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
    probe: bool,
) -> Result<Value> {
    build(profile, original, start_ns, end_ns, probe, None)
}

pub(crate) fn cash_text(raw: &Value) -> Result<&str> {
    let value = raw.as_str().ok_or("MINUTE_CASH")?;
    let (whole, frac) = value.split_once('.').unwrap_or((value, ""));
    require(
        !whole.is_empty()
            && whole.len() <= 30
            && (whole == "0" || !whole.starts_with('0'))
            && !value.ends_with('.')
            && frac.len() <= 8
            && whole
                .bytes()
                .chain(frac.bytes())
                .all(|b| b.is_ascii_digit())
            && value.bytes().any(|b| matches!(b, b'1'..=b'9')),
        "MINUTE_CASH",
    )?;
    Ok(value)
}

// 保持各市场原有排空时钟，不能在页尾提前终结挂单。
pub(super) fn terminal_at(spot: bool, end: i64) -> i64 {
    end + if spot { 1 } else { 1_000 }
}

pub(crate) fn run_model(
    profile: &str,
    simulation: &Value,
    definition: &Value,
    cash: Option<&Value>,
    start: i64,
    end: i64,
) -> Result<Value> {
    let instrument = match profile {
        SPOT => simulation["instrument"].clone(),
        USDM if simulation.is_null() => {
            checked(crate::runtime_generation::minute_contract_instrument())?
        }
        _ => return Err("MINUTE_PROFILE".into()),
    };
    let cash = cash.map(cash_text).transpose()?.unwrap_or(CASH);
    // RunConfiguration 使用结算币种的定点金额，券商初始绑定必须取相同的十进制表示。
    let (whole, fraction) = cash.split_once('.').unwrap_or((cash, ""));
    let cash = format!("{whole}.{fraction:0<8}");
    let params = &definition["params"];
    let quantity = if profile == SPOT {
        "target_quantity"
    } else {
        "quantity"
    };
    // 权重由策略修订声明。fast、slow、close 也可作为组合别名，不能据此推断入口。
    let mut weights = Value::Null;
    if params
        .as_object()
        .is_some_and(|p| p.keys().any(|k| k.starts_with("weight_q18_")))
    {
        let decoded =
            checked(onlyalpha_strategy::definition::StrategyDefinition::from_record(definition))?;
        let entry = if profile == SPOT {
            SPOT_BLEND_ENTRY
        } else {
            USDM_BLEND_ENTRY
        };
        let aliases = checked(crate::admission::blend_weights(&decoded, entry))?;
        weights = json!({});
        for alias in aliases.keys() {
            weights[alias] = json!(super::number(
                &params[format!("weight_q18_{alias}")],
                "integer"
            )?);
        }
    }
    let conditional = params.get("conditions").is_some();
    let dual =
        !conditional && weights.is_null() && definition["factors"].get("entry_signal").is_some();
    if dual {
        checked(crate::admission::exact_fields(
            &definition["factors"],
            &["entry_signal", "exit_signal"],
        ))?;
    }
    let threshold =
        !conditional && weights.is_null() && definition["factors"].get("signal").is_some();
    let mut management = json!({});
    for key in onlyalpha_strategy::management::PARAMETERS {
        if let Some(value) = params.get(key) {
            management[key] = json!(super::number(value, "integer")?);
        }
    }
    let managed = management.as_object().ok_or("MINUTE_MANAGEMENT")?.len();
    let mean = !conditional && weights.is_null() && definition["factors"].get("fast").is_some();
    if mean {
        require(
            params.as_object().is_some_and(|p| p.len() == 3 + managed)
                && definition["factors"].get("slow").is_some(),
            "MINUTE_MEAN_PARAMETERS",
        )?;
    }
    let offsets = if params.get("buy_offset_bps").is_some()
        || params.get("sell_offset_bps").is_some()
    {
        let decoded =
            checked(onlyalpha_strategy::definition::StrategyDefinition::from_record(definition))?;
        checked(onlyalpha_strategy::limits::CloseOffsets::from_params(
            decoded.params(),
        ))?
        .map(|v| v.basis_points())
    } else {
        None
    };
    let settings = json!({"conditions":params["conditions"],"management":management,"offsets_bps":offsets,"mean":mean,"weights_q18":weights,"threshold":threshold,"dual":dual,
        "entry_direction":params["entry_direction"]["integer"],"exit_direction":params["exit_direction"]["integer"], "signal_direction":params["signal_direction"]["integer"],
        "open_threshold":params["open_threshold"]["decimal"],"close_threshold":params["close_threshold"]["decimal"],"open_at_ns":params["open_at_ns"]["integer"],"close_at_ns":params["close_at_ns"]["integer"],
        "quantity":params[quantity].get("decimal").unwrap_or(&params[quantity]),"buy_limit":params["buy_limit"]["decimal"],"sell_limit":params["sell_limit"]["decimal"],
        "initial_cash":cash,"source_rules":simulation});
    build(profile, &instrument, start, end, false, Some(&settings))
}

fn build(
    profile: &str,
    original: &Value,
    start_ns: i64,
    end_ns: i64,
    probe: bool,
    settings: Option<&Value>,
) -> Result<Value> {
    let expected = if probe {
        (DAY + 954 * MINUTE, DAY + 966 * MINUTE)
    } else {
        (DAY, DAY + 1440 * MINUTE)
    };
    let mean = settings.is_some_and(|p| p["mean"] == true);
    let blend = settings.is_some_and(|p| p["weights_q18"].is_object());
    let threshold = settings.is_some_and(|p| p["threshold"] == true);
    let dual = settings.is_some_and(|p| p["dual"] == true);
    let conditional = settings.is_some_and(|s| !s["conditions"].is_null());
    let continuous = blend || mean || threshold || dual || conditional;
    if continuous {
        require(
            (profile == SPOT
                || (profile == USDM
                    && start_ns % (1440 * MINUTE) == 0
                    && end_ns % (1440 * MINUTE) == 0))
                && start_ns >= 0
                && end_ns <= i64::MAX - 1000
                && end_ns > start_ns
                && end_ns - start_ns >= 3 * MINUTE
                && start_ns % MINUTE == 0
                && end_ns % MINUTE == 0,
            "MINUTE_WINDOW",
        )?;
    } else if let Some(params) = settings {
        let open = super::number(params, "open_at_ns")?;
        let close = super::number(params, "close_at_ns")?;
        require(
            start_ns >= 0
                && start_ns < open
                && open < close
                && close < end_ns
                && end_ns <= i64::MAX - 1000
                && [start_ns, open, close, end_ns]
                    .into_iter()
                    .all(|t| t % MINUTE == 0)
                && (profile != USDM
                    || (start_ns % (1440 * MINUTE) == 0 && end_ns % (1440 * MINUTE) == 0)),
            "MINUTE_WINDOW",
        )?;
    } else {
        require((start_ns, end_ns) == expected, "MINUTE_WINDOW")?;
    }
    let (instrument, market, entry, matching, quantity, fee, model_id) = match profile {
        SPOT if original.is_null() || settings.is_some() => (
            if settings.is_some() {
                original.clone()
            } else {
                spot_instrument()
            },
            "BINANCE_SPOT",
            if conditional {
                crate::admission::SPOT_CONDITIONAL_ENTRY
            } else if dual {
                crate::admission::SPOT_DUAL_ENTRY
            } else if threshold {
                crate::admission::SPOT_THRESHOLD_ENTRY
            } else if blend {
                SPOT_BLEND_ENTRY
            } else if mean {
                crate::admission::MOVING_AVERAGE_ENTRY
            } else {
                SPOT_MINUTE_ENTRY
            },
            "NEXT_BAR_CASH_SPOT",
            "0.00200",
            "0",
            "binance-spot-offline-minute-replay-v1",
        ),
        USDM => (
            original.clone(),
            "BINANCE_USDM",
            if mean {
                crate::admission::USDM_MEAN_ENTRY
            } else if conditional {
                crate::admission::USDM_CONDITIONAL_ENTRY
            } else if dual {
                crate::admission::USDM_DUAL_ENTRY
            } else if threshold {
                crate::admission::USDM_THRESHOLD_ENTRY
            } else if blend {
                USDM_BLEND_ENTRY
            } else {
                USDM_MINUTE_ENTRY
            },
            "NEXT_BAR_LINEAR_PERPETUAL",
            "0.002",
            "0.0005",
            TIMING,
        ),
        _ => return Err("MINUTE_PROFILE".into()),
    };
    let spot = profile == SPOT;
    let parsed = checked(OnlyInstrument::from_record(&instrument))?;
    let id = parsed.specification().instrument_id().to_string();
    if spot {
        require(
            crate::market_source::spot_pair(&id)
                && instrument["instrument_type"] == "CRYPTO_SPOT"
                && instrument["market_type"] == "CASH"
                && format!(
                    "{}USDT.BINANCE",
                    super::text(&instrument["base_currency"], "code")?
                ) == id
                && format!(
                    "{}.BINANCE",
                    super::text(&instrument["raw_symbol"], "value")?
                ) == id,
            "MINUTE_PAIR",
        )?;
    } else {
        require(id == crate::integration::USDM_INSTRUMENT, "MINUTE_CONTRACT")?;
    }
    require(
        parsed.to_record() == instrument
            && instrument["quote_currency"]["code"] == "USDT"
            && instrument["quote_currency"]["precision"] == 8
            && instrument["settlement_currency"] == instrument["quote_currency"]
            && instrument["status"] == "ACTIVE"
            && instrument["contract_multiplier"]["value"] == "1"
            && (spot || instrument["price_precision"] == 2)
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
    // 规则终点不含端点，精度为微秒。连续策略及撤单后仍生效的清仓可在末根收盘发单。
    // 只覆盖该决策时刻，不改变行情终点和券商按纳秒处理的到期时刻。
    let may_replace_sale = settings.is_some_and(|p| {
        [
            "partial_close_bps",
            "drawdown_reduce_bps",
            "daily_loss_reduce_bps",
            "daily_drawdown_reduce_bps",
            "drawdown_exit_bps",
        ]
        .iter()
        .any(|key| p["management"].get(*key).is_some())
            || p["management"]["exit_on_daily_loss"] == 1
            || p["management"]["exit_on_daily_drawdown"] == 1
    });
    let end = checked(
        timestamp(if spot && !continuous && !may_replace_sale {
            end_ns
        } else {
            end_ns + 1000
        })
        .to_datetime_exact(),
    )?
    .to_string();
    let mut policy = json!({"compiled_policy_version":2,"market_product":market,
        "instrument_id":id,"provider_status":"TRADING","scenario":model_id,
        "rules_authority":{"author":"OnlyAlpha","source":"ONLYALPHA_OFFLINE_SIMULATION","purpose":"OFFICIAL_MINUTE_MODEL"},
        "coverage_start":start,"coverage_end":end,"account_coverage_start":start,"account_coverage_end":end,"as_of":start,
        "price_tick":instrument["tick_size"]["value"],"quantity_step":instrument["step_size"]["value"],
        "minimum_price":instrument["tick_size"]["value"],"minimum_quantity":instrument["step_size"]["value"],
        "minimum_notional":"5","maximum_price":null,"maximum_quantity":null,"maximum_notional":null,
        "contract_multiplier":"1","settlement_currency":"USDT","continuous_24x7":true,"timezone":"UTC"});
    if spot && let Some(params) = settings {
        let filters = &params["source_rules"];
        for k in [
            "minimum_price",
            "maximum_price",
            "minimum_quantity",
            "maximum_quantity",
            "minimum_notional",
            "maximum_notional",
        ] {
            require(
                filters[k].is_string()
                    || (k == "maximum_notional" && filters.get(k) == Some(&Value::Null)),
                "MINUTE_FILTER",
            )?;
            policy[k] = filters[k].clone();
        }
    } else if spot {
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
    let cash = settings
        .map(|s| super::text(s, "initial_cash"))
        .transpose()?
        .unwrap_or(CASH);
    policy["rules_sha256"] = json!(digest(&policy));
    policy["market_reference"] = json!(digest(&instrument));
    policy["account_reference"] = json!(digest(&json!([ACCOUNT, cash, fee])));
    policy["binding_fingerprint"] = json!(digest(&json!([profile, probe, policy])));
    let rules = checked(OnlyStaticLimitRules::from_compiled_policy_json(
        &compact_text(&policy),
        &digest(&policy),
    ))?;
    let mut model = json!({"profile":profile,"market":market,"instrument":instrument,"entry_point":entry,
        "open_at_ns":DAY + 955*MINUTE,"close_at_ns":DAY + 965*MINUTE,
        "quantity":quantity,"buy_limit":"61050.00","sell_limit":"61060.00","initial_cash":CASH,
        "fee_rate":fee,"fee_catalog":if spot {Value::Null} else {fee_catalog(fee)},
        "venue_config":{"matching":{"type":matching},"latency":{"submit_ns":0,"acceptance_ns":0,"fill_ns":0}},
        "calendar":calendar.to_record(),"limit_rules":rules.to_record(),"policy":policy});
    if let Some(params) = settings {
        for k in [
            "open_at_ns",
            "close_at_ns",
            "quantity",
            "buy_limit",
            "sell_limit",
            "initial_cash",
            "source_rules",
        ] {
            model[k] = params[k].clone();
        }
        if conditional {
            model["conditions"] = params["conditions"].clone();
        }
        if (blend || threshold) && !params["signal_direction"].is_null() {
            model["signal_direction"] = params["signal_direction"].clone();
        }
        if dual {
            for key in ["entry_direction", "exit_direction"] {
                let value = super::number(params, key)?;
                require(matches!(value, -1 | 1), "MINUTE_DUAL_DIRECTION")?;
                model[key] = json!(value);
            }
        }
        if dual || threshold || model.get("signal_direction").is_some() {
            for name in ["open_threshold", "close_threshold"] {
                model[name] = json!(super::text(params, name)?);
            }
        }
        if blend {
            model["weights_q18"] = params["weights_q18"].clone();
        }
        // 正式定时和连续策略都可能挂单至窗口末尾，安装探针不经过这个分支。
        model["venue_config"]["matching"]["expire_at_ns"] = json!(terminal_at(spot, end_ns));
        if continuous {
            let fields = model.as_object_mut().ok_or("MINUTE_MODEL")?;
            fields.remove("open_at_ns");
            fields.remove("close_at_ns");
        }
        let spec = parsed.specification();
        let qty = if params["quantity"].is_object() {
            let size = super::order_size(params)?;
            require(size.dynamic_size() && size.valid_size(), "MINUTE_SIZE")?;
            None
        } else {
            let q = checked(onlyalpha_domain::value::OnlyQuantity::new(
                checked(super::text(params, "quantity")?.parse())?,
                *spec.quantity_precision(),
            ))?;
            require(checked(spec.validates_quantity(&q))?, "MINUTE_QUANTITY")?;
            Some(q)
        };
        if params["management"]
            .as_object()
            .is_some_and(|m| !m.is_empty())
        {
            model["management"] = params["management"].clone();
        }
        if !params["offsets_bps"].is_null() {
            let fields = model.as_object_mut().ok_or("MINUTE_MODEL")?;
            fields.remove("buy_limit");
            fields.remove("sell_limit");
            model["offsets_bps"] = params["offsets_bps"].clone();
            // 在每次回调的时点按实际限价核对规则和名义金额。
            return Ok(model);
        }
        for (name, at) in [("buy_limit", "open_at_ns"), ("sell_limit", "close_at_ns")] {
            let price = checked(onlyalpha_domain::value::OnlyPrice::new(
                checked(super::text(params, name)?.parse())?,
                *spec.price_precision(),
            ))?;
            require(
                checked(spec.validates_price(&price))?
                    && rules
                        .minimum_price()
                        .as_ref()
                        .is_none_or(|min| price.value() >= min)
                    && rules
                        .maximum_price()
                        .as_ref()
                        .is_none_or(|max| price.value() <= max)
                    && checked(onlyalpha_domain::numeric::only_remainder(
                        price.value(),
                        rules.price_tick(),
                    ))?
                    .is_zero(),
                "MINUTE_LIMIT",
            )?;
            let Some(qty) = qty.as_ref() else { continue };
            require(
                checked(
                    rules.validates_at(
                        &price,
                        qty,
                        checked(
                            timestamp(if continuous {
                                start_ns + MINUTE
                            } else {
                                super::number(params, at)?
                            })
                            .to_datetime_exact(),
                        )?,
                    ),
                )?,
                "MINUTE_LIMIT",
            )?;
        }
    }
    Ok(model)
}
