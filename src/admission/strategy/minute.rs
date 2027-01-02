//! 分钟策略只消费已发布修订绑定的因子，按已签发映像核对原生回调和冻结输入。
use super::*;
use onlyalpha_calculation::factor_expr::{FactorExpr, Instruction};
use onlyalpha_domain::{calendar::OnlyTradingCalendar, time::OnlyTimestamp};
use onlyalpha_runtime::trading::{
    NamedFactorExpr,
    backtest::MinuteReplay,
    callback::{FrozenFactor, InstrumentCallback},
};
use onlyalpha_strategy::callback::NativeInstrumentStrategy;

pub(super) fn signals(entry: &str, definition: &StrategyDefinition) -> Result<[OnlyTimestamp; 2]> {
    let quantity = match entry {
        SPOT_MINUTE_ENTRY => "target_quantity",
        USDM_MINUTE_ENTRY => "quantity",
        _ => return Err(Error::Invalid),
    };
    let params = definition.params();
    let (Some(StrategyParameter::Integer(open)), Some(StrategyParameter::Integer(close))) =
        (params.get("open_at_ns"), params.get("close_at_ns"))
    else {
        return Err(Error::Invalid);
    };
    const MINUTE: i64 = 60_000_000_000;
    if !trade_fields(params, quantity, 5)
        || *open <= 0
        || open >= close
        || open % MINUTE != 0
        || close % MINUTE != 0
    {
        return Err(Error::Invalid);
    }
    Ok([*open, *close].map(|ns| OnlyTimestamp::from_unix_nanos(ns.into())))
}

pub(super) fn validate_close(expr: &FactorExpr, effective: &str) -> Result<()> {
    if effective != "{}"
        || expr.canonical() != "$close"
        || expr.minimum_observations() != 1
        || !matches!(expr.instructions(), [Instruction::Input(field)] if field == "close")
        || expr.fingerprint()
            != FactorExpr::compile("$close")
                .map_err(|_| Error::Corrupt)?
                .fingerprint()
    {
        return Err(Error::Conflict);
    }
    Ok(())
}

/// 参数化资产的规范表达式只供核对。重开必须以原声明和请求参数重新绑定。
pub(super) fn frozen_factor(alias: &str, field: &Value) -> Result<FrozenFactor> {
    // 导入子图展开后的规范式由表达式编译器约束，不能套用普通身份字段的长度。
    let source = field["expression"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= onlyalpha_calculation::factor_expr::MAX_EXPR_BYTES)
        .ok_or(Error::Invalid)?;
    let expression = if let Some(asset) = field.get("asset") {
        exact_fields(field, &["revision", "expression", "asset"])?;
        let bound = crate::admission::bind_frozen_asset(asset)?;
        NamedFactorExpr::from_bound_asset_as(alias, &bound)
    } else {
        exact_fields(field, &["revision", "expression"])?;
        NamedFactorExpr::compile(alias, source)
    }
    .map_err(|_| Error::Invalid)?;
    if expression.expr().canonical() != source {
        return Err(Error::Conflict);
    }
    Ok(FrozenFactor {
        revision: pin(&field["revision"])?.into(),
        expression,
    })
}

pub(crate) fn minute_factors(
    entry: &str,
    record: &Value,
    count: usize,
) -> Result<Vec<FrozenFactor>> {
    let aliases = bound_aliases(entry, record)?;
    let mut factors = Vec::with_capacity(aliases.len());
    for name in aliases {
        let field = &record[name];
        let factor = frozen_factor(name, field)?;
        let expr = factor.expression.expr();
        if is_blend(entry) || is_threshold(entry) || is_dual(entry) || is_conditional(entry) {
            weighted::nodes(expr)?;
            if expr.minimum_observations() > count {
                return Err(Error::Conflict);
            }
        } else if is_average(entry) {
            if !crate::factor_build::is_minute_average(expr) || expr.minimum_observations() > count
            {
                return Err(Error::Conflict);
            }
        } else if field.get("asset").is_some() || expr.canonical() != "$close" {
            return Err(Error::Conflict);
        }
        factors.push(factor);
    }
    if is_average(entry)
        && factors[0].expression.expr().minimum_observations()
            >= factors[1].expression.expr().minimum_observations()
    {
        return Err(Error::Conflict);
    }
    Ok(factors)
}

pub(super) fn threshold_parameters(definition: &StrategyDefinition, entry: &str) -> Result<()> {
    let quantity = match entry {
        SPOT_THRESHOLD_ENTRY | SPOT_DUAL_ENTRY | SPOT_CONDITIONAL_ENTRY => "target_quantity",
        USDM_THRESHOLD_ENTRY | USDM_DUAL_ENTRY | USDM_CONDITIONAL_ENTRY => "quantity",
        _ => return Err(Error::Invalid),
    };
    let params = definition.params();
    if is_conditional(entry) {
        if !trade_fields(params, quantity, 4) {
            return Err(Error::Invalid);
        }
        onlyalpha_strategy::conditions::plan(params).map_err(|_| Error::Invalid)?;
        return Ok(());
    }
    if is_dual(entry) {
        if !trade_fields(params, quantity, 7) {
            return Err(Error::Invalid);
        }
        onlyalpha_strategy::weighted::DualSignals::new(params).map_err(|_| Error::Invalid)?;
        return Ok(());
    }
    if !trade_fields(
        params,
        quantity,
        5 + usize::from(params.contains_key("signal_direction")),
    ) {
        return Err(Error::Invalid);
    }
    onlyalpha_strategy::weighted::thresholds(params).map_err(|_| Error::Invalid)?;
    Ok(())
}

pub(super) fn contract_mean_parameters(definition: &StrategyDefinition) -> Result<()> {
    trade_fields(definition.params(), "quantity", 3)
        .then_some(())
        .ok_or(Error::Invalid)
}

pub(super) fn mean_parameters(definition: &StrategyDefinition, limit: bool) -> Result<()> {
    trade_fields(
        definition.params(),
        "target_quantity",
        if limit { 3 } else { 1 },
    )
    .then_some(())
    .ok_or(Error::Invalid)
}

pub(super) fn trade_fields(
    params: &BTreeMap<String, StrategyParameter>,
    quantity: &str,
    count: usize,
) -> bool {
    let managed = onlyalpha_strategy::management::Management::count(params);
    (count != 1 || managed == 0)
        && onlyalpha_strategy::management::Management::validate_plan(params).is_ok()
        && params.len() == count + managed
        && params
            .get(quantity)
            .is_some_and(|q| q.valid_size() && (count != 1 || !q.dynamic_size()))
        && (count == 1 || onlyalpha_strategy::limits::CloseOffsets::from_params(params).is_ok())
}

/// ATR(1) 与真实波幅拥有同一计算图，重建时还要查原冻结资产名。
pub(crate) fn frozen_atr(records: &Value, factors: &[FrozenFactor]) -> bool {
    records["atr"]["asset"]["name"] == "atr"
        && factors.iter().any(|f| {
            f.expression.name() == "atr" && crate::factor_build::is_atr(f.expression.expr())
        })
}

#[cfg(test)]
#[test]
fn frozen_atr_requires_the_published_asset_even_for_period_one() {
    use crate::factor_build::{BAR_ASSETS, VOLUME_ASSETS};
    for ((name, source), parameters, valid) in [
        (VOLUME_ASSETS[0], json!({"period":1}), true),
        (BAR_ASSETS[1], json!({}), false),
    ] {
        let asset = json!({"name":name,"source":source,"parameters":parameters});
        let bound = crate::admission::bind_frozen_asset(&asset).unwrap();
        let records = json!({"atr":{"revision":"a".repeat(64),"asset":asset,"expression":bound.expr().canonical()}});
        let f = frozen_factor("atr", &records["atr"]).unwrap();
        assert!(crate::factor_build::is_atr(f.expression.expr()));
        assert_eq!(frozen_atr(&records, &[f]), valid);
    }
}
/// 准备与执行共用装载路径。实际映像由装载方核验，不能由策略定义指定。
pub(crate) fn minute_callback(
    entry: &str,
    image: &str,
    definition: &Value,
    factors: &Value,
    replay: &dyn MinuteReplay,
    calendar: &OnlyTradingCalendar,
) -> Result<(NativeInstrumentStrategy, Vec<FrozenFactor>)> {
    let valid = |id: &str| match entry {
        SPOT_MINUTE_ENTRY
        | MOVING_AVERAGE_ENTRY
        | SPOT_BLEND_ENTRY
        | SPOT_THRESHOLD_ENTRY
        | SPOT_DUAL_ENTRY
        | SPOT_CONDITIONAL_ENTRY => crate::market_source::spot_pair(id),
        USDM_MINUTE_ENTRY
        | USDM_BLEND_ENTRY
        | USDM_THRESHOLD_ENTRY
        | USDM_DUAL_ENTRY
        | USDM_CONDITIONAL_ENTRY
        | USDM_MEAN_ENTRY => id == crate::integration::USDM_INSTRUMENT,
        _ => false,
    };
    let parsed = StrategyDefinition::from_record(definition).map_err(|_| Error::Invalid)?;
    let times = if is_blend(entry) {
        blend_weights(&parsed, entry)?;
        None
    } else if is_threshold(entry) || is_dual(entry) || is_conditional(entry) {
        threshold_parameters(&parsed, entry)?;
        None
    } else if entry == USDM_MEAN_ENTRY {
        contract_mean_parameters(&parsed)?;
        None
    } else if entry == MOVING_AVERAGE_ENTRY {
        mean_parameters(&parsed, true)?;
        None
    } else {
        Some(signals(entry, &parsed)?)
    };
    if parsed.to_record() != *definition {
        return Err(Error::Conflict);
    }
    if parsed.input()
        != &replay
            .strategy_input(calendar)
            .map_err(|_| Error::Invalid)?
        || !valid(&replay.instrument_id().to_string())
        || times
            .iter()
            .flatten()
            .any(|at| replay.index_of(at).is_none())
    {
        return Err(Error::Conflict);
    }
    let records = factors;
    let factors = minute_factors(entry, records, replay.len())?;
    if onlyalpha_strategy::management::Management::validate_plan(parsed.params())
        .map_err(|_| Error::Invalid)?
        .uses_atr()
        && !frozen_atr(records, &factors)
    {
        return Err(Error::Conflict);
    }
    let strategy = registry_for_executable(image)?
        .load(entry, parsed)
        .map_err(|_| Error::Conflict)?;
    InstrumentCallback::new(&strategy, &factors).map_err(|_| Error::Conflict)?;
    Ok((strategy, factors))
}

#[cfg(test)]
pub(crate) use tests::official_signals;

