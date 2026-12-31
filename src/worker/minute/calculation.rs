//! 只接受冻结的分钟回测装配。事件、因子、回调到意图及经济状态推进均归 Runtime。
use crate::{
    admission::registry_for_executable,
    factor_build::executable_fingerprint,
    runtime_generation::{MINUTE_SPOT_PROFILE as SPOT, MINUTE_USDM_PROFILE as USDM},
    storage::sha256_hex,
};
use onlyalpha_broker::{Scope, digest};
use onlyalpha_broker_virtual::VirtualBroker;
use onlyalpha_domain::{
    base::OnlyDomainModel,
    calendar::OnlyTradingCalendar,
    instrument::OnlyInstrument,
    market::OnlyBar,
    market_rules::OnlyStaticLimitRules,
    numeric::OnlyDecimal,
    time::OnlyTimestamp,
    value::{OnlyMoney, OnlyPrice},
};
use onlyalpha_json::{Value, compact_text, json};
use onlyalpha_runtime::{
    RunBinding, RunConfiguration,
    trading::{
        backtest::{
            MemoryBacktestVenue, MinuteReplay, PerpetualBacktestRequest, SingleInstrumentReplay,
            Source, SpotLimitPolicy,
        },
        callback::FrozenFactor,
    },
};
use onlyalpha_strategy::{
    callback::{NativeInstrumentRegistry, StrategyParameter, StrategySchedule},
    definition::{FactorBinding, StrategyDefinition},
};

mod curve;
mod execution;
mod model;
#[cfg(test)]
pub(crate) mod official_history;
mod retained;
#[cfg(test)]
pub(crate) mod slices;
#[cfg(test)]
mod timing;
pub(crate) use model::{calendar, cash_text, run_model};
#[cfg(test)]
pub(crate) use retained::validate_result;
pub(crate) use retained::{validate_probe_result, validate_verified};
#[cfg(test)]
pub(crate) use timing::Timing;

type Result<T> = std::result::Result<T, String>;
const TIMING: &str = "ONLYALPHA_BINANCE_USDM_OFFICIAL_MINUTE_MODEL_V1";
const SOURCE: &str = "BINANCE_USDM_OFFICIAL_FUNDING_CONTROLLED_REPLAY";
const MINUTE: i64 = 60_000_000_000;

fn timestamp(ns: i64) -> OnlyTimestamp {
    OnlyTimestamp::from_unix_nanos(ns.into())
}
fn checked<T, E: std::fmt::Debug>(result: std::result::Result<T, E>) -> Result<T> {
    result.map_err(|e| format!("MINUTE_BOUNDARY {e:?}"))
}
fn require(ok: bool, message: &str) -> Result<()> {
    if ok { Ok(()) } else { Err(message.to_owned()) }
}
fn text<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    v[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("MINUTE_TEXT {key}"))
}
fn number(v: &Value, key: &str) -> Result<i64> {
    v[key]
        .as_i64()
        .ok_or_else(|| format!("MINUTE_NUMBER {key}"))
}
fn array<'a>(v: &'a Value, key: &str) -> Result<&'a [Value]> {
    v[key]
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| format!("MINUTE_ARRAY {key}"))
}

pub(crate) fn model(
    profile: &str,
    instrument: &Value,
    start_ns: i64,
    end_ns: i64,
) -> Result<Value> {
    model::assemble(profile, instrument, start_ns, end_ns, false)
}

pub(crate) fn probe_model(
    profile: &str,
    instrument: &Value,
    start_ns: i64,
    end_ns: i64,
) -> Result<Value> {
    model::assemble(profile, instrument, start_ns, end_ns, true)
}

pub(super) fn compute_verified(
    mut input: Value,
    replay: Box<dyn MinuteReplay + '_>,
) -> Result<(Value, Value)> {
    let references = input["references"].take();
    execute_with_sources(
        &input,
        false,
        1440,
        Some((replay, references)),
        #[cfg(test)]
        None,
    )
}

