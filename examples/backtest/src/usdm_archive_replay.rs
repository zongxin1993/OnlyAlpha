//! A fixed research replay of the Binance USD-M public archive.
use super::{
    ReplayRunner, ReplaySample, SIMULATION_CONFIGURATION, flat_at_end, instrument, replay,
    run_sample,
};
use onlyalpha_data_source_binance::usdm_archive::{
    ARCHIVE_REFERENCE_SOURCE, UsdmArchiveKind, UsdmMinuteArchive,
};
use onlyalpha_domain::{
    enums::{OnlyOrderSide, OnlyTimeInForce},
    numeric::{only_add, only_subtract},
    strategy::OrderIntent,
    time::OnlyTimestamp,
    trading::{
        OnlyCloseScope, OnlyExecutionIntent, OnlyExposureConstraint, OnlyPositionEffect,
        OnlyPositionMode, OnlyPositionSide,
    },
};
use onlyalpha_runtime::{CompletedSession, trading::backtest::Source};
use onlyalpha_strategy::callback::{
    InstrumentContext, InstrumentDecision, InstrumentStrategy, StrategyResult,
};
use onlyalpha_wasm_host::sha256_hex;
use serde_json::{Value, json};
use std::{error::Error, fs::File, path::Path};

const ARCHIVE_MANIFEST: &[u8] =
    include_bytes!("../../../test-data/crypto-backtest/usdm-official-archive.json");
const DATA_VERSION: &str = "binance-usdm-archive-replay-v1";
const WINDOW_START_MS: i64 = 1_788_249_240_000;
const WINDOW_END_MS: i64 = 1_788_249_540_000;
const OPEN_AT_NS: u64 = 1_788_249_420_000_000_000;
const CLOSE_AT_NS: u64 = 1_788_249_480_000_000_000;
const LAST_FILL_AT_NS: u64 = 1_788_249_540_000_000_000;
const MARK_DELAY_NS: u64 = 1_000_000_000;
const TERMINAL_AT_NS: i64 = 1_788_249_542_000_000_000;
const QUANTITY: &str = "0.002";
const PRICE_TICK: &str = "0.10";

pub(super) struct ArchiveRoundTrip;

impl InstrumentStrategy for ArchiveRoundTrip {
    const ENTRY_POINT: &'static str = "binance_usdm_archive_round_trip";
    const INSTANCE: Self = Self;
    const FACTORS: &'static [&'static str] = &["close"];

    fn on_bar(&self, context: &InstrumentContext<'_>) -> StrategyResult<InstrumentDecision> {
        let Some(close) = context.factors.get("close")? else {
            return InstrumentDecision::hold("close is unavailable");
        };
        let tick = PRICE_TICK.parse()?;
        let (side, effect, exposure, limit) = match context.time.as_of {
            at if at == &OnlyTimestamp::from_unix_nanos(OPEN_AT_NS.into()) => (
                OnlyOrderSide::Buy,
                OnlyPositionEffect::Open,
                OnlyExposureConstraint::None,
                only_add(close, &tick)?,
            ),
            at if at == &OnlyTimestamp::from_unix_nanos(CLOSE_AT_NS.into())
                && context.position.is_some() =>
            {
                (
                    OnlyOrderSide::Sell,
                    OnlyPositionEffect::Close,
                    OnlyExposureConstraint::ReduceOnly,
                    only_subtract(close, &tick)?,
                )
            }
            _ => return InstrumentDecision::hold("wait for the next scheduled decision"),
        };
        let intent = OnlyExecutionIntent::new(
            side,
            OnlyPositionSide::Long,
            effect,
            OnlyCloseScope::Any,
            exposure,
            OnlyPositionMode::Netting,
        )?;
        InstrumentDecision::contract_order(OrderIntent::contract_limit(
            context.instrument.clone(),
            intent,
            QUANTITY.parse()?,
            limit,
            OnlyTimeInForce::Gtc,
            "USD-M official archive research replay",
        )?)
    }
}

pub(super) fn run_repeatable(
    directory: &Path,
    runner: &ReplayRunner,
) -> Result<Value, Box<dyn Error>> {
    let (mut report, first) = run_once(directory, runner)?;
    let (repeated, second) = run_once(directory, runner)?;
    if report != repeated
        || first.economic_result() != second.economic_result()
        || first.account_checkpoint() != second.account_checkpoint()
    {
        return Err("USD-M archive inputs, Run or trading results changed on repeat".into());
    }
    report["repeated_runs_match"] = json!(true);
    Ok(report)
}