#[cfg(test)]
mod tests {
    use super::*;
    include!("weighted_days.rs");
    use crate::{
        runtime_generation::{MINUTE_SPOT_PROFILE, MINUTE_USDM_PROFILE},
        worker::{minute::calculation::calendar, spot::validate_minute},
    };
    use onlyalpha_domain::{
        base::OnlyDomainModel,
        enums::{OnlyAdjustmentType, OnlySessionType},
        market::{OnlyBar, OnlyBarInput, OnlyBarSemantic, OnlyBarType, OnlyBarTypeInput},
        value::{OnlyPrice, OnlyQuantity},
    };
    use onlyalpha_runtime::trading::backtest::{SingleInstrumentReplay, Source};
    use onlyalpha_strategy::{callback::StrategySchedule, definition::FactorBinding};

    const START: i64 = 1_796_083_200_000_000_000;
    const MINUTE: i64 = 60_000_000_000;

    #[derive(Clone, Copy)]
    enum SpotSample<'a> {
        Csv(&'a str),
        OfficialThreeDays,
        OfficialFiveDays,
        Rising,
        FourthMidnight,
    }

    // 受控时钟与逐分钟变化的模拟收盘价，只验证因子、回调和恢复，不作历史行情证据。
    fn simulated_window(instrument: &str, origin: i64, count: i64) -> SingleInstrumentReplay {
        fixture_window(instrument, origin, count, SpotSample::Rising)
    }

    fn fixture_source(instrument: &str, raw: &[u8], count: i64) -> Source {
        Source::new(
            &sha256_hex(instrument.as_bytes()),
            &sha256_hex(raw),
            &sha256_hex(b"mock-binding"),
            "simulated-day",
            0,
            count as u64,
        )
        .unwrap()
    }

    fn fixture_window(
        instrument: &str,
        origin: i64,
        count: i64,
        sample: SpotSample<'_>,
    ) -> SingleInstrumentReplay {
        // 官方归档固定写八位小数。只消去小数尾零，超出规则精度的非零位仍由领域类型拒绝。
        fn decimal(s: &str) -> &str {
            if s.contains('.') {
                s.trim_end_matches('0').trim_end_matches('.')
            } else {
                s
            }
        }
        let clock = |i: i64| OnlyTimestamp::from_unix_nanos((origin + i * MINUTE).into());
        let window = |bars, raw: &[u8]| {
            let source = fixture_source(instrument, raw, count);
            SingleInstrumentReplay::new_for_window(source, bars, &clock(0), &clock(count)).unwrap()
        };
        let (mut lines, raw): (_, &[u8]) = match sample {
            SpotSample::OfficialThreeDays => {
                let days =
                    crate::worker::minute::calculation::official_history::research_days(false);
                assert_eq!(days.len(), 3);
                assert!(days.iter().all(|rows| rows.len() == 1440));
                return window(
                    days.into_iter().flatten().collect(),
                    b"binance-spot-2026-12-03-05",
                );
            }
            SpotSample::OfficialFiveDays => {
                let bars = crate::worker::minute::calculation::official_history::spot();
                return window(bars, b"binance-spot-2026-12-01-05");
            }
            SpotSample::Csv(csv) => (Some(csv.lines()), csv.as_bytes()),
            SpotSample::Rising => (None, b"mock-bars"),
            SpotSample::FourthMidnight => (None, b"simulated-fourth-midnight"),
        };
        let bar_type = OnlyBarType::new(OnlyBarTypeInput {
            instrument_id: instrument.parse().unwrap(),
            semantic: OnlyBarSemantic::fixed_duration(1.into(), None).unwrap(),
        })
        .unwrap();
        let bars = (0..count)
            .map(|i| {
                let price = |s: &str| OnlyPrice::new(decimal(s).parse().unwrap(), 2).unwrap();
                let quantity = |s: &str| OnlyQuantity::new(decimal(s).parse().unwrap(), 5).unwrap();
                let (open, high, low, close, volume) = if let Some(lines) = &mut lines {
                    let row = lines.next().unwrap().split(',').collect::<Vec<_>>();
                    assert_eq!(row.len(), 12);
                    assert_eq!(row[0].parse::<i64>().unwrap() * 1000, origin + i * MINUTE);
                    assert_eq!(
                        (row[6].parse::<i64>().unwrap() + 1) * 1000,
                        origin + (i + 1) * MINUTE
                    );
                    (
                        price(row[1]),
                        price(row[2]),
                        price(row[3]),
                        price(row[4]),
                        quantity(row[5]),
                    )
                } else {
                    let value = if matches!(sample, SpotSample::FourthMidnight) {
                        price(if (20..5760).contains(&(i + 1)) {
                            "60020"
                        } else {
                            "60000"
                        })
                    } else {
                        price(&(60_000 + i).to_string())
                    };
                    (
                        value.clone(),
                        value.clone(),
                        value.clone(),
                        value,
                        quantity("1"),
                    )
                };
                let start = clock(i).to_datetime_exact().unwrap();
                let end = clock(i + 1).to_datetime_exact().unwrap();
                OnlyBar::new(OnlyBarInput {
                    bar_type: bar_type.clone(),
                    open,
                    high,
                    low,
                    close,
                    volume,
                    quote_volume: None,
                    turnover: None,
                    trade_count: None,
                    open_interest: None,
                    bar_start: start,
                    bar_end: end,
                    ts_event: end,
                    ts_init: end,
                    is_closed: true,
                    revision: 0.into(),
                    adjustment_type: OnlyAdjustmentType::Raw,
                    trading_day: start.date(),
                    session_type: OnlySessionType::Continuous,
                })
                .unwrap()
            })
            .collect();
        window(bars, raw)
    }

    #[test]
    fn typed_minute_window_crosses_flat_input_limit() {
        use onlyalpha_runtime::trading::backtest::{
            Inputs, PagedMinuteReplay, PerpetualBacktestRequest,
        };
        use std::sync::Arc;
        let count = 65_537;
        let instrument = "ETHUSDT.BINANCE";
        let replay = Arc::new(simulated_window(instrument, START, count));
        let records = replay.inputs().records();
        let original = Arc::clone(&replay);
        let end = START + count * MINUTE;
        let paged = PagedMinuteReplay::try_for_window(
            fixture_source(instrument, b"mock-bars", count),
            move |page| {
                Ok(original.inputs().records()[page * 1440..]
                    .iter()
                    .take(1440)
                    .map(|input| input.bar().clone())
                    .collect())
            },
            &OnlyTimestamp::from_unix_nanos(START.into()),
            &OnlyTimestamp::from_unix_nanos(end.into()),
        )
        .unwrap();
        let binding = |input: &dyn MinuteReplay| {
            PerpetualBacktestRequest::input_fingerprint(input, end + 1_000, &[])
        };
        assert_eq!(binding(&paged), binding(replay.as_ref()));
        let mut cursor = paged.cursor();
        assert_eq!(records.len(), count as usize);
        assert_eq!(replay.panel().periods(), records.len());
        for i in [1439, 1440, 65_535, 65_536] {
            assert_eq!(cursor.get(i).unwrap(), &records[i]);
            assert_eq!(records[i].sequence(), i as u64 + 1);
            assert_eq!(
                records[i].visible_ns(),
                (START + (i as i64 + 1) * MINUTE).into()
            );
            assert_eq!(
                replay.panel().timestamps()[i].unix_nanos(),
                &records[i].visible_ns()
            );
        }
        let pin = replay.inputs().fingerprint();
        assert_eq!(pin.len(), 64);
        assert_ne!(pin, replay.panel().content_digest());
        drop(cursor);
        drop(paged);
        let mut document = replay.inputs().record();
        drop(replay);
        assert_eq!(document["schema_version"], 2);
        assert_eq!(document["pages"].as_array().unwrap().len(), 46);
        let recovered = Inputs::from_record(&document).unwrap();
        assert_eq!(recovered.fingerprint(), pin);
        drop(recovered);
        document["pages"][1][0] = document["pages"][0][1439].clone();
        assert!(Inputs::from_record(&document).is_err());
    }

    // 受控 ETH 模拟样本跨 UTC 午夜，实际进入 Runtime、资金账和冷读复核。
    #[test]
    fn parameterized_spot_crosses_midnight_and_rechecks_original_economics() {
        assert_window(12, &[1, 5, 6, 7, 12], "2500.27700000");
    }

    #[test]
    fn minute_pages_keep_position_through_boundary_and_reject_rewritten_evidence() {
        // 第 128 根回调仍持仓，第 130 根回调才平仓。两段执行与整段应逐字节相等。
        assert_window(132, &[128], "2500.63700000");
    }

    // 受控的单策略、单标的快测。两笔成交跨过默认的 1,440 根分段边界。
    // 不重复运行发布、冷读或故障注入，计时不参与经济结果和准入判断。
    #[test]
    fn spot_minute_throughput_preserves_cash_across_daily_cut() {
        use crate::worker::minute::calculation;
        let mut timer = calculation::Timing::start();
        let (request, _) = window_request(1443, SpotSample::Rising);
        timer.request_ready();
        let result = calculation::compute_timed(&request, &mut timer).unwrap();
        let bytes = onlyalpha_json::compact_bytes(&result);
        let output_end = std::time::Instant::now();
        assert_eq!(result["economic_result"]["execution"]["trade_count"], 2);
        // 2,500.25 + (61,441 - 60,001) × 0.003。
        assert_eq!(
            result["economic_result"]["final_account"]["cash"],
            "2504.57000000"
        );
        assert_eq!(
            result["close_curve"]["rows"].as_array().unwrap().len(),
            1443
        );
        calculation::validate_result(&request, &result).unwrap();
        timer.report(output_end, 1443, 2);
        eprintln!("simulated_result_bytes={} check=replay", bytes.len());
    }

    // 官方原件只作行情输入。下单、时钟和零手续费规则受控，预期由后续已闭合柱的最低价、最高价独立核算。
    #[test]
    fn official_csv_matches_unique_limit_fills_and_golden_cash() {
        let (request, result) = csv_golden(12);
        // 重复分段复算是确定性回归，独立于单次交易和黄金核对计时。
        assert_eq!(
            crate::worker::minute::calculation::compute_in_segments(&request, 5).unwrap(),
            result
        );
    }

    #[test]
    fn official_csv_day_reports_signal_and_quiet_throughput() {
        csv_golden(1440);
    }