#[cfg(test)]
pub(crate) fn compute(input: &Value) -> Result<Value> {
    execute(input, false, 1440, None, None)
}
#[cfg(test)]
pub(crate) fn test_probe_segments(input: &Value, rows: usize) -> Result<Value> {
    execute(input, true, rows, None, None)
}

pub(crate) fn probe_compute(input: &Value) -> Result<Value> {
    execute(
        input,
        true,
        1440,
        None,
        #[cfg(test)]
        None,
    )
}

#[cfg(test)]
pub(crate) fn compute_in_segments(input: &Value, rows: usize) -> Result<Value> {
    execute(input, false, rows, None, None)
}

#[cfg(test)]
pub(crate) fn compute_timed(input: &Value, timer: &mut Timing) -> Result<Value> {
    execute(input, false, 1440, None, Some(timer))
}

fn execute<'a>(
    input: &'a Value,
    probe: bool,
    rows: usize,
    prepared: Option<(Box<dyn MinuteReplay + 'a>, Value)>,
    #[cfg(test)] timer: Option<&mut Timing>,
) -> Result<Value> {
    execute_with_sources(
        input,
        probe,
        rows,
        prepared,
        #[cfg(test)]
        timer,
    )
    .map(|(result, _)| result)
}

fn execute_with_sources<'a>(
    input: &'a Value,
    probe: bool,
    rows: usize,
    prepared: Option<(Box<dyn MinuteReplay + 'a>, Value)>,
    #[cfg(test)] timer: Option<&mut Timing>,
) -> Result<(Value, Value)> {
    let rows = std::num::NonZeroUsize::new(rows).ok_or("MINUTE_SEGMENT_SIZE")?;
    let artifact = checked(executable_fingerprint())?;
    require(text(input, "artifact")? == artifact, "MINUTE_ARTIFACT")?;
    let registry = checked(registry_for_executable(artifact))?;
    let entry = text(&input["model"], "entry_point")?;
    let manifest = checked(registry.artifact_manifest(entry))?;
    let run = Run::assemble(input, probe, &sha256_hex(&manifest), prepared)?;
    let factors = factor_records(input, probe);
    let (strategy, _) = checked(crate::admission::minute_callback(
        entry,
        artifact,
        &run.definition.to_record(),
        &factors,
        run.replay.as_ref(),
        &run.calendar,
    ))?;
    execution::run(
        run,
        &strategy,
        rows,
        #[cfg(test)]
        timer,
    )
}

fn factor_records(input: &Value, probe: bool) -> Value {
    if probe {
        json!({"close":{"revision":input["factor_revision"],"expression":"$close"}})
    } else {
        input["factors"].clone()
    }
}

struct Run<'a> {
    input: &'a Value,
    probe: bool,
    model: &'a Value,
    instrument: OnlyInstrument,
    replay: Box<dyn MinuteReplay + 'a>,
    factors: Vec<FrozenFactor>,
    calendar: OnlyTradingCalendar,
    definition: StrategyDefinition,
    configuration: RunConfiguration,
    binding: RunBinding,
    venue_source: Value,
    policy: Option<SpotLimitPolicy>,
    terminal_at: i64,
}

