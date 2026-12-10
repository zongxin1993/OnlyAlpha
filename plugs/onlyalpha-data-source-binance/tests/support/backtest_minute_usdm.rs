//! 官方原件、冻结分钟模型和独立经济预期组成的永续整日用例。

use bigdecimal::{BigDecimal, RoundingMode};
use onlyalpha_broker::{Scope, digest, source_recovery::FundingSourceTrace};
use onlyalpha_broker_virtual::VirtualBroker;
use onlyalpha_data_source_binance::{
    reference_capture::original_sha256,
    usdm_archive::{UsdmArchiveKind, UsdmMinuteArchive},
    usdm_funding_replay::OfficialFundingHistory,
};
use onlyalpha_domain::{
    base::OnlyDomainModel,
    enums::{OnlyOrderSide, OnlyTimeInForce},
    funding::{FundingReplay, FundingTiming},
    market::OnlyBar,
    market_source::OnlyMarketSourceCut,
    numeric::OnlyDecimal,
    strategy::OrderIntent,
    time::OnlyTimestamp,
    trading::{
        OnlyCloseScope, OnlyExecutionIntent, OnlyExposureConstraint, OnlyPositionEffect,
        OnlyPositionMode, OnlyPositionSide,
    },
    value::OnlyMoney,
};
use onlyalpha_execution::{FiniteFundingSource, verify_finite_backtest_result_with_funding_source};
use onlyalpha_market_crypto::spot::continuous_calendar;
use onlyalpha_runtime::{
    CompletedSession, EventOutcome, OnlyAlphaRuntime, RunBinding, RunConfiguration, TradingEvent,
    TradingRunState,
    trading::backtest::{PerpetualBacktestRequest, SingleInstrumentReplay, Source},
};
use onlyalpha_strategy::{
    callback::{
        CallbackStrategy, InstrumentContext, InstrumentDecision, InstrumentStrategy,
        StrategyResult, StrategySchedule,
    },
    definition::{FactorBinding, StrategyDefinition},
};
use serde_json::{Value, json};

use super::{
    DAY_START_MS, OFFICIAL_FUNDING, assert_research_close, close_factor,
    goldens::{
        CONTRACT_SHA, INDEX_SHA, MARK_SHA, bind_funding_window, bind_replay_sources,
        model_configuration, model_instrument, native_registry,
    },
};

const MINUTE_MS: i64 = 60_000;
const MINUTE_NS: i64 = MINUTE_MS * 1_000_000;
const MINUTES: usize = 1_440;
const DAY_END_MS: i64 = DAY_START_MS + MINUTES as i64 * MINUTE_MS;
const START_NS: i64 = DAY_START_MS * 1_000_000;
const END_NS: i64 = DAY_END_MS * 1_000_000;
const TERMINAL_NS: i64 = END_NS + 1_000;
const BUY_SIGNAL: i64 = START_NS + (15 * 60 + 55) * MINUTE_NS;
const SELL_SIGNAL: i64 = START_NS + (16 * 60 + 5) * MINUTE_NS;
const BUY_FILL: i64 = BUY_SIGNAL + MINUTE_NS;
const SELL_FILL: i64 = SELL_SIGNAL + MINUTE_NS;
const BUY_LIMIT: &str = "61050.00";
const SELL_LIMIT: &str = "61060.00";
const QUANTITY: &str = "0.002";
const MODEL: &str = "ONLYALPHA_BINANCE_USDM_OFFICIAL_MINUTE_MODEL_V1";
const VERSION: &str = "official-minute-usdm-2026-12-01-v1";

const FUNDING: [(i64, i64, &str, &str, &str); 3] = [
    (
        START_NS,
        START_NS,
        "0.00009087",
        "59586.80000000",
        "0.00000000",
    ),
    (
        START_NS + 480 * MINUTE_NS,
        START_NS + 480 * MINUTE_NS,
        "0.00009480",
        "60669.90000000",
        "0.00000000",
    ),
    (
        START_NS + 960 * MINUTE_NS,
        START_NS + 960 * MINUTE_NS + 7_000_000,
        "0.00008935",
        "60998.32397826",
        "-0.01090040",
    ),
];
const FUNDING_APPLICATION: i64 = FUNDING[2].0 + MINUTE_NS;