    // 1、2、128、130 分别覆盖买单刚发出、等待成交、跨页持仓及卖单未成交。
    #[test]
    fn official_csv_keeps_cash_positions_orders_and_decisions_across_cuts() {
        use crate::worker::minute::{calculation, pages};
        use onlyalpha_domain::numeric::OnlyDecimal;
        let (request, result) = csv_golden(132);
        let control = onlyalpha_json::compact_bytes(&result);
        for width in [1, 2, 128, 130] {
            let split = calculation::compute_in_segments(&request, width).unwrap();
            assert!(
                onlyalpha_json::compact_matches(&split, &control),
                "cut {width}"
            );
        }
        let observations = result["causal_evidence"]["observations"]
            .as_array()
            .unwrap();
        let rows = pages::rows(observations, 132, None)
            .unwrap()
            .collect::<std::result::Result<Vec<_>, _>>()
            .unwrap();
        let decimal = |value: &Value| value.as_str().unwrap().parse::<OnlyDecimal>().unwrap();
        assert_eq!(rows.len(), 132);
        for (i, row) in rows.iter().enumerate() {
            let n = i + 1;
            assert_eq!(row["timestamp_ns"], START + n as i64 * MINUTE);
            assert_eq!(decimal(&row["close"]), decimal(&request["close"][i]));
            let expected_side = match n {
                1 => Some("BUY"),
                130 => Some("SELL"),
                _ => None,
            };
            assert_eq!(row["intent"]["side"].as_str(), expected_side);
            assert_eq!(row["intent"].is_null(), expected_side.is_none());
            let orders = row["open_orders"].as_array().unwrap();
            assert_eq!(orders.len(), usize::from(n == 2));
            if n == 2 {
                assert_eq!(orders[0]["side"], "BUY");
                assert_eq!(
                    decimal(&orders[0]["remaining_quantity"]),
                    "0.003".parse().unwrap()
                );
            }
            let account = &row["account"];
            let positions = account["positions"].as_array().unwrap();
            let holding = (3..=130).contains(&n);
            assert_eq!(positions.len(), usize::from(holding));
            if holding {
                assert_eq!(positions[0]["instrument"], "BTCUSDT.BINANCE");
                assert_eq!(decimal(&positions[0]["quantity"]), "0.003".parse().unwrap());
            }
            // 买单预留及实际扣款均为 59490.01 × 0.003，卖出后只保留价差。
            let cash = match n {
                1 => "2500.25",
                2..=130 => "2321.77997",
                _ => "2500.19",
            };
            assert_eq!(
                decimal(&account["cash_available"]),
                cash.parse().unwrap(),
                "bar {n}"
            );
        }
        assert_eq!(
            decimal(&rows[128]["account"]["total_equity"]),
            "2500.45124".parse().unwrap()
        );
        calculation::validate_result(&request, &result).unwrap();
    }

    // 受控的已冻结输入，使用真实装配及复核入口，不签发 Generation。
    fn submitted_window(request: &Value, dataset: &Value) -> Value {
        use crate::worker::minute::{calculation, pages};
        use onlyalpha_broker::digest;
        let bars = &request["bars"];
        let start = request["start_ns"].as_i64().unwrap();
        let end = request["end_ns"].as_i64().unwrap();
        let model = &request["model"];
        let definition = &request["definition"];
        let image = &request["artifact"];
        let pin = &request["bar_revision"];

        let n = dataset["bar_count"].as_u64().unwrap();
        let sample = calculation::model(
            MINUTE_SPOT_PROFILE,
            &Value::Null,
            START,
            START + 1440 * MINUTE,
        )
        .unwrap();
        let mut packed = pages::Builder::default();
        for row in bars.as_array().unwrap() {
            packed.push(row.clone());
        }
        let packed = packed.finish();
        let installation = json!({"basis":"RECORDED_MINUTE_SIMULATION_V1","market":"BINANCE_SPOT"});
        let rules =
            crate::runtime_generation::minute_rule_binding(&installation, model, start, end)
                .unwrap();
        let mut submitted = json!({
            "release":{"profile":MINUTE_SPOT_PROFILE,"market":"BINANCE_SPOT","simulation":{"strategy_entries":[SPOT_MINUTE_ENTRY,MOVING_AVERAGE_ENTRY,SPOT_BLEND_ENTRY,SPOT_THRESHOLD_ENTRY,SPOT_DUAL_ENTRY,SPOT_CONDITIONAL_ENTRY]},"model":sample,"model_sha256":digest(&sample),
                "market_rule":installation,"runtime_generation_fingerprint":request["generation"],"release_manifest_fingerprint":pin,"artifact_sha256":image},
            "start_ns":start,"end_ns":end,"source":request["source"],"strategy_revision":pin,"definition":definition,
            "runtime_work_id":request["run_id"],"generation":request["generation"],"factors":request["factors"],
            "minute":{"dataset":dataset,"references":{},"data_version":request["data_version"],"model":model},
            "validation":{"bar_count":n,"start_ns":start,"end_ns":end,"rule_binding":rules,"model_sha256":digest(model),
                "bars_sha256":digest(bars),"status":"PASSED","instrument":dataset["selection"]["instrument_id"],"release_manifest_fingerprint":pin}
        });
        submitted["bars"] = packed;

        submitted
    }

    fn mean_window(count: i64, buy: &str, sell: &str) -> (Value, Value) {
        let csv =
            include_str!("../../../test-data/crypto-backtest/binance-2026-12-01/spot/original.csv");
        assert_eq!(
            sha256_hex(csv.as_bytes()),
            "e47a94c6c03fa18563145b3e975fc9f75314e3ca6e00a74ada1baf7dc0cd916c"
        );
        mean_sample(count, buy, sell, SpotSample::Csv(csv))
    }

    fn mean_sample(count: i64, buy: &str, sell: &str, sample: SpotSample<'_>) -> (Value, Value) {
        use crate::worker::minute::calculation;
        let (mut request, dataset) = window_request(count, sample);
        let original = StrategyDefinition::from_record(&request["definition"]).unwrap();
        let image = executable_fingerprint().unwrap();
        let artifact = registry_for_executable(image)
            .unwrap()
            .artifact_manifest(MOVING_AVERAGE_ENTRY)
            .unwrap();
        // 相同的已发布因子可以分别按 fast、slow 两份参数认证，修订相同，绑定表达式不同。
        let raw = include_str!("../../../examples/tb-lib/indicator/sma.json");
        let published = crate::factor_confirmation::PublishedFactor::test_publication("sma", raw);
        let mut factors = json!({});
        let mut bindings = BTreeMap::new();
        for (name, period) in [("fast", 5), ("slow", 20)] {
            let parameters = json!({"period":period});
            let plan = PreparedBuild::new(
                image,
                &published,
                raw,
                &parse_parameters(&parameters).unwrap(),
            )
            .unwrap();
            plan.certify().unwrap();
            let record = factor_record(name, &published, &plan, &parameters, true).unwrap();
            assert!(
                factor_record(name, &published, &plan, &json!({"period":period+1}), true).is_err()
            );
            let ready = plan.binding().clone();
            let binding = FactorBinding {
                revision: ready.revision_fingerprint().into(),
                expression_sha256: ready.expression_sha256().into(),
            };
            let verified = VerifiedFactor {
                record,
                ready,
                plan,
            };
            let publication = json!({"factor_id":published.factor_id(),"parameters":parameters,
                "confirmation_command_id":published.confirmation_command_id().as_str(),
                "publication_command_id":published.publication_command_id().as_str()});
            let proof = verified
                .evidence(MOVING_AVERAGE_ENTRY, &publication)
                .unwrap();
            assert_eq!(proof["nodes"][1]["window"], period);
            assert_eq!(
                proof["bound_program"]["canonical"],
                verified.record["expression"]
            );
            factors[name] = verified.record;
            bindings.insert(name.into(), binding);
        }
        let params = [
            ("target_quantity", "0.003"),
            ("buy_limit", buy),
            ("sell_limit", sell),
        ]
        .into_iter()
        .map(|(name, value)| {
            (
                name.into(),
                StrategyParameter::Decimal(value.parse().unwrap()),
            )
        })
        .collect();
        let definition = StrategyDefinition::new(
            StrategySchedule::InstrumentBarClose,
            sha256_hex(&artifact),
            bindings,
            params,
            original.input().clone(),
        )
        .unwrap();
        request["definition"] = definition.to_record();
        request["factors"] = factors;
        request["model"] = calculation::run_model(
            MINUTE_SPOT_PROFILE,
            &dataset["source_rules"],
            &request["definition"],
            Some(&json!("2500.25")),
            request["start_ns"].as_i64().unwrap(),
            request["end_ns"].as_i64().unwrap(),
        )
        .unwrap();
        (request, dataset)
    }

    // 官方 CSV 配合受控分钟时钟、零手续费和固定限价。前五轮后剩余
    // 2500.25 - (59900 - 59000) × 0.003 × 5。第六次买入扣 179.70，按末收盘价估值。
    fn assert_sixth_mean_buy(count: usize, submitted: Value, result: Value) {
        use crate::worker::minute::{calculation, retained};
        let (trades, cash, btc, equity) = match count {
            119 => ("10", "2486.75000000", "0.00000000", "2486.75000000"),
            120 => ("11", "2307.05000000", "0.00300000", "2485.24238000"),
            132 => ("11", "2307.05000000", "0.00300000", "2485.97213000"),
            _ => unreachable!(),
        };
        let account = &result["economic_result"]["final_account"];
        assert_eq!(account["reserved"], "0.00000000");
        assert_eq!(account["trade_available"], cash);
        assert_eq!(account["asset_balances"]["BTC"]["available"], btc);

        let (metadata, prepared) = retained(&submitted).unwrap();
        calculation::validate_verified(metadata.clone(), &result, prepared, |events| {
            let buy = events.iter().rfind(|e| e["op"] == "ADMIT").unwrap();
            assert_eq!(buy["time"], START + 119 * MINUTE);
            assert_eq!(buy["payload"]["request"]["side"], "BUY");
            let mut reports = events.iter().filter(|e| {
                (e["op"] == "FILL" || e["op"] == "TERMINAL")
                    && e["payload"]["order"] == buy["payload"]["order"]
            });
            let report = reports.next().unwrap();
            assert!(reports.next().is_none());
            if count == 119 {
                assert_eq!(report["op"], "TERMINAL");
                assert_eq!(report["payload"]["outcome"], "EXPIRED");
                assert_eq!(report["time"], START + 119 * MINUTE + 1);
            } else {
                assert_eq!(report["op"], "FILL");
                assert_eq!(report["time"], START + 120 * MINUTE);
                let fill = &report["broker_record"]["payload"]["fill"];
                assert_eq!(fill["ts_event"]["unix_nanos"], START + 120 * MINUTE);
                assert_eq!(fill["price"]["value"], "59900.00");
                assert_eq!(fill["quantity"]["value"], "0.00300");
            }
        })
        .unwrap();
        let stats = crate::publication::minute_roundtrip(submitted, &metadata, result);
        assert_eq!(stats["trade_count"], trades);
        assert_eq!(stats["closed_cycles"], "5");
        assert_eq!(stats["final_cash"], cash);
        assert_eq!(stats["final_equity"], equity);
    }