fn order_size(model: &Value) -> Result<StrategyParameter> {
    let size = &model["quantity"];
    let parsed = if size.is_string() {
        StrategyParameter::Decimal(checked(text(model, "quantity")?.parse())?)
    } else if size.get("notional").is_some() {
        checked(crate::admission::exact_fields(size, &["notional"]))?;
        StrategyParameter::Notional(checked(text(size, "notional")?.parse())?)
    } else if size.get("risk_bps").is_some() {
        checked(crate::admission::exact_fields(size, &["risk_bps"]))?;
        StrategyParameter::RiskBps(number(size, "risk_bps")?)
    } else {
        checked(crate::admission::exact_fields(size, &["equity_bps"]))?;
        StrategyParameter::EquityBps(number(size, "equity_bps")?)
    };
    require(parsed.valid_size(), "MINUTE_SIZE")?;
    Ok(parsed)
}
pub(super) fn strategy(
    replay: &dyn MinuteReplay,
    calendar: &OnlyTradingCalendar,
    model: &Value,
    manifest: &str,
    factors: &[FrozenFactor],
) -> Result<StrategyDefinition> {
    let mut params = std::collections::BTreeMap::new();
    let dual = crate::admission::is_dual(text(model, "entry_point")?);
    if let Some(management) = model.get("management") {
        for key in onlyalpha_strategy::management::PARAMETERS {
            if management.get(key).is_some() {
                params.insert(
                    key.to_string(),
                    StrategyParameter::Integer(number(management, key)?),
                );
            }
        }
        require(
            onlyalpha_strategy::management::Management::count(&params) > 0
                && management
                    .as_object()
                    .is_some_and(|o| o.len() == params.len()),
            "MINUTE_MANAGEMENT",
        )?;
    }
    let conditional = crate::admission::is_conditional(text(model, "entry_point")?);
    if conditional {
        params.insert(
            "conditions".into(),
            StrategyParameter::Conditions(checked(
                onlyalpha_strategy::conditions::Conditions::from_record(&model["conditions"]),
            )?),
        );
    }
    let threshold = crate::admission::is_threshold(text(model, "entry_point")?);
    if dual {
        for key in ["entry_direction", "exit_direction"] {
            params.insert(key.into(), StrategyParameter::Integer(number(model, key)?));
        }
    }
    if model.get("signal_direction").is_some() {
        params.insert(
            "signal_direction".into(),
            StrategyParameter::Integer(number(model, "signal_direction")?),
        );
    }
    if dual || threshold || model.get("signal_direction").is_some() {
        for name in ["open_threshold", "close_threshold"] {
            params.insert(
                name.into(),
                StrategyParameter::Decimal(checked(text(model, name)?.parse())?),
            );
        }
    }
    if let Some(weights) = model.get("weights_q18") {
        for factor in factors {
            let name = factor.expression.name();
            params.insert(
                format!("weight_q18_{name}"),
                StrategyParameter::Integer(number(weights, name)?),
            );
        }
    } else if !conditional
        && !dual
        && !threshold
        && !crate::admission::is_average(text(model, "entry_point")?)
    {
        for key in ["open_at_ns", "close_at_ns"] {
            params.insert(key.into(), StrategyParameter::Integer(number(model, key)?));
        }
    }
    let value = |key: &str| -> Result<StrategyParameter> {
        Ok(StrategyParameter::Decimal(checked(
            text(model, key)?.parse(),
        )?))
    };
    let quantity = if model["profile"] == SPOT {
        "target_quantity"
    } else {
        "quantity"
    };
    params.insert(quantity.into(), order_size(model)?);
    if let Some(offsets) = model.get("offsets_bps") {
        require(
            offsets.as_array().is_some_and(|v| v.len() == 2)
                && model.get("buy_limit").is_none()
                && model.get("sell_limit").is_none(),
            "MINUTE_OFFSETS",
        )?;
        for (i, k) in ["buy_offset_bps", "sell_offset_bps"]
            .into_iter()
            .enumerate()
        {
            params.insert(
                k.into(),
                StrategyParameter::Integer(offsets[i].as_i64().ok_or("MINUTE_OFFSETS")?),
            );
        }
    } else {
        for key in ["buy_limit", "sell_limit"] {
            params.insert(key.into(), value(key)?);
        }
    }
    checked(StrategyDefinition::new(
        StrategySchedule::InstrumentBarClose,
        manifest.into(),
        factors
            .iter()
            .map(|factor| {
                (
                    factor.expression.name().to_owned(),
                    FactorBinding {
                        revision: factor.revision.clone(),
                        expression_sha256: factor.expression_sha256(),
                    },
                )
            })
            .collect(),
        params,
        checked(replay.strategy_input(calendar))?,
    ))
}