pub(super) struct DayLong;

impl InstrumentStrategy for DayLong {
    const ENTRY_POINT: &'static str = "official_minute_usdm_day_long";
    const INSTANCE: Self = Self;
    const FACTORS: &'static [&'static str] = &["close"];

    fn on_bar(&self, context: &InstrumentContext<'_>) -> StrategyResult<InstrumentDecision> {
        let (side, effect, constraint, price, reason) =
            if context.time.as_of == &timestamp(BUY_SIGNAL) {
                (
                    OnlyOrderSide::Buy,
                    OnlyPositionEffect::Open,
                    OnlyExposureConstraint::None,
                    BUY_LIMIT,
                    "open on day signal",
                )
            } else if context.time.as_of == &timestamp(SELL_SIGNAL) {
                (
                    OnlyOrderSide::Sell,
                    OnlyPositionEffect::Close,
                    OnlyExposureConstraint::ReduceOnly,
                    SELL_LIMIT,
                    "reduce on day signal",
                )
            } else {
                return InstrumentDecision::hold("outside the two frozen signals");
            };
        assert!(context.factors.get("close")?.is_some());
        let execution = OnlyExecutionIntent::new(
            side,
            OnlyPositionSide::Long,
            effect,
            OnlyCloseScope::Any,
            constraint,
            OnlyPositionMode::Netting,
        )?;
        InstrumentDecision::contract_order(OrderIntent::contract_limit(
            context.instrument.clone(),
            execution,
            QUANTITY.parse()?,
            price.parse()?,
            OnlyTimeInForce::Gtc,
            reason,
        )?)
    }
}