    #[test]
    fn minute_mean_trades_on_frozen_factors_across_cuts() {
        use crate::worker::minute::{calculation, pages};
        let (request, dataset) = mean_window(132, "59900", "59000");
        let image = executable_fingerprint().unwrap();
        let replay = fixture_window(
            "BTCUSDT.BINANCE",
            START,
            132,
            SpotSample::Csv(include_str!(
                "../../../test-data/crypto-backtest/binance-2026-12-01/spot/original.csv"
            )),
        );
        let calendar = calendar(MINUTE_SPOT_PROFILE).unwrap();
        let load = |factors: &Value| {
            minute_callback(
                MOVING_AVERAGE_ENTRY,
                image,
                &request["definition"],
                factors,
                &replay,
                &calendar,
            )
        };
        let (strategy, factors) = load(&request["factors"]).unwrap();
        let validation = validate_minute(
            &replay,
            &strategy,
            &factors,
            &"2500.25".parse().unwrap(),
            &request["model"],
        )
        .unwrap();
        assert_eq!(validation["minimum_observations"], json!([5, 20]));
        assert_eq!(validation["complete_rows"], 113);
        for (key, value) in [
            ("expression", "Mean($close, 4)".to_owned()),
            ("revision", sha256_hex(b"different")),
        ] {
            let mut other = request["factors"].clone();
            other["fast"][key] = json!(value);
            assert!(load(&other).is_err());
        }
        let mut mismatched = request["factors"].clone();
        mismatched["fast"]["asset"]["parameters"]["period"] = json!(6);
        assert!(load(&mismatched).is_err());
        mismatched["fast"]["expression"] = json!("exact_rolling_mean($close, 6)");
        assert!(load(&mismatched).is_err());
        let result = calculation::compute(&request).unwrap();
        let control = onlyalpha_json::compact_bytes(&result);
        for width in [1, 19, 20, 47, 119, 127, 128, 129] {
            let split = calculation::compute_in_segments(&request, width).unwrap();
            assert!(
                onlyalpha_json::compact_matches(&split, &control),
                "cut {width}"
            );
        }
        let rows = pages::rows(
            result["causal_evidence"]["observations"]
                .as_array()
                .unwrap(),
            132,
            None,
        )
        .unwrap()
        .collect::<std::result::Result<Vec<_>, _>>()
        .unwrap();
        // 独立按原始 CSV 收盘价的整数分求和比较 MA5、MA20。限价覆盖下一根行情。
        let signals = rows
            .iter()
            .enumerate()
            .filter_map(|(i, r)| r["intent"]["side"].as_str().map(|side| (i + 1, side)))
            .collect::<Vec<_>>();
        assert_eq!(
            signals,
            [
                (20, "BUY"),
                (21, "SELL"),
                (35, "BUY"),
                (47, "SELL"),
                (55, "BUY"),
                (63, "SELL"),
                (72, "BUY"),
                (80, "SELL"),
                (95, "BUY"),
                (109, "SELL"),
                (119, "BUY")
            ]
        );
        assert!(
            rows[..19]
                .iter()
                .all(|r| r["factors"]["slow"].is_null()
                    && r["decision"]["target_quantity"].is_null())
        );
        assert_eq!(
            rows[19]["factors"],
            json!({"fast":"59492.03","slow":"59483.3035"})
        );
        assert_eq!(
            rows[118]["factors"],
            json!({"fast":"59418.876","slow":"59410.213"})
        );
        assert_eq!(rows[119]["close"], "59397.46");
        assert_eq!(rows[131]["close"], "59640.71");
        assert_eq!(
            rows[128]["factors"],
            json!({"fast":"59591.726","slow":"59438.4255"})
        );
        assert_eq!(
            rows[128]["account"]["positions"].as_array().unwrap().len(),
            1
        );
        assert_eq!(result["economic_result"]["execution"]["trade_count"], 11);
        // 2500.25 - (59900 - 59000) × 0.003 × 5 - 59900 × 0.003。
        assert_eq!(
            result["economic_result"]["final_account"]["cash"],
            "2307.05000000"
        );
        calculation::validate_result(&request, &result).unwrap();
        // 每个窗口独立验证输入和决策身份（现货 intent.reason 也绑定决策身份）。
        // 窗口改变时只比较终结处理前的可见事实。
        for count in [119, 120] {
            let (short, data) = mean_window(count, "59900", "59000");
            let prefix = calculation::compute(&short).unwrap();
            let observations = prefix["causal_evidence"]["observations"]
                .as_array()
                .unwrap();
            for (i, row) in pages::rows(observations, count as usize, None)
                .unwrap()
                .enumerate()
            {
                let row = row.unwrap();
                for path in [
                    "/timestamp_ns",
                    "/close",
                    "/factors",
                    "/account",
                    "/open_orders",
                    "/intent/instrument",
                    "/intent/type",
                    "/intent/side",
                    "/intent/quantity",
                    "/intent/price",
                    "/intent/time_in_force",
                    "/decision/reason",
                    "/decision/target_quantity",
                    "/decision/blocked",
                ] {
                    assert_eq!(
                        row.pointer(path),
                        rows[i].pointer(path),
                        "第 {} 根 {path}",
                        i + 1
                    );
                }
            }
            assert_sixth_mean_buy(count as usize, submitted_window(&short, &data), prefix);
        }
        let mut altered = result.clone();
        let mut repacked = pages::Builder::default();
        for (i, mut row) in rows.into_iter().enumerate() {
            if i == 19 {
                row["factors"]["fast"] = json!("59000");
            }
            repacked.push(row);
        }
        altered["causal_evidence"]["observations"] = repacked.finish();
        assert!(calculation::validate_result(&request, &altered).is_err());
        let mut submitted = submitted_window(&request, &dataset);
        assert_sixth_mean_buy(132, submitted.clone(), result);
        submitted["release"]["simulation"]["strategy_entries"] = json!([SPOT_MINUTE_ENTRY]);
        assert!(crate::worker::minute::retained(&submitted).is_err());
    }

    #[test]
    fn minute_mean_five_days_sells_after_fourth_midnight() {
        use crate::worker::minute::{calculation, pages, retained};
        // 模拟 UTC 时钟和零费用限价。第 20 根涨至 60020，第 5760 根回落至 60000。
        // 第四个日段和第 45 页同时结束，卖单只能在第五天第一根柱成交。
        let (request, dataset) = mean_sample(7200, "60020", "60000", SpotSample::FourthMidnight);
        let result = calculation::compute(&request).unwrap();
        let rows = result["causal_evidence"]["observations"]
            .as_array()
            .unwrap();
        for (i, row) in pages::rows(rows, 7200, None).unwrap().enumerate() {
            let row = row.unwrap();
            let n = i + 1;
            assert_eq!(row["factors"]["slow"].is_null(), n < 20);
            assert_eq!(row["factors"]["fast"].is_null(), n < 5);
            match n {
                20 => assert_eq!(row["intent"]["side"], "BUY"),
                5760 => {
                    assert_eq!(row["factors"], json!({"fast":"60016","slow":"60019"}));
                    assert_eq!(row["account"]["positions"][0]["quantity"], "0.003");
                    assert_eq!(row["intent"]["side"], "SELL");
                }
                5761 => {
                    assert_eq!(row["factors"], json!({"fast":"60012","slow":"60018"}));
                    assert_eq!(row["account"]["positions"], json!([]));
                    assert_eq!(row["open_orders"], json!([]));
                }
                _ => assert!(row["intent"].is_null()),
            }
        }
        let submitted = submitted_window(&request, &dataset);
        let (metadata, replay) = retained(&submitted).unwrap();
        calculation::validate_verified(metadata, &result, replay, |events| {
            let mut fills = events.iter().filter(|e| e["op"] == "FILL");
            for (n, price) in [(21, "60020.00"), (5761, "60000.00")] {
                let event = fills.next().unwrap();
                assert_eq!(event["time"], START + n * MINUTE);
                assert_eq!(
                    event["broker_record"]["payload"]["fill"]["price"]["value"],
                    price
                );
            }
            assert!(fills.next().is_none());
            assert!(events.iter().all(|e| e["op"] != "TERMINAL"));
        })
        .unwrap();
        // 2500.25 + (60000 − 60020) × 0.003，余仓和预留均已清空。
        let account = &result["economic_result"]["final_account"];
        assert_eq!(account["cash"], "2500.19000000");
        assert_eq!(account["reserved"], "0.00000000");
        assert_eq!(account["asset_balances"]["BTC"]["available"], "0.00000000");
    }

    // 研究对照使用同一批官方成交柱，按 0.003 BTC 的冻结双均线策略实际计算并复核。
    pub(crate) fn official_signals() -> Vec<Value> {
        use crate::worker::minute::{calculation, retained};
        let (request, dataset) = mean_sample(4320, "59900", "59000", SpotSample::OfficialThreeDays);
        let result = calculation::compute(&request).unwrap();
        let submitted = submitted_window(&request, &dataset);
        let (metadata, replay) = retained(&submitted).unwrap();
        calculation::validate_verified(metadata, &result, replay, |_| ()).unwrap();
        let (signals, _, _) = crate::publication::check_signal_page(&result, &submitted, false, 3);
        signals
    }

