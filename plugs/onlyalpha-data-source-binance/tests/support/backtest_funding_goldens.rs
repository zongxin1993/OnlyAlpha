//! Composition of frozen test inputs at the finite Runtime boundary.

use onlyalpha_broker::{Scope, digest};
use onlyalpha_broker_virtual::VirtualBroker;
use onlyalpha_data_source_binance::{
    reference_capture::original_sha256,
    usdm_archive::{UsdmArchiveKind, UsdmMinuteArchive},
    usdm_funding_replay::{OfficialFundingHistory, SOURCE},
};
use onlyalpha_domain::{
    base::OnlyDomainModel,
    enums::{OnlyOrderSide, OnlyTimeInForce},
    funding::FundingTiming,
    instrument::OnlyInstrument,
    market_rules::OnlyStaticLimitRules,
    market_source::OnlyMarketSourceCut,
    numeric::only_add,
    strategy::OrderIntent,
    time::OnlyTimestamp,
    trading::{
        OnlyCloseScope, OnlyExecutionIntent, OnlyExposureConstraint, OnlyPositionEffect,
        OnlyPositionMode, OnlyPositionSide,
    },
    value::OnlyMoney,
};
use onlyalpha_market_crypto::spot::continuous_calendar;
use onlyalpha_runtime::{
    CompletedSession, NamedFactorExpr, OnlyAlphaRuntime, RunBinding, RunConfiguration,
    TradingRunState,
    trading::{
        backtest::{PerpetualBacktestRequest, SingleInstrumentReplay, Source},
        callback::FrozenFactor,
    },
};
use onlyalpha_strategy::{
    callback::{
        CallbackStrategy, InstrumentContext, InstrumentDecision, InstrumentStrategy,
        NativeInstrumentEntry, NativeInstrumentRegistry, StrategyResult, StrategySchedule,
    },
    definition::{FactorBinding, StrategyDefinition},
};
use serde_json::{Value, json};
use std::{env, fs, ops::Range, sync::OnceLock};

const SOURCE_CONFIG: &[u8] = include_bytes!(
    "../../../../test-data/crypto-backtest/usdm-official-funding-controlled-v1.json"
);
const SOURCE_CONFIG_SHA: &str = "a686494588e5aa14917ba4b1c7f07d654a62399ec6699a889acf551b346350a8";
pub(super) const CONTRACT_SHA: &str =
    "2e8df214cdf2dfaa0e62a64275f4823f730ae82f68984e0f1ec5c0f9c2bd174d";
pub(super) const MARK_SHA: &str =
    "eff6e9110d36016800c32375181ad6f31582d6e66eeff32aa72b39a28dc827c2";
pub(super) const INDEX_SHA: &str =
    "bd4060926dfed98c7d947dee4839371b81f566752b7cdea047c7f4f14f976d86";
const SECOND: u64 = 1_000_000_000;
const MINUTE_MS: i64 = 60_000;
const EARLY_SLOT: u64 = 1_796_112_000_000_000_000;
const EARLY_OPEN: u64 = EARLY_SLOT - 240 * SECOND;
const LATE_SLOT: u64 = 1_796_140_800_000_000_000;
const LATE_OPEN: u64 = LATE_SLOT - 120 * SECOND;
const LATE_VISIBLE: u64 = 1_796_141_100_035_576_000;
const LATE_RULE: &str = "BACKTEST_INPUT_USDM_MILLISECOND_CONTROLLED@1";

struct FixedLong<const EARLY: bool>;

impl<const EARLY: bool> InstrumentStrategy for FixedLong<EARLY> {
    const ENTRY_POINT: &'static str = if EARLY {
        "original_funding_0800_long"
    } else {
        "original_funding_1600_long"
    };
    const INSTANCE: Self = Self;
    const FACTORS: &'static [&'static str] = &["close"];

    fn on_bar(&self, context: &InstrumentContext<'_>) -> StrategyResult<InstrumentDecision> {
        let at = if EARLY { EARLY_OPEN } else { LATE_OPEN };
        if context.time.as_of != &OnlyTimestamp::from_unix_nanos(at.into()) {
            return InstrumentDecision::hold("outside the golden entry");
        }
        let Some(close) = context.factors.get("close")? else {
            return InstrumentDecision::hold("missing close");
        };
        let limit = if EARLY {
            only_add(close, &"0.10".parse()?)?
        } else {
            "65000.00".parse()?
        };
        let intent = OnlyExecutionIntent::new(
            OnlyOrderSide::Buy,
            OnlyPositionSide::Long,
            OnlyPositionEffect::Open,
            OnlyCloseScope::Any,
            OnlyExposureConstraint::None,
            OnlyPositionMode::Netting,
        )?;
        InstrumentDecision::contract_order(OrderIntent::contract_limit(
            context.instrument.clone(),
            intent,
            "0.002".parse()?,
            limit,
            OnlyTimeInForce::Gtc,
            "single funding golden",
        )?)
    }
}