pub(super) fn verify(
    contract_csv: &[u8],
    mark_csv: &[u8],
    index_csv: &[u8],
    history: &OfficialFundingHistory,
) {
    let instrument = model_instrument();
    let instrument_id = instrument.specification().instrument_id();
    let bars = UsdmMinuteArchive::open(
        contract_csv,
        CONTRACT_SHA,
        DAY_START_MS,
        UsdmArchiveKind::Contract,
    )
    .unwrap()
    .bars(&instrument, DAY_START_MS, DAY_END_MS)
    .unwrap();
    let contract_closes = raw_closes(contract_csv);
    let mark_closes = raw_closes(mark_csv);
    let index_closes = raw_closes(index_csv);
    assert_eq!(bars.len(), MINUTES);
    for (bar, (at, raw)) in bars.iter().zip(&contract_closes) {
        assert_eq!(OnlyTimestamp::from_datetime(*bar.ts_init()), timestamp(*at));
        assert_eq!(bar.ts_event(), bar.ts_init());
        assert_eq!(
            bar.close().value(),
            &raw.to_plain_string().parse::<OnlyDecimal>().unwrap()
        );
    }
    let mut rows = Vec::new();
    for (kind, sha, csv) in [
        (UsdmArchiveKind::Mark, MARK_SHA, mark_csv),
        (UsdmArchiveKind::Index, INDEX_SHA, index_csv),
    ] {
        let archive = UsdmMinuteArchive::open(csv, sha, DAY_START_MS, kind).unwrap();
        let references = archive
            .funding_sim_reference_rows(&instrument, DAY_START_MS, DAY_END_MS, VERSION, 0)
            .unwrap();
        assert_eq!(references.len(), MINUTES);
        rows.extend(references);
    }
    let original_funding: Value = serde_json::from_slice(OFFICIAL_FUNDING).unwrap();
    let pairs = FUNDING.map(|(slot, exact, rate, mark, _)| {
        let timing = FundingTiming::from_record(&json!({
            "version":1,"kind":"CONTROLLED_REPLAY","slot_ns":slot,"exact_ns":exact,
            "cutoff_ns":exact,"observed_ns":exact,"rule_version":MODEL,"before":[],"after":[]
        }))
        .unwrap();
        let pair = history
            .controlled_source_row(instrument_id, VERSION, &timing)
            .unwrap();
        assert_eq!(pair["facts"][1]["rate"], rate);
        assert_eq!(pair["facts"][0]["value"]["value"], mark);
        assert_eq!(
            pair["facts"][0]["ts_event"],
            pair["facts"][1]["funding_time"]
        );
        let body = pair["raw"].as_str().unwrap();
        let raw: Value = serde_json::from_str(body).unwrap();
        let official = original_funding
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["fundingTime"] == exact / 1_000_000)
            .unwrap();
        assert_eq!(&raw, official);
        assert_eq!(pair["raw_sha256"], original_sha256(body.as_bytes()));
        assert_eq!(
            pair["facts"][0]["source_record_hash"],
            pair["facts"][1]["source_record_hash"]
        );
        pair
    });
    rows.extend(pairs.iter().cloned());
    let rows = Value::Array(rows);
    let cut = digest(&rows);
    let source_cut = OnlyMarketSourceCut::read_record(&rows, &cut).unwrap();
    for pair in &pairs {
        assert!(source_cut.contains_same_row(&pair["facts"][0], &pair["facts"][1]));
    }
    drop(source_cut);
    let source = Source::new(CONTRACT_SHA, CONTRACT_SHA, &cut, VERSION, 1, MINUTES as u64).unwrap();
    let replay = SingleInstrumentReplay::new_for_window(
        source,
        bars.clone(),
        &timestamp(START_NS),
        &timestamp(END_NS),
    )
    .unwrap();

    let (kernel, registry) = native_registry();
    let calendar = continuous_calendar(MODEL, "BINANCE").unwrap();
    let factors = [close_factor()];
    let definition = StrategyDefinition::new(
        StrategySchedule::InstrumentBarClose,
        original_sha256(&registry.artifact_manifest(DayLong::ENTRY_POINT).unwrap()),
        [(
            "close".into(),
            FactorBinding {
                revision: factors[0].revision.clone(),
                expression_sha256: factors[0].expression_sha256(),
            },
        )]
        .into(),
        Default::default(),
        replay.strategy_input(&calendar).unwrap(),
    )
    .unwrap();
    let strategy = registry.load(DayLong::ENTRY_POINT, definition).unwrap();
    let revision = strategy.definition().fingerprint();

    let mut config = model_configuration();
    config["initial_cash"] = json!("1000.00000000");
    config["capitals"]["cluster"] = config["initial_cash"].clone();
    config["profiles"]["cluster"]["revision"] = json!(revision);
    let broker_scope = Scope::decode(&json!({
        "engine":config["engine"],"runtime":config["runtime"],"account":config["account"],
        "gateway":config["gateway"],"generation":config["generation"],
        "runtime_kind":config["runtime_kind"]
    }))
    .unwrap();
    let cash = OnlyMoney::from_record(&json!({
        "schema_version":1,"amount":config["initial_cash"],"currency":config["currency"]
    }))
    .unwrap();
    let venue_config = json!({
        "matching":{"type":"NEXT_BAR_LINEAR_PERPETUAL"},
        "latency":{"submit_ns":0,"acceptance_ns":0,"fill_ns":0}
    });
    let venue = VirtualBroker::new(broker_scope, kernel, cash, &venue_config).unwrap();
    let terms = &mut config["perpetual"];
    bind_funding_window(
        terms,
        DAY_START_MS..DAY_END_MS,
        TERMINAL_NS as u64,
        MODEL,
        "OFFICIAL_MINUTE_MODEL",
    );
    bind_replay_sources(terms, VERSION, rows, &cut, &venue);
    let funding_replay = FundingReplay::from_record(&terms["funding_replay"]).unwrap();
    assert_eq!(funding_replay.sample(), START_NS as u64..END_NS as u64);
    let mut next_slot = funding_replay.next_slot(START_NS as u64);
    for (slot, ..) in FUNDING {
        assert_eq!(next_slot, Some(slot as u64));
        next_slot = funding_replay.next_slot((slot + 1) as u64);
    }
    assert_eq!(next_slot, None);
    let configuration = RunConfiguration::from_record(config).unwrap();
    let input_pin = PerpetualBacktestRequest::input_fingerprint(&replay, TERMINAL_NS, &[]);
    let binding = RunBinding::for_callback(
        &configuration,
        kernel,
        &input_pin,
        revision,
        revision,
        strategy.execution_fingerprint(),
    )
    .unwrap();
    let run = || {
        let mut task = OnlyAlphaRuntime::new()
            .unwrap()
            .backtest_perpetual(PerpetualBacktestRequest {
                replay: &replay,
                calendar: &calendar,
                configuration: &configuration,
                binding: &binding,
                strategy: &strategy,
                factors: &factors,
                venue_config: &venue_config,
                terminal_at: TERMINAL_NS,
                clock_steps: &[],
            })
            .unwrap();
        let mut observed = Vec::new();
        let mut signals = Vec::new();
        assert!(matches!(
            task.run(|event, outcome| {
                if let TradingEvent::Market(market) = event {
                    let EventOutcome::Market(row) = outcome else {
                        panic!("缺少事件因子结果")
                    };
                    assert_eq!(row.timestamp(), market.timestamp());
                    let [values] = row.values() else {
                        panic!("预期单标的")
                    };
                    let [Some(close)] = values.as_slice() else {
                        panic!("预期单因子")
                    };
                    observed.push((row.timestamp().clone(), close.to_string().parse().unwrap()));
                    signals.extend(row.intents().iter().map(|decision| {
                        let intent = decision.intent();
                        (
                            row.timestamp().clone(),
                            intent.execution_intent().unwrap().side(),
                            intent.limit_price().unwrap().clone(),
                        )
                    }));
                }
                Ok(())
            })
            .unwrap(),
            TradingRunState::Drained
        ));
        assert_eq!(
            signals,
            [
                (
                    timestamp(BUY_SIGNAL),
                    OnlyOrderSide::Buy,
                    BUY_LIMIT.parse().unwrap()
                ),
                (
                    timestamp(SELL_SIGNAL),
                    OnlyOrderSide::Sell,
                    SELL_LIMIT.parse().unwrap()
                ),
            ]
        );
        let (completed, venue) = task.finish().unwrap();
        let source_trace = venue.funding_source_trace().unwrap();
        (completed, source_trace, observed)
    };
    let (completed, (trace_bytes, trace_digest), observed) = run();
    assert_eq!(observed.len(), MINUTES);
    assert_research_close(replay.panel(), &observed);
    for ((at, value), (expected_at, expected_close)) in observed.iter().zip(&contract_closes) {
        assert_eq!(at, &timestamp(*expected_at));
        assert_eq!(
            value,
            &expected_close
                .to_plain_string()
                .parse::<OnlyDecimal>()
                .unwrap()
        );
    }
    let original_bar = |sequence: u64| sequence.checked_sub(1).and_then(|at| bars.get(at as usize));
    let trace = FundingSourceTrace::read(
        &trace_bytes,
        &trace_digest,
        configuration.record()["perpetual"]["execution_source_binding"]
            .as_str()
            .unwrap(),
        original_bar,
    )
    .unwrap();
    assert_eq!(trace.drain_at_ns(), Some(TERMINAL_NS as u64));
    assert_eq!(
        trace.economic_market_window(),
        START_NS as u64..END_NS as u64
    );
    for (at, _) in &contract_closes {
        assert!(trace.bar_step_at(*at as u64).is_some());
    }
    let result = completed.economic_result();
    assert_eq!(
        result["run"]["initial_time"],
        timestamp(START_NS).to_record()
    );
    assert_eq!(
        result["run"]["final_time"],
        timestamp(TERMINAL_NS).to_record()
    );
    let verified = verify_finite_backtest_result_with_funding_source(
        result,
        completed.account_checkpoint(),
        configuration.record(),
        kernel,
        &input_pin,
        START_NS..=TERMINAL_NS,
        FiniteFundingSource {
            bytes: &trace_bytes,
            expected_digest: &trace_digest,
            frozen_bar: original_bar,
        },
    )
    .unwrap();
    let timeline = result["account_equity_timeline"].as_array().unwrap();
    assert_eq!(verified.equity_points().len(), timeline.len());
    for (verified, original) in verified.equity_points().iter().zip(timeline) {
        assert_eq!(verified["account_sequence"], original["account_sequence"]);
        assert_eq!(
            decimal(verified["nav"].as_str().unwrap()),
            decimal(original["snapshot"]["equity"].as_str().unwrap())
        );
    }
    assert_eq!(verified.closed_cycles().values().copied().sum::<usize>(), 1);
    assert_market_and_funding(&completed, &trace, &pairs, &mark_closes, &index_closes);
    assert_economics(&completed, &bars, &mark_closes);
    let (repeated, (repeated_bytes, repeated_digest), repeated_observed) = run();
    assert_eq!(repeated_observed, observed);
    assert_eq!(repeated.economic_result(), result);
    assert_eq!(
        repeated.account_checkpoint(),
        completed.account_checkpoint()
    );
    assert_eq!(repeated_digest, trace_digest);
    assert_eq!(repeated_bytes, trace_bytes);
}