    #[test]
    fn official_three_day_spot_reports_compare_frozen_quantities() {
        use crate::{
            admission::strategy_view,
            worker::minute::{calculation, retained},
        };
        use onlyalpha_domain::execution_history::{economic_page_rows, record_digest};

        // 三日官方归档共用同一份行情和 SMA5/20。模拟作者、安装目录、分钟时钟和零手续费。
        let (mut request, dataset) =
            mean_sample(4320, "59900", "59000", SpotSample::OfficialThreeDays);
        let (subject, fixture, publications) = strategy_view::tests::strategy_fixture();
        let mut parent = Value::Null;
        let mut previous_draft = Value::Null;
        let mut execute = |run: &str, save: &str, quantity: &str| {
            request["run_id"] = json!(run);
            request["definition"]["params"]["target_quantity"]["decimal"] = json!(quantity);
            let input = json!({"strategy_id":"private.strategy.three_days","command_id":save,
                "expected_revision_fingerprint":parent,"expected_draft_fingerprint":previous_draft,
                "callback":{"schema_version":2,"interface_version":CALLBACK_WIT_VERSION,
                    "entry_point":MOVING_AVERAGE_ENTRY,"executable_sha256":request["artifact"],
                    "catalog_generation_fingerprint":sha256_hex(b"controlled-catalog"),
                    "definition":request["definition"],
                    "factor_publications":fixture["callback"]["factor_publications"]}});
            validate_request(SAVE, &input).unwrap();
            let saved = draft(&subject, &input);
            let draft_id = canonical(&saved).unwrap().1;
            let frozen = revision(&saved, &draft_id);
            let view = strategy_view::resolve(&subject, &frozen, publications.clone()).unwrap();
            let definition = callback_definition(&frozen["callback"]).unwrap();
            previous_draft = json!(draft_id);
            parent = json!(canonical(&frozen).unwrap().1);
            request["model"] = calculation::run_model(
                MINUTE_SPOT_PROFILE,
                &dataset["source_rules"],
                &request["definition"],
                Some(&json!("2500.25")),
                request["start_ns"].as_i64().unwrap(),
                request["end_ns"].as_i64().unwrap(),
            )
            .unwrap();
            let result = calculation::compute(&request).unwrap();
            assert_eq!(
                result["causal_evidence"]["definition"],
                definition.to_record()
            );
            let facts = &result["execution_facts"];
            let count = facts["spot_checkpoint"]["body"]["applied"]["count"]
                .as_u64()
                .unwrap();
            let mut fills = 0usize;
            for row in economic_page_rows(&facts["inputs"], count as usize).unwrap() {
                let event = row.unwrap();
                if event["op"] == "FILL" {
                    let fill = &event["broker_record"]["payload"]["fill"];
                    assert_eq!(fill["quantity"]["value"], format!("{quantity}00"));
                    assert_eq!(fill["price"]["value"], ["59900.00", "59000.00"][fills % 2]);
                    fills += 1;
                }
            }
            assert_eq!(fills, 15);
            let pin = record_digest(&result["economic_result"]);

            let mut submitted = submitted_window(&request, &dataset);
            submitted["strategy_revision"] = parent.clone();
            let (risk, trace) =
                crate::publication::check_minute_report(&result, &submitted, false, 3, quantity);
            let (metadata, _) = retained(&submitted).unwrap();
            let manifest = submitted["release"]["release_manifest_fingerprint"].clone();
            let dataset_id = record_digest(&submitted["minute"]["dataset"]);
            let mut stats = crate::publication::minute_roundtrip(submitted, &metadata, result);
            assert_eq!(stats["bar_count"], "4320");
            assert_eq!(stats["trade_count"], "15");
            assert_eq!(stats["closed_cycles"], "7");
            assert_eq!(stats["fees"]["USDT"], "0.00000000");
            stats["run_id"] = metadata["run_id"].clone();
            stats["publication_fingerprint"] = json!(pin);
            stats["strategy_revision_fingerprint"] = parent.clone();
            stats["release_manifest_fingerprint"] = manifest;
            stats["market_data_revision_fingerprint"] = metadata["bar_revision"].clone();
            stats["instrument_id"] = dataset["selection"]["instrument_id"].clone();
            for key in ["start_ns", "end_ns"] {
                stats[key] = json!(metadata[key].as_i64().unwrap().to_string());
            }
            let origin =
                json!({"strategy_id":frozen["strategy_id"],"strategy_revision_fingerprint":parent});
            let spec = json!({"profile":MINUTE_SPOT_PROFILE,"strategy_revision":parent,
                "strategy_fingerprint":definition.fingerprint(),"runtime_generation_fingerprint":metadata["generation"]});
            let mut detail = view.backtest_detail(&origin, &spec).unwrap();
            detail["statistics"] = stats;
            (detail, dataset_id, risk, trace)
        };
        let left = execute(
            "f68216f3-2ef6-4dfd-b6ec-a2c29c82dc68",
            "9a8a8431-4c6c-4d48-9d51-e881a58ec448",
            "0.003",
        );
        let right = execute(
            "acf6781d-409a-47ea-85cb-465adfb378e2",
            "016ac604-b7e6-4d1f-95dc-f8d01f1b41b2",
            "0.004",
        );
        // 七轮价差各亏 900 × 数量，末笔 59900 买入后按 43078.71 估值。
        assert_eq!(left.0["statistics"]["final_cash"], "2301.65000000");
        assert_eq!(left.0["statistics"]["final_equity"], "2430.88613000");
        assert_eq!(right.0["statistics"]["final_cash"], "2235.45000000");
        assert_eq!(right.0["statistics"]["final_equity"], "2407.76484000");
        crate::admission::check_strategy_comparison(left, right);
    }

    #[test]
    fn official_spot_five_days_keeps_unfilled_sell_across_fourth_midnight() {
        use crate::worker::minute::{calculation, pages, retained};
        use onlyalpha_domain::execution_history::economic_page_rows;

        // 币安官方五个 UTC 日，模拟分钟时钟、零手续费和固定限价。计时止于当场独立复演。
        let mut timer = calculation::Timing::start();
        let (request, dataset) = mean_sample(7200, "59900", "59000", SpotSample::OfficialFiveDays);
        timer.request_ready();
        let result = calculation::compute_timed(&request, &mut timer).unwrap();
        let bytes = onlyalpha_json::compact_bytes(&result);
        let output_end = std::time::Instant::now();
        calculation::validate_result(&request, &result).unwrap();
        timer.report_history(output_end, 7200, 131);
        use std::io::Write;
        writeln!(
            std::io::stderr().lock(),
            "spot_result_bytes={}",
            bytes.len()
        )
        .unwrap();
        drop(bytes);

        // 原始 CSV 按整数分比较 MA5 与 MA20。第 3195 根挂卖后，后续最高仅 58632.68。
        let rows = result["causal_evidence"]["observations"]
            .as_array()
            .unwrap();
        let mut sell = Value::Null;
        for (i, row) in pages::rows(rows, 7200, None).unwrap().enumerate() {
            let row = row.unwrap();
            let n = i + 1;
            match n {
                3190 => assert_eq!(row["intent"]["side"], "BUY"),
                3191 => assert_eq!(row["account"]["positions"][0]["quantity"], "0.003"),
                3195 => {
                    assert_eq!(row["intent"]["side"], "SELL");
                    sell = row["intent"]["reason"].clone();
                }
                3263 => assert_eq!(row["decision"]["blocked"], "CALLBACK_OPEN_ORDER_CONFLICT"),
                5760 => assert_eq!(
                    row["factors"],
                    json!({"fast":"45329.324","slow":"45471.6005"})
                ),
                5761 => assert_eq!(
                    row["factors"],
                    json!({"fast":"45445.108","slow":"45480.067"})
                ),
                7200 => assert_eq!(row["close"], "43078.71"),
                _ => {}
            }
            if n > 3195 {
                assert!(row["intent"].is_null());
                let orders = row["open_orders"].as_array().unwrap();
                assert_eq!(orders.len(), 1);
                assert_eq!(orders[0]["request_id"], sell);
                assert_eq!(orders[0]["side"], "SELL");
                assert_eq!(row["account"]["positions"][0]["quantity"], "0.003");
            }
        }
        let facts = &result["execution_facts"];
        let count = facts["spot_checkpoint"]["body"]["applied"]["count"]
            .as_u64()
            .unwrap();
        let mut fills = Vec::new();
        let mut pending = Value::Null;
        let mut expiry = None;
        for event in economic_page_rows(&facts["inputs"], count as usize).unwrap() {
            let event = event.unwrap();
            match event["op"].as_str().unwrap() {
                "FILL" => fills.push(event["time"].as_i64().unwrap()),
                "ADMIT" if event["time"] == START + 3195 * MINUTE => {
                    assert_eq!(event["payload"]["request"]["request_id"]["value"], sell);
                    pending = event["payload"]["order"].clone();
                }
                "TERMINAL" => assert!(expiry.replace(event).is_none()),
                _ => {}
            }
        }
        for (day, expected) in [21, 115, 131, 131, 131].into_iter().enumerate() {
            let end = START + (day as i64 + 1) * 1440 * MINUTE;
            assert_eq!(fills.partition_point(|&at| at <= end), expected);
        }
        assert_eq!(fills.last(), Some(&(START + 3191 * MINUTE)));
        let expiry = expiry.unwrap();
        assert_eq!(expiry["payload"]["order"], pending);
        assert_eq!(expiry["payload"]["outcome"], "EXPIRED");
        assert_eq!(expiry["time"], START + 7200 * MINUTE + 1);
        let btc = &result["economic_result"]["final_account"]["asset_balances"]["BTC"];
        assert_eq!(btc["frozen"], "0.00000000");
        assert_eq!(btc["available"], "0.00300000");

        // 2500.25 − 65 × 900 × 0.003 − 59900 × 0.003，持仓按 43078.71 估值。
        let submitted = submitted_window(&request, &dataset);
        drop(request);
        let (metadata, _) = retained(&submitted).unwrap();
        let stats = crate::publication::minute_roundtrip(submitted, &metadata, result);
        assert_eq!(stats["bar_count"], "7200");
        assert_eq!(stats["trade_count"], "131");
        assert_eq!(stats["closed_cycles"], "65");
        assert_eq!(stats["final_cash"], "2145.05000000");
        assert_eq!(stats["final_equity"], "2274.28613000");
    }

    #[test]
    fn minute_capacity_mean_full_day_keeps_every_order_across_cuts() {
        use crate::worker::minute::calculation;
        // 黄金 CSV 全日最低 59266.66、最高 61500，买卖限价覆盖所有次柱。
        // 快慢线交替产生 55 次买入、54 次卖出，末轮保留 0.003 BTC。
        let (request, dataset) = mean_window(1440, "62000", "59000");
        let result = calculation::compute_in_segments(&request, 128).unwrap();
        assert_eq!(result["economic_result"]["execution"]["trade_count"], 109);
        assert_eq!(
            result["economic_result"]["final_account"]["cash"],
            "1828.25000000"
        );
        let submitted = submitted_window(&request, &dataset);
        let (metadata, _) = crate::worker::minute::retained(&submitted).unwrap();
        let stats = crate::publication::minute_roundtrip(submitted, &metadata, result);
        assert_eq!(stats["closed_cycles"], "54");
    }