fn run_once(
    directory: &Path,
    runner: &ReplayRunner,
) -> Result<(Value, CompletedSession), Box<dyn Error>> {
    let archive: Value = serde_json::from_slice(ARCHIVE_MANIFEST)?;
    let instrument = instrument()?;
    if archive["version"] != 1
        || archive["interval"] != "1m"
        || archive["instrument"] != instrument.specification().instrument_id().to_string()
    {
        return Err("unexpected USD-M archive manifest identity".into());
    }
    let day_start = archive["day_start_ms"]
        .as_i64()
        .ok_or("missing UTC archive day")?;
    let read = |series: &str, kind| -> Result<UsdmMinuteArchive, Box<dyn Error>> {
        let digest = archive[series]["csv_sha256"]
            .as_str()
            .ok_or("missing CSV digest")?;
        Ok(UsdmMinuteArchive::open(
            File::open(directory.join(format!("{series}.csv")))?,
            digest,
            day_start,
            kind,
        )?)
    };
    let bars = read("contract", UsdmArchiveKind::Contract)?.bars(
        &instrument,
        WINDOW_START_MS,
        WINDOW_END_MS,
    )?;
    let mut rows = Vec::new();
    for (name, kind) in [
        ("mark", UsdmArchiveKind::Mark),
        ("index", UsdmArchiveKind::Index),
    ] {
        rows.extend(read(name, kind)?.reference_rows(
            &instrument,
            WINDOW_START_MS,
            WINDOW_END_MS,
            DATA_VERSION,
            MARK_DELAY_NS,
        )?);
    }
    let reference_digest = onlyalpha_broker::digest(&json!(rows));
    let simulation = json!({
        "version": DATA_VERSION,
        "window_start_ms": WINDOW_START_MS,
        "window_end_ms": WINDOW_END_MS,
        "terminal_ns": TERMINAL_AT_NS,
        "archive_manifest_sha256": sha256_hex(ARCHIVE_MANIFEST),
        "reference_cut_sha256": reference_digest,
        "reference_visibility_delay_ns": MARK_DELAY_NS,
        "simulation_configuration_sha256": sha256_hex(SIMULATION_CONFIGURATION.as_bytes()),
        "strategy": {
            "entry": ArchiveRoundTrip::ENTRY_POINT,
            "open_at_ns": OPEN_AT_NS,
            "close_at_ns": CLOSE_AT_NS,
            "quantity": QUANTITY,
            "limit_offset": PRICE_TICK,
        },
    });
    let dataset_binding = onlyalpha_broker::digest(&simulation);
    let contract_digest = archive["contract"]["csv_sha256"]
        .as_str()
        .ok_or("missing Contract digest")?;
    let source = Source::new(
        contract_digest,
        contract_digest,
        &dataset_binding,
        DATA_VERSION,
        1,
        bars.len() as u64,
    )?;
    let session = run_sample(
        ReplaySample {
            replay: replay(source, bars)?,
            terminal_at: TERMINAL_AT_NS,
            clocks: vec![],
            rows,
            reference_source: ARCHIVE_REFERENCE_SOURCE,
            data_version: DATA_VERSION,
            strategy_entry: ArchiveRoundTrip::ENTRY_POINT,
        },
        runner,
    )?;
    let report = checked_report(&session, dataset_binding, simulation)?;
    Ok((report, session))
}

fn checked_report(
    session: &CompletedSession,
    dataset_binding: String,
    simulation: Value,
) -> Result<Value, Box<dyn Error>> {
    let facts = session.facts();
    let fills = facts
        .iter()
        .filter(|event| event.input()["op"] == "FILL")
        .map(|event| {
            let fill = &event.input()["payload"]["broker"]["record"]["payload"]["fill"];
            let admission = facts
                .iter()
                .map(|fact| fact.input())
                .find(|input| {
                    input["op"] == "ADMIT" && input["payload"]["order"] == fill["order_id"]["value"]
                })
                .ok_or("archive fill lacks a matching admission")?;
            let request = &admission["payload"]["request"];
            Ok::<_, &str>(json!({
                "submitted_at_ns": admission["time"], "time_ns": fill["ts_event"]["unix_nanos"],
                "side": request["side"], "effect": request["execution_intent"]["position_effect"],
                "exposure": request["execution_intent"]["exposure_constraint"],
                "price": fill["price"]["value"], "quantity": fill["quantity"]["value"],
            }))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let expected = json!([
        {"submitted_at_ns":OPEN_AT_NS,"time_ns":CLOSE_AT_NS,"side":"BUY","effect":"OPEN","exposure":"NONE","price":"78614.90","quantity":QUANTITY},
        {"submitted_at_ns":CLOSE_AT_NS,"time_ns":LAST_FILL_AT_NS,"side":"SELL","effect":"CLOSE","exposure":"REDUCE_ONLY","price":"78599.40","quantity":QUANTITY}
    ]);
    let funding_count = facts
        .iter()
        .filter(|event| event.input()["op"] == "FUNDING")
        .count();
    if json!(fills) != expected || funding_count != 0 {
        return Err(
            format!("unexpected archive fills {fills:?} or funding count {funding_count}").into(),
        );
    }
    let result = session.economic_result();
    let account = &result["final_account"];
    if account["cash"] != "99.81178570"
        || account["fees"] != "0.15721430"
        || account["realized_pnl"] != "-0.03100000"
        || account["released_margin"] != "15.72298000"
        || !flat_at_end(result)
    {
        return Err(format!("unexpected archive account or position: {account}").into());
    }
    let mark_at = CLOSE_AT_NS + MARK_DELAY_NS;
    let mark = facts
        .iter()
        .find(|event| event.input()["op"] == "MARK" && event.input()["time"] == mark_at)
        .ok_or("missing archive mark at 07:58:01 UTC")?;
    let mark_value = &mark.input()["payload"]["fact"]["value"]["value"];
    let cause = onlyalpha_broker::digest(mark.input());
    let timeline = result["account_equity_timeline"]
        .as_array()
        .ok_or("missing account timeline")?;
    let marked_account = timeline
        .iter()
        .find(|point| point["time"] == mark_at && point["provenance"]["upstream_cause"] == cause)
        .map(|point| &point["snapshot"])
        .ok_or("missing account valuation at archive mark")?;
    if mark_value != "78599.40000000" || marked_account["unrealized_pnl"] != "-0.03100000" {
        return Err(
            format!("unexpected archive mark {mark_value} or valuation {marked_account}").into(),
        );
    }
    Ok(json!({
        "instrument": "BTCUSDT-PERP.BINANCE",
        "dataset_binding": dataset_binding,
        "run_digest": session.binding().fingerprint(),
        "simulation": simulation,
        "fills": fills,
        "funding_count": funding_count,
        "mark_valuation": {"time_ns": mark_at, "mark": mark_value, "unrealized_pnl": marked_account["unrealized_pnl"]},
        "final_account": account,
        "final_positions": result["final_positions"],
    }))
}