fn timestamp(ns: i64) -> OnlyTimestamp {
    OnlyTimestamp::from_unix_nanos(ns.into())
}

fn decimal(value: &str) -> BigDecimal {
    value.parse().unwrap()
}

fn raw_closes(csv: &[u8]) -> Vec<(i64, BigDecimal)> {
    let csv = std::str::from_utf8(csv).unwrap();
    let closes = csv
        .lines()
        .filter(|row| !row.starts_with("open_time,"))
        .enumerate()
        .map(|(minute, row)| {
            let mut fields = row.split(',');
            let open: i64 = fields.next().unwrap().parse().unwrap();
            assert_eq!(open, DAY_START_MS + minute as i64 * MINUTE_MS);
            (
                (open + MINUTE_MS) * 1_000_000,
                decimal(fields.nth(3).unwrap()),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(closes.len(), MINUTES);
    closes
}

fn assert_market_and_funding(
    completed: &CompletedSession,
    trace: &FundingSourceTrace,
    pairs: &[Value; 3],
    mark_closes: &[(i64, BigDecimal)],
    index_closes: &[(i64, BigDecimal)],
) {
    for (kind, closes) in [("MARK", mark_closes), ("INDEX", index_closes)] {
        let actual = completed
            .facts()
            .iter()
            .map(|f| f.input())
            .filter(|f| f["op"] == kind)
            .collect::<Vec<_>>();
        assert_eq!(actual.len(), MINUTES, "{kind}");
        for (reference, (at, expected)) in actual.into_iter().zip(closes) {
            let raw = &reference["payload"]["fact"];
            assert_eq!(reference["time"], *at);
            assert_eq!(raw["ts_event"], raw["ts_init"]);
            assert_eq!(decimal(raw["value"]["value"].as_str().unwrap()), *expected);
        }
    }
    let original_births = trace
        .completed_venue_facts()
        .map(Result::unwrap)
        .filter(|(_, fact, _)| fact["kind"] == "TRADE")
        .map(|(_, fact, published)| {
            assert_eq!(fact["ts_event"], published);
            fact["ts_event"].as_i64().unwrap()
        })
        .collect::<Vec<_>>();
    assert_eq!(original_births.len(), 2);
    assert!(original_births.contains(&BUY_FILL) && original_births.contains(&SELL_FILL));
    let postings = completed
        .facts()
        .iter()
        .map(|f| f.input())
        .filter(|f| f["op"] == "FUNDING")
        .collect::<Vec<_>>();
    let funding = &completed.state()["execution"]["perpetual"]["funding"];
    assert_eq!(postings.len(), FUNDING.len());
    assert_eq!(funding.as_object().unwrap().len(), FUNDING.len());
    for ((posting, pair), (slot, exact, _, _, amount)) in
        postings.into_iter().zip(pairs).zip(FUNDING)
    {
        assert!(
            !original_births
                .iter()
                .any(|birth| birth / 1_000_000 == exact / 1_000_000)
        );
        assert_eq!(
            original_births
                .iter()
                .filter(|birth| **birth < exact)
                .count(),
            usize::from(amount != "0.00000000")
        );
        assert_eq!(posting["time"], slot + MINUTE_NS);
        assert_eq!(posting["payload"]["fact"], pair["facts"][1]);
        assert_eq!(posting["payload"]["mark_fact"], pair["facts"][0]);
        let id = pair["facts"][1]["fact_id"].as_str().unwrap();
        assert_eq!(
            decimal(funding[id]["cashflow"]["amount"].as_str().unwrap()),
            decimal(amount)
        );
        assert_eq!(funding[id]["cashflow"]["source_fact"], id);
        assert_eq!(funding[id]["mark_fact_id"], pair["facts"][0]["fact_id"]);
    }
    let state = completed.state();
    let ledger = state["ledger"]["ledgers"]["cluster"]["entries"]
        .as_array()
        .unwrap();
    let nonzero = ledger
        .iter()
        .filter(|entry| {
            entry["kind"] == "FUNDING"
                && decimal(entry["amount"].as_str().unwrap()) != BigDecimal::from(0)
        })
        .collect::<Vec<_>>();
    let [entry] = nonzero.as_slice() else {
        panic!("预期唯一非零资金费")
    };
    assert_eq!(entry["amount"], "-0.01090040");
    assert_eq!(entry["affects_cash"], true);
    assert_eq!(
        entry["source"]["source_fact"],
        pairs[2]["facts"][1]["fact_id"]
    );
}

fn assert_economics(
    completed: &CompletedSession,
    bars: &[OnlyBar],
    mark_closes: &[(i64, BigDecimal)],
) {
    let result = completed.economic_result();
    let [buy, sell] = result["trades"].as_array().unwrap().as_slice() else {
        panic!("预期两笔成交")
    };
    for (trade, at, side, price) in [
        (buy, BUY_FILL, "BUY", BUY_LIMIT),
        (sell, SELL_FILL, "SELL", SELL_LIMIT),
    ] {
        let request = &trade["input"];
        let fill = &request["payload"]["broker"]["record"]["payload"]["fill"];
        assert_eq!(request["time"], at);
        assert_eq!(fill["ts_event"]["unix_nanos"], at);
        assert_eq!(fill["ts_init"]["unix_nanos"], at);
        assert_eq!(fill["quantity"]["value"], QUANTITY);
        assert_eq!(fill["liquidity_side"], "TAKER");
        assert_eq!(fill["price"]["value"], price);
        let bar = &bars[((at - START_NS) / MINUTE_NS - 1) as usize];
        assert_eq!(
            OnlyTimestamp::from_datetime(*bar.bar_start()),
            timestamp(at - MINUTE_NS)
        );
        let price: OnlyDecimal = price.parse().unwrap();
        if side == "BUY" {
            assert!(bar.low().value() <= &price);
        } else {
            assert!(bar.high().value() >= &price);
        }
    }
    let admissions = completed
        .facts()
        .iter()
        .map(|f| f.input())
        .filter(|f| f["op"] == "ADMIT")
        .collect::<Vec<_>>();
    let [open, close] = admissions.as_slice() else {
        panic!("预期两次准入")
    };
    assert_eq!(open["time"], BUY_SIGNAL);
    assert_eq!(close["time"], SELL_SIGNAL);
    assert_eq!(open["payload"]["request"]["side"], "BUY");
    assert_eq!(close["payload"]["request"]["side"], "SELL");
    assert_eq!(open["payload"]["order"], buy["input"]["payload"]["order"]);
    assert_eq!(close["payload"]["order"], sell["input"]["payload"]["order"]);
    assert_eq!(
        open["payload"]["request"]["execution_intent"]["position_effect"],
        "OPEN"
    );
    assert_eq!(
        close["payload"]["request"]["execution_intent"]["exposure_constraint"],
        "REDUCE_ONLY"
    );

    let timeline = result["account_equity_timeline"].as_array().unwrap();
    let initial = &timeline[0]["snapshot"];
    assert_eq!(initial["cash"], "1000.00000000");
    assert_eq!(initial["equity"], "1000.00000000");
    let final_account = &result["final_account"];
    let summary = &result["runtime_performance"]["summary"];
    assert_eq!(final_account["cash"], "999.88698960");
    assert_eq!(final_account["equity"], "999.88698960");
    assert_eq!(final_account["fees"], "0.12211000");
    assert_eq!(final_account["occupied_margin"], "0.00000000");
    assert_eq!(final_account["maintenance_required"], "0.00000000");
    assert_eq!(summary["net_pnl"], "-0.11301040");
    assert_eq!(summary["return_since_start"], "-0.00011301");
    let positions = result["final_positions"].as_array().unwrap();
    assert!(positions.iter().all(|position| decimal(
        position["snapshot"]["quantity"].as_str().unwrap()
    ) == BigDecimal::from(0)));

    let quantity = decimal(QUANTITY);
    let entry = decimal(BUY_LIMIT);
    let tick = |v: BigDecimal| v.with_scale_round(8, RoundingMode::HalfEven);
    let opened_cash = decimal("1000") - &entry * &quantity * decimal("0.0005");
    let funded_cash = &opened_cash + decimal("-0.01090040");
    let equity = |cash: &BigDecimal, mark: &BigDecimal| tick(cash + (mark - &entry) * &quantity);
    let mut expected = vec![decimal("1000")];
    let last_at = |at: i64, input: &Value| {
        let cause = digest(input);
        &timeline
            .iter()
            .rev()
            .find(|point| point["time"] == at && point["provenance"]["upstream_cause"] == cause)
            .expect("缺少原事实的权益点")["snapshot"]
    };
    let buy_mark = &mark_closes[((BUY_FILL - START_NS) / MINUTE_NS - 1) as usize].1;
    let opened = last_at(BUY_FILL, &buy["input"]);
    assert_eq!(decimal(opened["cash"].as_str().unwrap()), opened_cash);
    assert_eq!(
        decimal(opened["fees"].as_str().unwrap()),
        decimal("0.06105000")
    );
    assert_eq!(
        decimal(opened["equity"].as_str().unwrap()),
        equity(&opened_cash, buy_mark)
    );
    expected.push(equity(&opened_cash, buy_mark));
    for (at, mark) in mark_closes
        .iter()
        .filter(|(at, _)| BUY_FILL < *at && *at <= SELL_FILL)
    {
        let record = completed
            .facts()
            .iter()
            .map(|f| f.input())
            .find(|f| f["op"] == "MARK" && f["time"] == *at)
            .unwrap();
        let recorded = last_at(*at, record);
        let cash = if *at <= FUNDING_APPLICATION {
            &opened_cash
        } else {
            &funded_cash
        };
        let expected_equity = equity(cash, mark);
        assert_eq!(
            decimal(recorded["equity"].as_str().unwrap()),
            expected_equity
        );
        assert_eq!(
            decimal(recorded["occupied_margin"].as_str().unwrap()),
            decimal("12.21000000")
        );
        assert_eq!(
            decimal(recorded["maintenance_required"].as_str().unwrap()),
            tick(mark * &quantity * decimal("0.004"))
        );
        expected.push(expected_equity);
        if *at == FUNDING_APPLICATION {
            let posting = completed
                .facts()
                .iter()
                .map(|f| f.input())
                .find(|f| f["op"] == "FUNDING" && f["time"] == *at)
                .unwrap();
            let funded_equity = equity(&funded_cash, mark);
            assert_eq!(
                decimal(last_at(*at, posting)["equity"].as_str().unwrap()),
                funded_equity
            );
            expected.push(funded_equity);
        }
    }
    expected.push(decimal("999.88698960"));
    let mut peak = decimal("1000");
    let mut drawdown = BigDecimal::from(0);
    for equity in expected {
        peak = peak.max(equity.clone());
        drawdown = drawdown.min(tick((&equity - &peak) / &peak));
    }
    assert_eq!(peak, decimal("1000.02429290"));
    assert_eq!(drawdown, decimal("-0.00018600"));
    assert_eq!(
        decimal(summary["maximum_drawdown"].as_str().unwrap()),
        drawdown
    );
}
