//! 分钟入口只接受单个未参数化的原始收盘信号，工件和输入均按本次冻结身份重开。
use super::*;
use onlyalpha_calculation::factor_expr::{FactorExpr, Instruction};
use onlyalpha_domain::{calendar::OnlyTradingCalendar, time::OnlyTimestamp};
use onlyalpha_runtime::trading::{
    NamedFactorExpr,
    backtest::SingleInstrumentReplay,
    callback::{FrozenFactor, InstrumentCallback},
};
use onlyalpha_strategy::callback::NativeInstrumentStrategy;

pub(super) fn signals(entry: &str, definition: &StrategyDefinition) -> Result<[OnlyTimestamp; 2]> {
    let names: &[&str] = match entry {
        SPOT_MINUTE_ENTRY => &["target_quantity"],
        USDM_MINUTE_ENTRY => &["quantity", "buy_limit", "sell_limit"],
        _ => return Err(Error::Invalid),
    };
    let params = definition.params();
    let (Some(StrategyParameter::Integer(open)), Some(StrategyParameter::Integer(close))) =
        (params.get("open_at_ns"), params.get("close_at_ns"))
    else {
        return Err(Error::Invalid);
    };
    const MINUTE: i64 = 60_000_000_000;
    if params.len() != names.len() + 2
        || *open <= 0
        || open >= close
        || open % MINUTE != 0
        || close % MINUTE != 0
        || names.iter().any(|name| {
            !matches!(params.get(*name), Some(StrategyParameter::Decimal(q))
                if !q.is_zero() && !q.is_negative())
        })
    {
        return Err(Error::Invalid);
    }
    Ok([*open, *close].map(|ns| OnlyTimestamp::from_unix_nanos(ns.into())))
}

pub(super) fn validate_close(plan: &PreparedBuild) -> Result<()> {
    let expr = plan.expression();
    if !plan.requests_default
        || plan.request.payload != "{}"
        || plan.parameters.payload != "{}"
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

/// 准备与执行共用装载路径。实际映像由装载方核验，不能由策略定义指定。
pub(crate) fn minute_callback(
    entry: &str,
    image: &str,
    definition: &Value,
    factors: &Value,
    replay: &SingleInstrumentReplay,
    calendar: &OnlyTradingCalendar,
) -> Result<(NativeInstrumentStrategy, [FrozenFactor; 1])> {
    let instrument = match entry {
        SPOT_MINUTE_ENTRY => "BTCUSDT.BINANCE",
        USDM_MINUTE_ENTRY => "BTCUSDT-PERP.BINANCE",
        _ => return Err(Error::Invalid),
    };
    let parsed = StrategyDefinition::from_record(definition).map_err(|_| Error::Invalid)?;
    let times = signals(entry, &parsed)?;
    let panel = replay.panel();
    if parsed.input()
        != &replay
            .strategy_input(calendar)
            .map_err(|_| Error::Invalid)?
        || !matches!(panel.instrument_ids(), [id] if id.to_string() == instrument)
        || times
            .iter()
            .any(|at| panel.timestamps().binary_search(at).is_err())
    {
        return Err(Error::Conflict);
    }
    exact_fields(factors, &["close"])?;
    let close = &factors["close"];
    exact_fields(close, &["revision", "expression"])?;
    if close["expression"] != "$close" {
        return Err(Error::Conflict);
    }
    let factors = [FrozenFactor {
        revision: pin(&close["revision"])?.into(),
        expression: NamedFactorExpr::compile("close", "$close").map_err(|_| Error::Corrupt)?,
    }];
    let strategy = registry_for_executable(image)?
        .load(entry, parsed)
        .map_err(|_| Error::Conflict)?;
    InstrumentCallback::new(&strategy, &factors).map_err(|_| Error::Conflict)?;
    Ok((strategy, factors))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        runtime_generation::{MINUTE_SPOT_PROFILE, MINUTE_USDM_PROFILE},
        worker::{minute::calculation::calendar, spot::validate_minute},
    };
    use onlyalpha_domain::{
        enums::{OnlyAdjustmentType, OnlySessionType},
        market::{OnlyBar, OnlyBarInput, OnlyBarSemantic, OnlyBarType, OnlyBarTypeInput},
        value::{OnlyPrice, OnlyQuantity},
    };
    use onlyalpha_runtime::trading::backtest::Source;
    use onlyalpha_strategy::{callback::StrategySchedule, definition::FactorBinding};

    const START: i64 = 1_796_083_200_000_000_000;
    const MINUTE: i64 = 60_000_000_000;

    // 受控时钟与逐分钟变化的模拟收盘价，只验证因子、回调和恢复，不作历史行情证据。
    fn simulated_day(instrument: &str) -> SingleInstrumentReplay {
        let clock = |i: i64| OnlyTimestamp::from_unix_nanos((START + i * MINUTE).into());
        let bar_type = OnlyBarType::new(OnlyBarTypeInput {
            instrument_id: instrument.parse().unwrap(),
            semantic: OnlyBarSemantic::fixed_duration(1.into(), None).unwrap(),
        })
        .unwrap();
        let bars = (0..1440_i64)
            .map(|i| {
                let price = OnlyPrice::new((60_000 + i).to_string().parse().unwrap(), 2).unwrap();
                let start = clock(i).to_datetime_exact().unwrap();
                let end = clock(i + 1).to_datetime_exact().unwrap();
                OnlyBar::new(OnlyBarInput {
                    bar_type: bar_type.clone(),
                    open: price.clone(),
                    high: price.clone(),
                    low: price.clone(),
                    close: price,
                    volume: OnlyQuantity::new("1".parse().unwrap(), 5).unwrap(),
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
        let source = Source::new(
            &sha256_hex(instrument.as_bytes()),
            &sha256_hex(b"mock-bars"),
            &sha256_hex(b"mock-binding"),
            "simulated-day",
            0,
            1440,
        )
        .unwrap();
        SingleInstrumentReplay::new_for_window(source, bars, &clock(0), &clock(1440)).unwrap()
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
            let replay = simulated_day(instrument);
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
            let receipt =
                validate_minute(&replay, &strategy, &factors, &"1000".parse().unwrap()).unwrap();
            assert_eq!(receipt["contract"], "ONLYALPHA_MINUTE_WINDOW_VALIDATION_V1");
            assert_eq!(receipt["minimum_observations"], json!([1]));
            assert_eq!(receipt["complete_rows"], 1440);
            assert_eq!(receipt["callback_count"], 1440);
            assert_eq!(receipt["checkpoint_split"], 720);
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