    #[test]
    fn reduced_fixed_spot_position_can_be_blocked_at_a_lower_sell_limit() {
        use crate::worker::minute::{calculation, pages};
        // 受控限价和时钟。首轮清仓后下轮从 0.003 缩到 0.00010，
        // 按买价名义额 5.99 可建仓，按卖价仅 4.90，须保留原持仓并记录拒绝。
        let (mut request, dataset) = mean_window(132, "59900", "49000");
        request["definition"]["params"]["signal_size_bps"] = json!({"integer":350});
        request["model"] = calculation::run_model(
            MINUTE_SPOT_PROFILE,
            &dataset["source_rules"],
            &request["definition"],
            Some(&json!("2500.25")),
            request["start_ns"].as_i64().unwrap(),
            request["end_ns"].as_i64().unwrap(),
        )
        .unwrap();
        let result = calculation::compute_in_segments(&request, 20).unwrap();
        calculation::validate_result(&request, &result).unwrap();
        let rows = pages::rows(
            result["causal_evidence"]["observations"]
                .as_array()
                .unwrap(),
            132,
            None,
        )
        .unwrap()
        .collect::<std::result::Result<Vec<_>, _>>()
        .unwrap();
        assert!(rows.iter().any(|r| {
            r["decision"]["blocked"] == "SPOT_LIMIT_RULES"
                && r["decision"]["target_quantity"] == "0"
                && r["intent"].is_null()
                && r["account"]["positions"][0]["quantity"]
                    .as_str()
                    .unwrap()
                    .parse::<onlyalpha_domain::numeric::OnlyDecimal>()
                    .unwrap()
                    == "0.0001".parse().unwrap()
        }));
        assert_eq!(result["economic_result"]["execution"]["trade_count"], 3);
    }

    #[test]
    fn dynamic_spot_mean_holds_pending_size_and_replays_non_fills() {
        use crate::worker::minute::{calculation, pages};
        let (original, dataset) = mean_window(132, "60000", "59000");
        for name in ["buy_limit", "sell_limit"] {
            let mut invalid = original["definition"].clone();
            invalid["params"]["target_quantity"] = json!({"notional":"200"});
            invalid["params"][name] = json!({"decimal":"100001"});
            assert_eq!(
                calculation::run_model(
                    MINUTE_SPOT_PROFILE,
                    &dataset["source_rules"],
                    &invalid,
                    Some(&json!("2500.25")),
                    original["start_ns"].as_i64().unwrap(),
                    original["end_ns"].as_i64().unwrap()
                )
                .unwrap_err(),
                "MINUTE_LIMIT"
            );
        }
        for (amount, expected) in [
            ("200", "买单在途"),
            ("1", "SPOT_LIMIT_RULES"),
            ("0.1", "size-below-step"),
            ("9999999999999999999999999999", "size-out-of-range"),
            ("6000", "EXECUTION_RISK_DENIED"),
        ] {
            let mut request = original.clone();
            let params = request["definition"]["params"].as_object_mut().unwrap();
            params.insert("target_quantity".into(), json!({"notional":amount}));
            if amount == "200" {
                params.remove("buy_limit");
                params.remove("sell_limit");
                params.insert("buy_offset_bps".into(), json!({"integer":-5000}));
                params.insert("sell_offset_bps".into(), json!({"integer":0}));
            }
            request["model"] = calculation::run_model(
                MINUTE_SPOT_PROFILE,
                &dataset["source_rules"],
                &request["definition"],
                Some(&json!("2500.25")),
                request["start_ns"].as_i64().unwrap(),
                request["end_ns"].as_i64().unwrap(),
            )
            .unwrap();
            let result = calculation::compute_in_segments(&request, 20).unwrap();
            calculation::validate_result(&request, &result).unwrap();
            let rows = pages::rows(
                result["causal_evidence"]["observations"]
                    .as_array()
                    .unwrap(),
                132,
                None,
            )
            .unwrap()
            .collect::<std::result::Result<Vec<_>, _>>()
            .unwrap();
            let initial = &rows[19];
            match amount {
                "200" => {
                    assert_eq!(initial["intent"]["side"], "BUY");
                    assert!(rows[20..].iter().all(|r| r["intent"].is_null()
                        && r["open_orders"].as_array().unwrap().len() == 1));
                    assert!(
                        rows[20..].iter().any(|r| r["close"] != initial["close"]
                            && r["decision"]["reason"] == expected)
                    );
                    assert_eq!(
                        rows[20]["decision"]["blocked"],
                        "CALLBACK_OPEN_ORDER_CONFLICT"
                    );
                }
                "0.1" | "9999999999999999999999999999" => {
                    assert_eq!(initial["decision"]["reason"], expected);
                    assert!(initial["intent"].is_null());
                }
                _ => assert_eq!(initial["decision"]["blocked"], expected),
            }
            assert_eq!(result["economic_result"]["execution"]["trade_count"], 0);
        }
    }

    #[test]
    fn fixed_r_spot_mean_replays_pending_buy_without_another_target() {
        check_pending_mean([("stop_loss_bps", 200), ("take_profit_r_milli", 3000)]);
    }

    #[test]
    fn daily_exit_spot_mean_replays_pending_buy_without_another_target() {
        check_pending_mean([("max_daily_loss_bps", 300), ("exit_on_daily_loss", 1)]);
        check_pending_mean([
            ("max_daily_drawdown_bps", 300),
            ("exit_on_daily_drawdown", 1),
        ]);
    }

    #[test]
    fn daily_reduction_spot_mean_keeps_the_pending_buy_and_visible_quantity() {
        check_pending_mean([
            ("daily_loss_reduce_bps", 100),
            ("daily_loss_reduce_close_bps", 3000),
        ]);
        check_pending_mean([
            ("daily_drawdown_reduce_bps", 100),
            ("daily_drawdown_reduce_close_bps", 3000),
        ]);
    }

    #[test]
    fn daily_size_spot_mean_never_replaces_a_pending_buy() {
        check_pending_mean([
            ("daily_loss_trigger_bps", 100),
            ("daily_loss_size_bps", 5000),
        ]);
        check_pending_mean([
            ("daily_drawdown_trigger_bps", 100),
            ("daily_drawdown_size_bps", 5000),
        ]);
    }

    fn check_pending_mean(limits: [(&str, i64); 2]) {
        let expected =
            if limits[0].0.ends_with("_reduce_bps") || limits[0].0.ends_with("_trigger_bps") {
                "买单在途"
            } else {
                "risk-no-increase"
            };
        use crate::worker::minute::{calculation, pages};
        // 固定数量且不分档，第一笔买单跨段未成交。再次看多不能增加原委托。
        let (mut request, dataset) = mean_window(132, "58000", "59000");
        let params = &mut request["definition"]["params"];
        for (key, value) in limits {
            params[key] = json!({"integer":value});
        }
        request["model"] = calculation::run_model(
            MINUTE_SPOT_PROFILE,
            &dataset["source_rules"],
            &request["definition"],
            Some(&json!("2500.25")),
            request["start_ns"].as_i64().unwrap(),
            request["end_ns"].as_i64().unwrap(),
        )
        .unwrap();
        let result = calculation::compute_in_segments(&request, 20).unwrap();
        let rows = pages::rows(
            result["causal_evidence"]["observations"]
                .as_array()
                .unwrap(),
            132,
            None,
        )
        .unwrap()
        .collect::<std::result::Result<Vec<_>, _>>()
        .unwrap();
        assert_eq!(rows[19]["intent"]["side"], "BUY");
        assert!(rows[20..].iter().all(
            |row| row["intent"].is_null() && row["open_orders"].as_array().unwrap().len() == 1
        ));
        assert!(
            rows[20..]
                .iter()
                .any(|row| row["decision"]["reason"] == expected
                    && row["decision"]["target_quantity"].is_null())
        );
        assert_eq!(result["economic_result"]["execution"]["trade_count"], 0);
        calculation::validate_result(&request, &result).unwrap();
    }

    #[test]
    fn minute_mean_pending_reversal_does_not_duplicate_or_replace_an_order() {
        use crate::worker::minute::{calculation, pages};
        // 最低价始终高于买入限价，首笔一直挂单。反向目标被在途单拦截。
        let (request, _) = mean_window(132, "58000", "59000");
        let result = calculation::compute_in_segments(&request, 20).unwrap();
        calculation::validate_result(&request, &result).unwrap();
        let rows = pages::rows(
            result["causal_evidence"]["observations"]
                .as_array()
                .unwrap(),
            132,
            None,
        )
        .unwrap()
        .collect::<std::result::Result<Vec<_>, _>>()
        .unwrap();
        assert_eq!(rows[19]["intent"]["side"], "BUY");
        assert_eq!(
            rows[20]["decision"]["blocked"],
            "CALLBACK_OPEN_ORDER_CONFLICT"
        );
        assert!(
            rows[20..]
                .iter()
                .all(|r| r["intent"].is_null() && r["open_orders"].as_array().unwrap().len() == 1)
        );
        assert_eq!(result["economic_result"]["execution"]["trade_count"], 0);
        assert_eq!(
            result["economic_result"]["final_account"]["cash"],
            "2500.25000000"
        );
        let facts = &result["execution_facts"];
        let count = facts["spot_checkpoint"]["body"]["applied"]["count"]
            .as_u64()
            .unwrap() as usize;
        let events =
            onlyalpha_domain::execution_history::economic_page_rows(&facts["inputs"], count)
                .unwrap()
                .collect::<std::result::Result<Vec<_>, _>>()
                .unwrap();
        let terminal = events
            .iter()
            .filter(|r| r["op"] == "TERMINAL")
            .collect::<Vec<_>>();
        assert_eq!(terminal.len(), 1);
        assert_eq!(terminal[0]["payload"]["outcome"], "EXPIRED");
        assert_eq!(terminal[0]["time"], START + 132 * MINUTE + 1);
    }

    #[test]
    fn minute_mean_final_bar_never_borrows_future_prices_or_liquidates_holdings() {
        use crate::worker::minute::calculation;
        // 第 20 根才具备两条均线，当根不得成交。第 21 根成交后卖单到期，继续持有。
        for (count, trades, cash) in [(20, 0, "2500.25000000"), (21, 1, "2320.55000000")] {
            let (request, _) = mean_window(count, "59900", "61000");
            let result = calculation::compute_in_segments(&request, 20).unwrap();
            assert_eq!(
                result["economic_result"]["execution"]["trade_count"],
                trades
            );
            assert_eq!(result["economic_result"]["final_account"]["cash"], cash);
            let facts = &result["execution_facts"];
            let n = facts["spot_checkpoint"]["body"]["applied"]["count"]
                .as_u64()
                .unwrap() as usize;
            let events =
                onlyalpha_domain::execution_history::economic_page_rows(&facts["inputs"], n)
                    .unwrap()
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .unwrap();
            let last = events.iter().rev().find(|e| e["op"] == "TERMINAL").unwrap();
            assert_eq!(last["time"], START + count * MINUTE + 1);
            assert_eq!(last["payload"]["outcome"], "EXPIRED");
            calculation::validate_result(&request, &result).unwrap();
        }
        let (short, _) = mean_window(19, "59900", "59000");
        assert!(calculation::compute(&short).is_err());
    }