struct Scenario {
    start_ms: i64,
    end_ms: i64,
    terminal: u64,
    visible_at: u64,
    clock_steps: Vec<u64>,
    timing: Option<FundingTiming>,
}

pub(super) fn model_instrument() -> OnlyInstrument {
    OnlyInstrument::from_record(
        &serde_json::from_str(include_str!(
            "../../../../test-data/crypto-backtest/usdm-instrument-v1.json"
        ))
        .unwrap(),
    )
    .unwrap()
}

pub(super) fn native_registry() -> (&'static str, &'static NativeInstrumentRegistry) {
    static ENTRIES: [NativeInstrumentEntry; 4] = [
        NativeInstrumentEntry::of::<FixedLong<true>>(),
        NativeInstrumentEntry::of::<FixedLong<false>>(),
        NativeInstrumentEntry::of::<super::minute_round_trip::UsdmDayLong>(),
        NativeInstrumentEntry::of::<super::minute_round_trip::SpotRoundTrip>(),
    ];
    static ARTIFACT: OnceLock<(String, &'static NativeInstrumentRegistry)> = OnceLock::new();
    let (kernel, registry) = ARTIFACT.get_or_init(|| {
        let kernel = original_sha256(&fs::read(env::current_exe().unwrap()).unwrap());
        let registry = NativeInstrumentRegistry::install(&kernel, &ENTRIES).unwrap();
        (kernel, registry)
    });
    (kernel, registry)
}

pub(super) fn model_configuration() -> Value {
    assert_eq!(original_sha256(SOURCE_CONFIG), SOURCE_CONFIG_SHA);
    serde_json::from_slice(SOURCE_CONFIG).unwrap()
}

pub(super) fn bind_funding_window(
    terms: &mut Value,
    sample_ms: Range<i64>,
    terminal_ns: u64,
    model: &str,
    rule_version: &str,
    purpose: &str,
) {
    let mut policy: Value =
        serde_json::from_str(terms["compiled_policy_json"].as_str().unwrap()).unwrap();
    let binding = digest(&json!([
        model,
        rule_version,
        terms["policy_fingerprint"],
        sample_ms.start,
        sample_ms.end
    ]));
    let start = OnlyTimestamp::from_unix_millis(sample_ms.start.into())
        .to_datetime_exact()
        .unwrap();
    let terminal = OnlyTimestamp::from_unix_nanos(terminal_ns.into())
        .to_datetime_exact()
        .unwrap();
    for field in ["coverage_start", "account_coverage_start", "as_of"] {
        policy[field] = json!(start.to_string());
    }
    for field in ["coverage_end", "account_coverage_end"] {
        policy[field] = json!(terminal.to_string());
    }
    policy["binding_fingerprint"] = json!(binding);
    policy["rules_sha256"] = json!(binding);
    policy["scenario"] = json!(model);
    policy["rules_authority"]["purpose"] = json!(purpose);
    policy["funding_schedule"]["provider_semantic_version"] = json!(rule_version);
    let body = policy.to_string();
    terms["compiled_policy_json"] = json!(body);
    terms["policy_fingerprint"] = json!(original_sha256(body.as_bytes()));
    terms["market_binding"] = json!(binding);
    terms["funding_schedule"] = policy["funding_schedule"].clone();
    let start_ns = sample_ms.start * 1_000_000;
    let end_ns = sample_ms.end * 1_000_000;
    terms["funding_replay"] = json!({
        "sample_start_ns":start_ns,"sample_end_ns":end_ns,
        "rule_segments":[{"start_ns":start_ns,"end_ns":end_ns,
            "schedule":policy["funding_schedule"]}]
    });
}

pub(super) fn bind_replay_sources(
    terms: &mut Value,
    version: &str,
    rows: Value,
    cut: &str,
    venue: &VirtualBroker,
) {
    let limits = OnlyStaticLimitRules::from_compiled_policy_json(
        terms["compiled_policy_json"].as_str().unwrap(),
        terms["policy_fingerprint"].as_str().unwrap(),
    )
    .unwrap();
    terms["limit_rules"] = limits.to_record();
    terms["limit_rules_fingerprint"] = json!(limits.content_fingerprint());
    terms["source_cut_sha256"] = json!(cut);
    terms["source_rows"] = rows;
    terms["source"] = json!(SOURCE);
    terms["data_version"] = json!(version);
    terms["execution_source_binding"] = json!(digest(venue.source_binding()));
}

fn replay<const EARLY: bool>(
    history: &OfficialFundingHistory,
    scenario: Scenario,
) -> (CompletedSession, Value) {
    let instrument = model_instrument();
    let time = |ns: u64| {
        OnlyTimestamp::from_unix_nanos(ns.into())
            .to_datetime_exact()
            .unwrap()
    };
    let version = if EARLY {
        "golden-binance-official-0800-v1"
    } else {
        "golden-binance-official-1600-v1"
    };
    let id = instrument.specification().instrument_id();
    let pair = if let Some(timing) = &scenario.timing {
        assert_eq!(timing.observed_ns(), scenario.visible_at);
        history.controlled_source_row(id, version, timing).unwrap()
    } else {
        history
            .source_row(
                id,
                version,
                (EARLY_SLOT / 1_000_000) as i64,
                time(scenario.visible_at),
            )
            .unwrap()
    };
    let contract = super::retained_input("contract", "original.csv");
    let bars = UsdmMinuteArchive::open(
        contract.as_slice(),
        CONTRACT_SHA,
        super::DAY_START_MS,
        UsdmArchiveKind::Contract,
    )
    .unwrap()
    .bars(&instrument, scenario.start_ms, scenario.end_ms)
    .unwrap();
    let mut rows = Vec::new();
    for (name, kind, sha) in [
        ("mark", UsdmArchiveKind::Mark, MARK_SHA),
        ("index", UsdmArchiveKind::Index, INDEX_SHA),
    ] {
        let csv = super::retained_input(name, "original.csv");
        let archive =
            UsdmMinuteArchive::open(csv.as_slice(), sha, super::DAY_START_MS, kind).unwrap();
        if EARLY && kind == UsdmArchiveKind::Mark {
            assert_eq!(
                archive
                    .mark_open(&instrument, (EARLY_SLOT / 1_000_000) as i64)
                    .unwrap(),
                "60669.90000000".parse().unwrap(),
            );
        }
        rows.extend(
            archive
                .funding_sim_reference_rows(
                    &instrument,
                    if EARLY {
                        scenario.start_ms
                    } else {
                        scenario.start_ms - MINUTE_MS
                    },
                    scenario.end_ms,
                    version,
                    SECOND,
                )
                .unwrap(),
        );
    }
    rows.push(pair.clone());
    if let Some(timing) = &scenario.timing {
        let mut later = timing.to_record();
        later["observed_ns"] = json!(scenario.visible_at + 1_000);
        let later = FundingTiming::from_record(&later).unwrap();
        let duplicate = history.controlled_source_row(id, version, &later).unwrap();
        assert_eq!(duplicate["raw_sha256"], pair["raw_sha256"]);
        assert_ne!(
            duplicate["facts"][1]["fact_id"],
            pair["facts"][1]["fact_id"]
        );
        rows.push(duplicate);
    }
    let rows = Value::Array(rows);
    let cut = digest(&rows);
    let source = Source::new(
        CONTRACT_SHA,
        CONTRACT_SHA,
        &cut,
        version,
        1,
        bars.len() as u64,
    )
    .unwrap();
    let start = OnlyTimestamp::from_unix_millis(scenario.start_ms.into());
    let frozen = SingleInstrumentReplay::new(source, bars, &start).unwrap();

    let (kernel, registry) = native_registry();
    let calendar = continuous_calendar("original-funding-golden", "BINANCE").unwrap();
    let entry = FixedLong::<EARLY>::ENTRY_POINT;
    let factors = [FrozenFactor {
        revision: digest(&json!(["funding-golden", "close", "$close"])),
        expression: NamedFactorExpr::compile("close", "$close").unwrap(),
    }];
    let definition = StrategyDefinition::new(
        StrategySchedule::InstrumentBarClose,
        original_sha256(&registry.artifact_manifest(entry).unwrap()),
        [(
            "close".into(),
            FactorBinding {
                revision: factors[0].revision.clone(),
                expression_sha256: factors[0].expression_sha256(),
            },
        )]
        .into(),
        Default::default(),
        frozen.strategy_input(&calendar).unwrap(),
    )
    .unwrap();
    let strategy = registry.load(entry, definition).unwrap();
    let revision = strategy.definition().fingerprint();

    let mut config = model_configuration();
    let scope = Scope::decode(&json!({
        "engine":config["engine"],"runtime":config["runtime"],"account":config["account"],
        "gateway":config["gateway"],"generation":config["generation"],
        "runtime_kind":config["runtime_kind"]
    }))
    .unwrap();
    let cash = OnlyMoney::from_record(&json!({
        "schema_version":1,"amount":config["initial_cash"],"currency":config["currency"]
    }))
    .unwrap();
    let venue_config = json!({"matching":{"type":"NEXT_BAR_LINEAR_PERPETUAL"}});
    let venue = VirtualBroker::new(scope, kernel, cash, &venue_config).unwrap();
    config["profiles"]["cluster"]["revision"] = json!(revision);
    let terms = &mut config["perpetual"];
    if scenario.timing.is_some() {
        bind_funding_window(
            terms,
            scenario.start_ms..scenario.end_ms,
            scenario.terminal,
            LATE_RULE,
            LATE_RULE,
            "CONTROLLED_MILLISECOND_SETTLEMENT",
        );
    }
    bind_replay_sources(terms, version, rows, &cut, &venue);
    let configuration = RunConfiguration::from_record(config).unwrap();
    let input_pin = PerpetualBacktestRequest::input_fingerprint(
        &frozen,
        scenario.terminal as i64,
        &scenario.clock_steps,
    );
    let binding = RunBinding::for_callback(
        &configuration,
        kernel,
        &input_pin,
        revision,
        revision,
        strategy.execution_fingerprint(),
    )
    .unwrap();
    let request = PerpetualBacktestRequest {
        replay: &frozen,
        calendar: &calendar,
        configuration: &configuration,
        binding: &binding,
        strategy: &strategy,
        factors: &factors,
        venue_config: &venue_config,
        terminal_at: scenario.terminal as i64,
        clock_steps: &scenario.clock_steps,
    };
    if EARLY {
        let [exact_mark, exact_rate] = pair["facts"].as_array().unwrap().as_slice() else {
            panic!("expected the official same-row MARK and funding pair");
        };
        let original_cut = OnlyMarketSourceCut::read_record(
            &configuration.record()["perpetual"]["source_rows"],
            &cut,
        )
        .unwrap();
        assert!(original_cut.contains_same_row(exact_mark, exact_rate));
        for (path, value) in [
            ("/facts/0/value/value", "60669.91000000"),
            ("/facts/1/rate", "0.00009481"),
            ("/facts/1/source", "UNBOUND_REFERENCE_SOURCE"),
        ] {
            let mut candidate = pair.clone();
            *candidate.pointer_mut(path).unwrap() = json!(value);
            assert_eq!(candidate["raw"], pair["raw"]);
            assert_eq!(candidate["raw_sha256"], pair["raw_sha256"]);
            let mut altered = configuration.record().clone();
            let terms = &mut altered["perpetual"];
            *terms["source_rows"]
                .as_array_mut()
                .unwrap()
                .last_mut()
                .unwrap() = candidate.clone();
            let candidate_digest = digest(&terms["source_rows"]);
            assert_ne!(candidate_digest, cut);
            let resealed =
                OnlyMarketSourceCut::read_record(&terms["source_rows"], &candidate_digest).unwrap();
            assert!(resealed.contains_same_row(&candidate["facts"][0], &candidate["facts"][1]));
            assert!(
                !resealed.contains_same_row(exact_mark, exact_rate),
                "modified {path} against the independently decoded official pair"
            );
            terms["source_cut_sha256"] = json!(candidate_digest);
            let altered_configuration = RunConfiguration::from_record(altered);
            if path == "/facts/1/source" {
                assert_eq!(
                    altered_configuration.err().unwrap().0,
                    "EXECUTION_REFERENCE_REVISION"
                );
                continue;
            }
            let altered_configuration = altered_configuration.unwrap();
            assert_eq!(
                OnlyAlphaRuntime::new()
                    .unwrap()
                    .backtest_perpetual(PerpetualBacktestRequest {
                        configuration: &altered_configuration,
                        ..request
                    })
                    .err()
                    .unwrap()
                    .0,
                "BACKTEST_REPLAY_PERPETUAL_RUN_BINDING",
                "modified {path} under the original pinned RunBinding"
            );
        }
    }
    let mut task = OnlyAlphaRuntime::new()
        .unwrap()
        .backtest_perpetual(request)
        .unwrap();
    assert!(matches!(
        task.run(|_, _| Ok(())).unwrap(),
        TradingRunState::Drained
    ));
    let (completed, venue) = task.finish().unwrap();
    let clock_and_drain = venue
        .source_trace()
        .iter()
        .map(|entry| entry.record()["action"].clone())
        .filter(|action| matches!(action["kind"].as_str(), Some("CLOCK" | "DRAIN")))
        .map(|action| {
            (
                action["kind"].as_str().unwrap().to_owned(),
                action["at"].as_u64().unwrap(),
            )
        })
        .collect::<Vec<_>>();
    let expected_clock_and_drain = scenario
        .clock_steps
        .iter()
        .copied()
        .map(|at| ("CLOCK".to_owned(), at))
        .chain(std::iter::once(("DRAIN".to_owned(), scenario.terminal)))
        .collect::<Vec<_>>();
    assert_eq!(clock_and_drain, expected_clock_and_drain);
    (completed, pair)
}

fn assert_posting(completed: &CompletedSession, pair: &Value, amount: &str, observed_at: u64) {
    let result = completed.economic_result();
    assert_eq!(result["run"]["status"], "COMPLETED");
    assert_eq!(result["execution"]["trade_count"], 1);
    let events = completed
        .facts()
        .iter()
        .map(|event| event.input())
        .collect::<Vec<_>>();
    let postings = events
        .iter()
        .filter(|input| input["op"] == "FUNDING")
        .collect::<Vec<_>>();
    let [posting] = postings.as_slice() else {
        panic!("expected exactly one funding posting")
    };
    let (mark, rate) = (&pair["facts"][0], &pair["facts"][1]);
    assert_eq!(posting["time"], observed_at);
    assert_eq!(posting["payload"]["fact"], *rate);
    assert_eq!(posting["payload"]["mark_fact_id"], mark["fact_id"]);
    let id = rate["fact_id"].as_str().unwrap();
    let state = completed.state();
    let funding = &state["execution"]["perpetual"]["funding"];
    assert_eq!(funding.as_object().unwrap().len(), 1);
    assert_eq!(funding[id]["mark_fact_id"], mark["fact_id"]);
    assert_eq!(funding[id]["cashflow"]["amount"], amount);
    assert_eq!(funding[id]["cashflow"]["source_fact"], rate["fact_id"]);
    let ledger = state["ledger"]["ledgers"]["cluster"]["entries"]
        .as_array()
        .unwrap();
    let entries = ledger
        .iter()
        .filter(|entry| entry["kind"] == "FUNDING")
        .collect::<Vec<_>>();
    let [entry] = entries.as_slice() else {
        panic!("expected exactly one ledger posting")
    };
    assert_eq!(entry["amount"], amount);
    assert_eq!(entry["affects_cash"], true);
    assert_eq!(entry["source"]["source_fact"], rate["fact_id"]);
    assert_eq!(
        entry["source"]["cashflow"],
        funding[id]["cashflow"]["cashflow"]
    );
}

pub(super) fn check_0800(history: &OfficialFundingHistory) {
    let visible = EARLY_SLOT + 20 * SECOND;
    let booked_at = EARLY_SLOT + 21 * SECOND;
    let (completed, pair) = replay::<true>(
        history,
        Scenario {
            start_ms: (EARLY_SLOT / 1_000_000) as i64 - 6 * MINUTE_MS,
            end_ms: (EARLY_SLOT / 1_000_000) as i64,
            terminal: EARLY_SLOT + 22 * SECOND,
            visible_at: visible,
            clock_steps: vec![booked_at],
            timing: None,
        },
    );
    assert_posting(&completed, &pair, "-0.01150301", booked_at);
    let result = completed.economic_result();
    let fill = &result["trades"][0]["input"]["payload"]["broker"]["record"]["payload"]["fill"];
    let events = completed
        .facts()
        .iter()
        .map(|event| event.input())
        .collect::<Vec<_>>();
    let admissions = events
        .iter()
        .filter(|input| input["op"] == "ADMIT")
        .collect::<Vec<_>>();
    let [admit] = admissions.as_slice() else {
        panic!("expected exactly one admission");
    };
    let order = &admit["payload"]["request"];
    assert_eq!(admit["time"], EARLY_OPEN);
    assert_eq!(admit["payload"]["order"], fill["order_id"]["value"]);
    assert_eq!(order["side"], "BUY");
    assert_eq!(order["time_in_force"], "GTC");
    assert_eq!(order["execution_intent"]["position_side"], "LONG");
    assert_eq!(order["execution_intent"]["position_mode"], "NETTING");
    assert_eq!(order["execution_intent"]["position_effect"], "OPEN");
    assert_eq!(order["price"]["precision"], 2);
    assert_eq!(
        order["price"]["value"]
            .as_str()
            .unwrap()
            .parse::<onlyalpha_domain::numeric::OnlyDecimal>()
            .unwrap(),
        "60593.30".parse().unwrap(),
    );
    assert_eq!(order["quantity"]["value"], "0.002");
    assert_eq!(fill["price"]["value"], "60593.30");
    assert_eq!(fill["quantity"]["value"], "0.002");
    assert_eq!(fill["ts_event"]["unix_nanos"], EARLY_SLOT - 180 * SECOND);
    assert_eq!(fill["liquidity_side"], "TAKER");
    let exact_mark = &pair["facts"][0];
    for (at, exact) in [(EARLY_SLOT + SECOND, false), (visible, true)] {
        assert!(
            events.iter().any(|input| {
                let mark = &input["payload"]["fact"];
                input["op"] == "MARK"
                    && input["time"] == at
                    && mark["ts_event"] == exact_mark["ts_event"]
                    && if exact {
                        *mark == *exact_mark
                    } else {
                        mark["fact_id"] != exact_mark["fact_id"]
                    }
            }),
            "missing MARK at {at}, exact={exact}"
        );
    }
    let [position] = result["final_positions"].as_array().unwrap().as_slice() else {
        panic!("expected one continuing position");
    };
    assert_eq!(position["instrument"], "BTCUSDT-PERP.BINANCE");
    assert_eq!(position["snapshot"]["quantity"], "0.002");
    let account = &result["final_account"];
    assert_eq!(account["cash"], "99.92790369");
    assert_eq!(account["fees"], "0.06059330");
    assert_eq!(account["occupied_margin"], "12.11866000");
    assert_eq!(account["maintenance_required"], "0.48535920");
    assert_eq!(account["unrealized_pnl"], "0.15320000");
    let points = result["account_equity_timeline"].as_array().unwrap();
    for (op, cash) in [("FILL", "99.93940670"), ("FUNDING", "99.92790369")] {
        let input = events
            .iter()
            .copied()
            .find(|input| input["op"] == op)
            .unwrap();
        let cause = digest(input);
        let point = points
            .iter()
            .rev()
            .find(|point| point["provenance"]["upstream_cause"] == cause)
            .unwrap_or_else(|| panic!("missing equity point for {op}"));
        assert_eq!(point["snapshot"]["cash"], cash, "cash at {op}");
    }
}

pub(super) fn check_1600(history: &OfficialFundingHistory) {
    let exact = LATE_SLOT + 7_000_000;
    let timing = FundingTiming::from_record(&json!({
        "version":1,"kind":"CONTROLLED_REPLAY","slot_ns":LATE_SLOT,"exact_ns":exact,
        "cutoff_ns":exact,"observed_ns":LATE_VISIBLE,"rule_version":LATE_RULE,
        "before":[],"after":[]
    }))
    .unwrap();
    let (completed, pair) = replay::<false>(
        history,
        Scenario {
            start_ms: (LATE_SLOT / 1_000_000) as i64 - 3 * MINUTE_MS,
            end_ms: (LATE_SLOT / 1_000_000) as i64 + 7 * MINUTE_MS,
            terminal: LATE_SLOT + 421 * SECOND,
            visible_at: LATE_VISIBLE,
            clock_steps: vec![LATE_VISIBLE - 1, LATE_VISIBLE],
            timing: Some(timing),
        },
    );
    assert_eq!(
        pair["facts"][1]["funding_time"],
        "2026-12-01T16:00:00.007000Z"
    );
    assert_posting(&completed, &pair, "-0.01090040", LATE_VISIBLE);
}