impl<'a> Run<'a> {
    fn assemble(
        input: &'a Value,
        probe: bool,
        manifest: &str,
        prepared: Option<(Box<dyn MinuteReplay + 'a>, Value)>,
    ) -> Result<Self> {
        let profile = text(input, "profile")?;
        let spot = profile == SPOT;
        let m = &input["model"];
        let start = number(input, "start_ns")?;
        let end = number(input, "end_ns")?;
        let original = if spot { &Value::Null } else { &m["instrument"] };
        require(
            *m == if probe {
                model::assemble(profile, original, start, end, true)?
            } else {
                run_model(
                    profile,
                    &m["source_rules"],
                    &input["definition"],
                    Some(&m["initial_cash"]),
                    start,
                    end,
                )?
            },
            "MINUTE_MODEL",
        )?;
        let count = checked(usize::try_from((end - start) / MINUTE))?;
        let instrument = checked(OnlyInstrument::from_record(&m["instrument"]))?;
        let spec = instrument.specification();
        let (replay, references) = if let Some((replay, references)) = prepared {
            require(!probe && replay.len() == count, "MINUTE_GRID")?;
            require(
                replay.matches_minute_grid(spec.instrument_id(), start, end),
                "MINUTE_BAR",
            )?;
            (replay, references)
        } else {
            let closes = array(input, "close")?;
            let raw = array(input, "bars")?;
            require(closes.len() == count && raw.len() == count, "MINUTE_GRID")?;
            let mut bars = Vec::with_capacity(count);
            for (i, (record, close)) in raw.iter().zip(closes).enumerate() {
                let bar = checked(OnlyBar::from_record(record))?;
                let value = checked(close.as_str().ok_or("MINUTE_CLOSE")?.parse::<OnlyDecimal>())?;
                let at = start + (i as i64 + 1) * MINUTE;
                require(
                    bar.to_record() == *record
                        && bar.instrument_id() == spec.instrument_id()
                        && bar.close().value() == &value
                        && bar.ts_init() == bar.ts_event()
                        && OnlyTimestamp::from_datetime(*bar.ts_event()) == timestamp(at),
                    "MINUTE_BAR",
                )?;
                bars.push(bar);
            }
            let revision = text(input, "bar_revision")?;
            let source = if probe {
                checked(Source::new(
                    revision,
                    revision,
                    &onlyalpha_domain::execution_history::record_digest(&input["bars"]),
                    text(input, "data_version")?,
                    1,
                    count as u64,
                ))?
            } else {
                let raw = &input["source"];
                let source = checked(Source::new(
                    text(raw, "source")?,
                    &onlyalpha_domain::execution_history::record_digest(&input["bars"]),
                    text(raw, "dataset_binding")?,
                    revision,
                    0,
                    count as u64,
                ))?;
                require(
                    source.record() == *raw && !text(input, "data_version")?.trim().is_empty(),
                    "MINUTE_SOURCE",
                )?;
                source
            };
            (
                Box::new(checked(SingleInstrumentReplay::new_for_window(
                    source,
                    bars,
                    &timestamp(start),
                    &timestamp(end),
                ))?) as Box<dyn MinuteReplay + 'a>,
                input["references"].clone(),
            )
        };
        let calendar = calendar(profile)?;
        let records = factor_records(input, probe);
        let factors = checked(crate::admission::minute_factors(
            text(m, "entry_point")?,
            &records,
            count,
        ))?;
        let definition = strategy(replay.as_ref(), &calendar, m, manifest, &factors)?;
        if checked(onlyalpha_strategy::management::Management::validate_plan(
            definition.params(),
        ))?
        .uses_atr()
        {
            require(
                crate::admission::frozen_atr(&records, &factors),
                "MINUTE_ATR_BINDING",
            )?;
        }
        drop(records);
        let artifact = text(input, "artifact")?;
        let (runtime, generation) = if probe {
            ("minute-execution-probe", artifact)
        } else {
            require(
                definition.to_record() == input["definition"],
                "MINUTE_DEFINITION",
            )?;
            let id = text(input, "run_id")?;
            checked(crate::admission::CommandId::parse(id))?;
            (id, text(input, "generation")?)
        };
        let scope = checked(Scope::backtest(
            &checked("minute".parse())?,
            &checked(runtime.parse())?,
            &checked("virtual".parse())?,
            &checked(model::ACCOUNT.parse())?,
            generation,
        ))?;
        let cash = checked(OnlyMoney::new(
            checked(text(m, "initial_cash")?.parse())?,
            spec.quote_currency().clone(),
        ))?;
        let venue = checked(VirtualBroker::new(
            scope.clone(),
            artifact,
            cash.clone(),
            &m["venue_config"],
        ))?;
        let venue_source = venue.source_binding().clone();
        let venue_pin = digest(&venue_source);
        let terminal_at = model::terminal_at(spot, end);
        let rules = checked(OnlyStaticLimitRules::from_record(&m["limit_rules"]))?;
        let (configuration, binding, policy) = if spot {
            require(references == json!({}), "MINUTE_SPOT_REFERENCES")?;
            let base = spec.base_currency().as_ref().ok_or("MINUTE_SPOT_BASE")?;
            let balances = [
                cash.clone(),
                checked(OnlyMoney::new(checked("0".parse())?, base.clone()))?,
            ];
            let configuration = checked(RunConfiguration::spot_cash_backtest(
                &scope,
                &instrument,
                &cash,
                &balances,
                &checked("spot".parse())?,
                &cash,
                &definition,
            ))?;
            let price = |key| {
                checked(OnlyPrice::new(
                    checked(text(m, key)?.parse())?,
                    *spec.price_precision(),
                ))
            };
            let policy = match checked(onlyalpha_strategy::limits::CloseOffsets::from_params(
                definition.params(),
            ))? {
                Some(offsets) => checked(SpotLimitPolicy::relative(
                    rules,
                    *spec.price_precision(),
                    offsets,
                ))?,
                None => checked(SpotLimitPolicy::new(
                    rules,
                    price("buy_limit")?,
                    price("sell_limit")?,
                ))?,
            };
            let pin = MemoryBacktestVenue::input_fingerprint(
                checked(replay.flat())?.panel(),
                checked(replay.flat())?.inputs(),
                terminal_at,
            );
            let mut config = configuration.record().clone();
            config["minute_input_pin"] = json!(pin);
            let configuration = checked(RunConfiguration::from_record(config))?;
            let binding = checked(RunBinding::for_frozen_spot_limits(
                &configuration,
                artifact,
                &pin,
                &definition,
                &policy,
                &venue_pin,
            ))?;
            (configuration, binding, Some(policy))
        } else {
            let rev = definition.fingerprint();
            let pin =
                PerpetualBacktestRequest::input_fingerprint(replay.as_ref(), terminal_at, &[]);
            let configuration = usdm_configuration(
                input,
                references,
                scope.record(),
                rev,
                &venue_pin,
                &rules,
                &pin,
            )?;
            let callback = checked(NativeInstrumentRegistry::execution_fingerprint(rev))?;
            let binding = checked(RunBinding::for_callback(
                &configuration,
                artifact,
                &pin,
                rev,
                rev,
                &callback,
            ))?;
            (configuration, binding, None)
        };
        Ok(Self {
            probe,
            input,
            model: m,
            instrument,
            replay,
            factors,
            calendar,
            definition,
            configuration,
            binding,
            venue_source,
            policy,
            terminal_at,
        })
    }
}

fn usdm_configuration(
    input: &Value,
    references: Value,
    mut config: Value,
    revision: &str,
    venue: &str,
    rules: &OnlyStaticLimitRules,
    input_pin: &str,
) -> Result<RunConfiguration> {
    let model = &input["model"];
    let policy = &model["policy"];
    let start = number(input, "start_ns")?;
    let end = number(input, "end_ns")?;
    let (cut, version, digest) = curve::reference_rows(references, start, end)?;
    let instrument = &policy["instrument_id"];
    let currency = &model["instrument"]["settlement_currency"];
    config["schema_version"] = json!(3);
    config["minute_input_pin"] = json!(input_pin);
    config["account_checkpoint_version"] = json!(5);
    config["currency"] = currency.clone();
    config["initial_cash"] = model["initial_cash"].clone();
    config["capitals"] = json!({"cluster":model["initial_cash"]});
    config["profiles"] = json!({"cluster":{"schema_version":1,"instruments":[instrument],"rules":[],"revision":revision}});
    config["instruments"] = json!([{"schema_version":1,"id":instrument,"price_precision":model["instrument"]["price_precision"],
        "quantity_precision":model["instrument"]["quantity_precision"],"multiplier":policy["contract_multiplier"]}]);
    config["perpetual"] = json!({
        "schema_version":1,"instrument":instrument,"account":model::ACCOUNT,"cluster":"cluster",
        "market_binding":rules.binding(),"market_product":policy["market_product"],
        "compiled_policy_json":compact_text(policy),"policy_fingerprint":rules.policy(),
        "position_mode":policy["position_mode"],"margin_mode":policy["margin_mode"],"contract_type":policy["contract_type"],
        "multiplier":policy["contract_multiplier"],"currency":currency,"margin_segments":policy["margin_segments"],
        "funding_schedule":policy["funding_schedule"],"fee_catalog":model["fee_catalog"],
        "funding_replay":{"sample_start_ns":start,"sample_end_ns":end,"rule_segments":[{"start_ns":start,"end_ns":end,"schedule":policy["funding_schedule"]}]},
        "limit_rules":rules.to_record(),"limit_rules_fingerprint":rules.content_fingerprint(),
        "source":SOURCE,"data_version":version,"execution_source_binding":venue,"source_cut_sha256":digest
    });
    config["perpetual"]["source_rows"] = cut;
    checked(RunConfiguration::from_record(config))
}

// 经济原件归 economic_result。执行链保留从实际应用序列独立算出的页目录。
// 参考原件归冻结输入。配置的全量摘要仍基于完整原文，目录只改变留存方式。
const USDM_INPUTS: &str = "economic_result.facts.input";

// 完整原件始终归经济结果。曲线与回调只要普通报价的应用时刻，
// 逐页核对后仅保留该时刻及所有影响资金、订单和持仓的非报价输入。
fn usdm_input_index(result: &Value, probe: bool) -> Result<(Vec<Value>, Value)> {
    use onlyalpha_domain::execution_history::{
        ECONOMIC_PAGE_ROWS, economic_page_rows, page_reference,
    };
    let count = array(&result["manifest"], "inputs")?.len();
    let mut rows = checked(economic_page_rows(&result["facts"], count))?;
    let mut inputs = Vec::with_capacity(count);
    let mut directory = page_reference(USDM_INPUTS, &[]);
    directory["count"] = json!(count);
    while inputs.len() < count {
        let mut page = Vec::with_capacity(ECONOMIC_PAGE_ROWS);
        for row in rows.by_ref().take(ECONOMIC_PAGE_ROWS) {
            page.push(checked(row)?["input"].take());
        }
        require(!page.is_empty(), "MINUTE_RETAINED_COUNT")?;
        let mut entry =
            page_reference(USDM_INPUTS, &page.iter().collect::<Vec<_>>())["pages"][0].take();
        entry["first"] = json!(inputs.len());
        directory["pages"].as_array_mut().unwrap().push(entry);
        for input in page {
            if !probe && matches!(input["op"].as_str(), Some("MARK" | "INDEX")) {
                inputs.push(json!(number(&input, "time")?));
            } else {
                inputs.push(input);
            }
        }
    }
    Ok((inputs, directory))
}
const USDM_REFERENCES: &str = "input.minute.references.MARK+INDEX+FUNDING";

fn retained_configuration(configuration: RunConfiguration, paged: bool) -> Result<(Value, Value)> {
    let mut record = configuration.into_record();
    let mut source = json!({});
    if paged {
        let directory = checked(
            onlyalpha_domain::execution_history::verified_page_reference(
                USDM_REFERENCES,
                &record["perpetual"]["source_rows"],
            ),
        )?;
        source = std::mem::replace(&mut record["perpetual"]["source_rows"], directory);
    }
    Ok((record, source))
}