    const CSV: &str =
        include_str!("../../../test-data/crypto-backtest/binance-2026-12-01/spot/original.csv");

    #[test]
    fn daily_exit_can_replace_an_expired_sell_at_the_last_spot_close() {
        use crate::worker::minute::{calculation, pages};
        // 官方前四根成交柱。第二根触线，原卖单未成交，第三根撤单，末根只按实仓补单。
        for (limit, switch, reason) in [
            (
                "max_daily_loss_bps",
                "exit_on_daily_loss",
                "daily-loss-exit",
            ),
            (
                "max_daily_drawdown_bps",
                "exit_on_daily_drawdown",
                "daily-drawdown-exit",
            ),
        ] {
            let (mut request, dataset) = window_request(4, SpotSample::Csv(CSV));
            let params = &mut request["definition"]["params"];
            params["target_quantity"] = json!({"decimal":"0.02"});
            params["buy_limit"] = json!({"decimal":"59900"});
            params["sell_limit"] = json!({"decimal":"62000"});
            params[limit] = json!({"integer":1});
            params[switch] = json!({"integer":1});
            params["max_pending_bars"] = json!({"integer":1});
            request["model"] = calculation::run_model(
                MINUTE_SPOT_PROFILE,
                &dataset["source_rules"],
                &request["definition"],
                Some(&json!("2500.25")),
                START,
                START + 4 * MINUTE,
            )
            .unwrap();
            let result = calculation::compute(&request).unwrap();
            let rows = pages::rows(
                result["causal_evidence"]["observations"]
                    .as_array()
                    .unwrap(),
                4,
                None,
            )
            .unwrap()
            .collect::<std::result::Result<Vec<_>, _>>()
            .unwrap();
            assert_eq!(rows[1]["decision"]["reason"], reason);
            assert_eq!(rows[2]["decision"]["reason"], "pending-timeout");
            assert_eq!(rows[3]["decision"]["reason"], reason);
            assert!(
                rows[3]["decision"]["blocked"].is_null(),
                "{}",
                rows[3]["decision"]["blocked"]
            );
            assert_eq!(rows[3]["intent"]["side"], "SELL");
            assert_eq!(result["economic_result"]["execution"]["trade_count"], 1);
            calculation::validate_result(&request, &result).unwrap();
        }
    }

    fn csv_golden(n: i64) -> (Value, Value) {
        use crate::worker::minute::calculation;
        let mut timer = calculation::Timing::start();
        assert_eq!(
            sha256_hex(CSV.as_bytes()),
            "e47a94c6c03fa18563145b3e975fc9f75314e3ca6e00a74ada1baf7dc0cd916c"
        );
        let (request, _) = window_request(n, SpotSample::Csv(CSV));
        timer.request_ready();
        let result = calculation::compute_timed(&request, &mut timer).unwrap();
        let bytes = onlyalpha_json::compact_bytes(&result);
        let output_end = std::time::Instant::now();
        assert_eq!(
            result["close_curve"]["rows"].as_array().unwrap().len(),
            n as usize
        );
        let facts = &result["execution_facts"];
        let count = facts["spot_checkpoint"]["body"]["applied"]["count"]
            .as_u64()
            .unwrap();
        let inputs = onlyalpha_domain::execution_history::economic_page_rows(
            &facts["inputs"],
            count as usize,
        )
        .unwrap()
        .collect::<std::result::Result<Vec<_>, _>>()
        .unwrap();
        let trades = result["economic_result"]["trades"].as_array().unwrap();
        assert_eq!(trades.len(), 2);
        assert_eq!(inputs.iter().filter(|row| row["op"] == "FILL").count(), 2);
        let mut previous = None;
        let mut identities = std::collections::BTreeSet::new();
        // 第 2 根最低 59496，买单仍挂起。第 3 根最低 59455.46 才触价。
        // 倒数第 3 根收盘产生卖单，第 11 / 131 / 1439 根最高 59480.24 / 59712 / 59671.38，按限价成交。
        for (trade, (price, minute)) in trades.iter().zip([("59490.01", 3), ("59470.01", n - 1)]) {
            let row = trade["input"]["row"].as_u64().unwrap() as usize;
            assert!(previous.is_none_or(|i| i < row));
            previous = Some(row);
            let input = &inputs[row];
            assert_eq!(input["op"], "FILL");
            assert_eq!(
                trade["input"]["sha256"],
                onlyalpha_domain::execution_history::record_digest(input)
            );
            let fill = &input["broker_record"]["payload"]["fill"];
            assert!(identities.insert(fill["trade_id"]["value"].as_str().unwrap()));
            assert_eq!(fill["price"]["value"], price);
            assert_eq!(fill["ts_event"]["unix_nanos"], START + minute * MINUTE);
            assert_eq!(fill["quantity"]["value"], "0.00300");
        }
        // 2500.25 + (59470.01 - 59490.01) × 0.003。
        assert_eq!(
            result["economic_result"]["final_account"]["cash"],
            "2500.19000000"
        );
        timer.report(output_end, n as usize, 2);
        eprintln!("csv_result_bytes={} check=golden", bytes.len());
        (request, result)
    }

    fn window_request(n: i64, sample: SpotSample<'_>) -> (Value, Value) {
        use crate::worker::minute::calculation;
        use onlyalpha_broker::digest;
        let image = executable_fingerprint().unwrap();
        let registry = registry_for_executable(image).unwrap();
        let (start, symbol, buy_limit, sell_limit, version) = match sample {
            SpotSample::Csv(_) => (
                START,
                "BTCUSDT.BINANCE",
                "59490.01",
                "59470.01".to_owned(),
                "btc-csv-controlled",
            ),
            SpotSample::OfficialThreeDays => (
                START + 2880 * MINUTE,
                "BTCUSDT.BINANCE",
                "59900",
                "59000".to_owned(),
                "btc-spot-2026-12-03-05-controlled",
            ),
            SpotSample::OfficialFiveDays => (
                START,
                "BTCUSDT.BINANCE",
                "59900",
                "59000".to_owned(),
                "btc-spot-2026-12-01-05-controlled",
            ),
            SpotSample::FourthMidnight => (
                START,
                "BTCUSDT.BINANCE",
                "60020",
                "60000".to_owned(),
                "simulated-fourth-midnight",
            ),
            SpotSample::Rising => (
                START - 6 * MINUTE,
                "ETHUSDT.BINANCE",
                "60001",
                (60000 + n - 2).to_string(),
                "simulated-eth",
            ),
        };
        let end = start + n * MINUTE;
        let replay = fixture_window(symbol, start, n, sample);
        let calendar = calendar(MINUTE_SPOT_PROFILE).unwrap();
        let revision = sha256_hex(format!("{version}-close").as_bytes());
        let params = BTreeMap::from([
            (
                "open_at_ns".into(),
                StrategyParameter::Integer(start + MINUTE),
            ),
            (
                "close_at_ns".into(),
                StrategyParameter::Integer(start + (n - 2) * MINUTE),
            ),
            (
                "target_quantity".into(),
                StrategyParameter::Decimal("0.003".parse().unwrap()),
            ),
            (
                "buy_limit".into(),
                StrategyParameter::Decimal(buy_limit.parse().unwrap()),
            ),
            (
                "sell_limit".into(),
                StrategyParameter::Decimal(sell_limit.parse().unwrap()),
            ),
        ]);
        let definition = StrategyDefinition::new(
            StrategySchedule::InstrumentBarClose,
            sha256_hex(&registry.artifact_manifest(SPOT_MINUTE_ENTRY).unwrap()),
            [(
                "close".into(),
                FactorBinding {
                    revision: revision.clone(),
                    expression_sha256: sha256_hex(b"$close"),
                },
            )]
            .into(),
            params,
            replay.strategy_input(&calendar).unwrap(),
        )
        .unwrap()
        .to_record();
        let template = calculation::model(
            MINUTE_SPOT_PROFILE,
            &Value::Null,
            START,
            START + 1440 * MINUTE,
        )
        .unwrap();
        let mut instrument = template["instrument"].clone();
        if symbol == "ETHUSDT.BINANCE" {
            instrument["instrument_id"]["symbol"]["value"] = json!("ETHUSDT");
            instrument["raw_symbol"]["value"] = json!("ETHUSDT");
            instrument["base_currency"]["code"] = json!("ETH");
        }
        let rules = json!({"instrument":instrument,"minimum_price":"0.01","maximum_price":"100000",
            "minimum_quantity":"0.00001","maximum_quantity":"10","minimum_notional":"5","maximum_notional":"100000"});
        let build = |r: &Value| {
            calculation::run_model(
                MINUTE_SPOT_PROFILE,
                r,
                &definition,
                Some(&json!("2500.25")),
                start,
                end,
            )
        };
        let model = build(&rules).unwrap();
        assert_eq!(model["initial_cash"], "2500.25000000");
        assert_eq!(
            model,
            calculation::run_model(
                MINUTE_SPOT_PROFILE,
                &rules,
                &definition,
                Some(&json!("2500.25000000")),
                start,
                end
            )
            .unwrap()
        );
        let mut altered = rules.clone();
        altered["minimum_notional"] = json!("200");
        assert!(build(&altered).is_err());
        let records = replay.inputs().records();
        let bars = json!(
            records
                .iter()
                .map(|r| r.bar().to_record())
                .collect::<Vec<_>>()
        );
        let close = json!(
            records
                .iter()
                .map(|r| r.bar().close().value().to_string())
                .collect::<Vec<_>>()
        );
        let bars_fingerprint = digest(&bars);
        let pin = match sample {
            SpotSample::OfficialThreeDays | SpotSample::OfficialFiveDays => {
                bars_fingerprint.clone()
            }
            SpotSample::Csv(csv) => sha256_hex(csv.as_bytes()),
            SpotSample::Rising => sha256_hex(b"mock-range"),
            SpotSample::FourthMidnight => sha256_hex(b"simulated-fourth-midnight"),
        };
        let selection = json!({"kind":"RECORDED_REVISION","instrument_id":symbol,
            "bar_semantic":OnlyBarSemantic::fixed_duration(1.into(),None).unwrap().to_record(),
            "start_ns":start,"end_ns":end,"source_id":"binance.spot.market_data.live","market_data_revision_fingerprint":pin});
        let dataset = json!({"selection":selection,"bars_fingerprint":bars_fingerprint,"bar_count":n,"profile":MINUTE_SPOT_PROFILE,
            "market":"BINANCE_SPOT","source_rules":model["source_rules"]});
        let source = Source::new(
            &digest(&selection),
            &bars_fingerprint,
            &digest(&dataset),
            &pin,
            0,
            n as u64,
        )
        .unwrap();
        let request = json!({"profile":MINUTE_SPOT_PROFILE,"model":model,"definition":definition,"start_ns":start,
            "end_ns":end,"artifact":image,"factors":{"close":{"revision":revision,"expression":"$close"}},"bar_revision":pin,"source":source.record(),
            "run_id":"f68216f3-2ef6-4dfd-b6ec-a2c29c82dc68","generation":sha256_hex(b"generation"),
            "bars":bars,"close":close,"data_version":version,"references":{}});
        (request, dataset)
    }

    fn assert_window(n: i64, widths: &[usize], cash: &str) {
        use crate::worker::minute::calculation;
        use onlyalpha_broker::digest;
        let (mut request, dataset) = window_request(n, SpotSample::Rising);
        let result = calculation::compute(&request).unwrap();
        // 边界可恰在下单后、持仓中、平仓前或最后一根之后；比较四份完整原件。
        for &width in widths {
            let segmented = calculation::compute_in_segments(&request, width).unwrap();
            assert_eq!(segmented, result, "segment width {width}");
        }
        assert!(calculation::compute_in_segments(&request, 0).is_err());
        assert_eq!(result["economic_result"]["execution"]["trade_count"], 2);
        // 固定限价分别为 60,001 和 60,000 + n - 2，数量 0.003，零手续费。
        assert_eq!(result["economic_result"]["final_account"]["cash"], cash);
        calculation::validate_result(&request, &result).unwrap();
        if n > 128 {
            use crate::worker::minute::retained;
            let bars = &request["bars"];
            let facts = &result["execution_facts"];
            let checkpoint = &facts["spot_checkpoint"]["body"];
            assert_eq!(checkpoint["schema_version"], 2);
            assert!(checkpoint["market"].get("inputs").is_none());
            let rows = onlyalpha_domain::execution_history::economic_page_rows(
                &facts["inputs"],
                checkpoint["applied"]["count"].as_u64().unwrap() as usize,
            )
            .unwrap()
            .collect::<std::result::Result<Vec<_>, _>>()
            .unwrap();
            assert_eq!(checkpoint["applied"]["sha256"], digest(&json!(rows)));
            let valuations = rows
                .iter()
                .filter(|row| row["op"] == "SPOT_VALUATION")
                .collect::<Vec<_>>();
            assert_eq!(valuations.len(), n as usize);
            for i in [127, 128] {
                let reference = &valuations[i]["payload"]["market_input"];
                assert_eq!(
                    reference,
                    &json!({"schema_version":2,"page":i/128,"row":i,"bar_sha256":digest(&bars[i])})
                );
            }
            let mut submitted = submitted_window(&request, &dataset);
            let (metadata, prepared) = retained(&submitted).unwrap();
            assert!(metadata.get("bars").is_none() && metadata.get("close").is_none());
            calculation::validate_verified(metadata.clone(), &result, prepared, |_| ()).unwrap();
            let stats =
                crate::publication::minute_roundtrip(submitted.clone(), &metadata, result.clone());
            assert_eq!(stats["closed_cycles"], "1");

            // 对照一个真实跨页结果，逐项改变引用，避免把缺字段造成的失败当成复核通过。
            for path in [
                "/economic_result/facts/pages/1/sha256",
                "/economic_result/trades/0/input/row",
                "/economic_result/runtime_performance/timeline/pages/1/first",
                "/execution_facts/account_checkpoint/journal/pages/1/first",
                "/execution_facts/account_checkpoint/state/receipts/pages/1/sha256",
            ] {
                let mut altered = result.clone();
                let field = altered
                    .pointer_mut(path)
                    .expect("reference must be present");
                *field = if let Some(row) = field.as_u64() {
                    json!(row + 1)
                } else {
                    json!(sha256_hex(b"other-page"))
                };
                assert!(
                    calculation::validate_result(&request, &altered).is_err(),
                    "{path}"
                );
            }
            let mut altered = result.clone();
            let checkpoint = &mut altered["execution_facts"]["spot_checkpoint"];
            let step = checkpoint["body"]["steps"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .find(|step| step["valuation_rows"].as_u64().is_some_and(|n| n > 1))
                .unwrap();
            step["valuation_rows"] = json!(step["valuation_rows"].as_u64().unwrap() - 1);
            checkpoint["sha256"] = json!(digest(&checkpoint["body"]));
            assert!(calculation::validate_result(&request, &altered).is_err());

            // 即使替换方重算了所有输入页和检查点摘要，估值也必须绑定原始全局行。
            let mut altered = result.clone();
            let mut rows = rows;
            let changed = rows
                .iter_mut()
                .filter(|row| row["op"] == "SPOT_VALUATION")
                .nth(128)
                .unwrap();
            changed["payload"]["market_input"]["row"] = json!(129);
            let input_hash = digest(&json!(rows));
            let facts = &mut altered["execution_facts"];
            facts["inputs"] = onlyalpha_domain::execution_history::EconomicPages::encode(rows);
            facts["spot_checkpoint"]["body"]["applied"]["sha256"] = json!(input_hash);
            facts["spot_checkpoint"]["sha256"] = json!(digest(&facts["spot_checkpoint"]["body"]));
            assert!(calculation::validate_result(&request, &altered).is_err());
            submitted["bars"] = request["bars"].take();
            assert!(retained(&submitted).is_err());
            let mut altered = result;
            let proof = &mut altered["causal_evidence"]["observations"];
            assert_eq!(proof[0]["count"], 128);
            assert_eq!(proof[1]["count"], 4);
            let mut second = onlyalpha_json::parse_record(
                &onlyalpha_domain::execution_history::decode_page_body(&proof[1]["body"], 1 << 20)
                    .unwrap(),
                1 << 20,
            )
            .unwrap();
            second[0]["account"]["total_equity"] = json!("0");
            let raw = onlyalpha_json::compact_text(&second);
            proof[1]["sha256"] = json!(sha256_hex(raw.as_bytes()));
            proof[1]["body"] =
                onlyalpha_domain::execution_history::encode_page_body(raw.as_bytes());
            assert!(calculation::validate_result(&request, &altered).is_err());
            return;
        }
        request["model"]["initial_cash"] = json!("3500");
        assert!(calculation::validate_result(&request, &result).is_err());
    }

    #[test]
    fn both_minute_callbacks_validate_without_trades_and_reject_substituted_inputs() {
        let image = executable_fingerprint().unwrap();
        let registry = registry_for_executable(image).unwrap();
        let revision = sha256_hex(b"published-close");
        let close = json!({"close":{"revision":revision,"expression":"$close"}});
        for (entry, profile, instrument) in [
            (SPOT_MINUTE_ENTRY, MINUTE_SPOT_PROFILE, "BTCUSDT.BINANCE"),
            (
                USDM_MINUTE_ENTRY,
                MINUTE_USDM_PROFILE,
                "BTCUSDT-PERP.BINANCE",
            ),
        ] {
            // 永续多一行，覆盖完整页与尾页的交接，检查点落在第一页内。
            let count = if entry == USDM_MINUTE_ENTRY {
                1441
            } else {
                1440
            };
            let replay = simulated_window(instrument, START, count);
            let calendar = calendar(profile).unwrap();
            let mut params = BTreeMap::from([
                (
                    "open_at_ns".into(),
                    StrategyParameter::Integer(START + 955 * MINUTE),
                ),
                (
                    "close_at_ns".into(),
                    StrategyParameter::Integer(START + 965 * MINUTE),
                ),
            ]);
            let number = |s: &str| StrategyParameter::Decimal(s.parse().unwrap());
            if entry == SPOT_MINUTE_ENTRY {
                params.insert("target_quantity".into(), number("0.002"));
                params.insert("buy_limit".into(), number("61050"));
                params.insert("sell_limit".into(), number("61060"));
            } else {
                params.insert("quantity".into(), number("0.002"));
                params.insert("buy_limit".into(), number("61050"));
                params.insert("sell_limit".into(), number("61060"));
            }
            let binding = FactorBinding {
                revision: revision.clone(),
                expression_sha256: sha256_hex(b"$close"),
            };
            let definition = StrategyDefinition::new(
                StrategySchedule::InstrumentBarClose,
                sha256_hex(&registry.artifact_manifest(entry).unwrap()),
                [("close".into(), binding)].into(),
                params,
                replay.strategy_input(&calendar).unwrap(),
            )
            .unwrap()
            .to_record();
            let load = |def: &Value, factors: &Value| {
                minute_callback(entry, image, def, factors, &replay, &calendar)
            };
            let (strategy, factors) = load(&definition, &close).unwrap();
            let receipt = validate_minute(
                &replay,
                &strategy,
                &factors,
                &"1000".parse().unwrap(),
                &Value::Null,
            )
            .unwrap();
            assert_eq!(receipt["contract"], "ONLYALPHA_MINUTE_WINDOW_VALIDATION_V1");
            assert_eq!(receipt["minimum_observations"], json!([1]));
            assert_eq!(receipt["complete_rows"], count);
            assert_eq!(receipt["callback_count"], count);
            assert_eq!(receipt["checkpoint_split"], 720);
            if entry == USDM_MINUTE_ENTRY {
                use onlyalpha_runtime::trading::backtest::PagedMinuteReplay;
                let paged = PagedMinuteReplay::try_for_window(
                    fixture_source(instrument, b"mock-bars", count),
                    |page| {
                        Ok(replay.inputs().records()[page * 1440..]
                            .iter()
                            .take(1440)
                            .map(|record| record.bar().clone())
                            .collect())
                    },
                    &OnlyTimestamp::from_unix_nanos(START.into()),
                    &OnlyTimestamp::from_unix_nanos((START + count * MINUTE).into()),
                )
                .unwrap();
                assert_eq!(
                    validate_minute(
                        &paged,
                        &strategy,
                        &factors,
                        &"1000".parse().unwrap(),
                        &Value::Null
                    )
                    .unwrap(),
                    receipt
                );
            }
            let mut other = close.clone();
            other["close"]["revision"] = json!(sha256_hex(b"other-revision"));
            assert!(matches!(load(&definition, &other), Err(Error::Conflict)));
            other = close.clone();
            other["close"]["expression"] = json!("Mean($close, 2)");
            assert!(matches!(load(&definition, &other), Err(Error::Conflict)));
            let mut wrong = definition.clone();
            wrong["params"]["open_at_ns"] = json!({"integer":START});
            assert!(matches!(load(&wrong, &close), Err(Error::Conflict)));
            wrong = definition.clone();
            wrong["params"]["open_at_ns"] = json!({"integer":START+7_000_000});
            assert!(matches!(load(&wrong, &close), Err(Error::Invalid)));
        }
    }
}
