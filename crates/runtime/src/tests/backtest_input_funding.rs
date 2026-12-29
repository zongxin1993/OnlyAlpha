use onlyalpha_broker::{
    Fact, Scope, digest,
    source::{source_fact_link, source_step_digest},
    source_recovery::FundingSourceTrace,
};
use onlyalpha_broker_virtual::VirtualBroker;
use onlyalpha_domain::{
    base::OnlyDomainModel,
    calendar::OnlyTradingCalendar,
    enums::{OnlyOrderSide, OnlyTimeInForce},
    execution::OnlyCancelOrderRequest,
    funding::FundingTiming,
    market::OnlyBar,
    market_rules::OnlyStaticLimitRules,
    numeric::{OnlyDecimal, only_subtract},
    strategy::OrderIntent,
    time::OnlyTimestamp,
    trading::{
        OnlyCloseScope, OnlyExecutionIntent, OnlyExposureConstraint, OnlyPositionEffect,
        OnlyPositionMode, OnlyPositionSide,
    },
    value::OnlyMoney,
};
use onlyalpha_execution::{
    FiniteFundingSource, digest as original_sha256, verify_finite_backtest_result,
    verify_finite_backtest_result_with_funding_source,
};
use onlyalpha_runtime::{
    Error, EventOutcome, NamedFactorExpr, OnlyAlphaRuntime, RunBinding, RunConfiguration,
    TradingEvent, TradingRunError, TradingRunState,
    trading::{
        backtest::{PerpetualBacktestRequest, SingleInstrumentReplay, Source},
        callback::FrozenFactor,
    },
};
use onlyalpha_strategy::{
    callback::{
        CallbackStrategy, InstrumentContext, InstrumentDecision, InstrumentStrategy,
        NativeInstrumentEntry, StrategyResult, StrategySchedule,
    },
    definition::{FactorBinding, StrategyDefinition},
};
use serde_json::{Value, json};

const RULE: &str = "BACKTEST_INPUT_USDM_MILLISECOND_CONTROLLED@1";
const DATA: &str = "controlled-millisecond-funding-v1";
const SOURCE: &str = "CONTROLLED_PERPETUAL_FEED";
const MINUTE_MS: i64 = 60_000;
const SLOT_MS: i64 = 1_796_140_800_000;
const START_MS: i64 = SLOT_MS - 3 * MINUTE_MS;
const END_MS: i64 = SLOT_MS + 7 * MINUTE_MS;
const FIRST_CLOSE_NS: i128 = (START_MS + MINUTE_MS) as i128 * 1_000_000;
const LATE_ORDER_NS: i64 = (END_MS - MINUTE_MS) * 1_000_000;
const OBSERVED_NS: u64 = 1_796_141_100_035_576_000;
const UNRELATED_SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

struct OpenBeforeSettlement;
pub(crate) const CONTROLLED_FUNDING_ENTRY: NativeInstrumentEntry =
    NativeInstrumentEntry::of::<OpenBeforeSettlement>();

impl InstrumentStrategy for OpenBeforeSettlement {
    const ENTRY_POINT: &'static str = "controlled_funding_long";
    const INSTANCE: Self = Self;
    const FACTORS: &'static [&'static str] = &["close"];

    fn on_bar(&self, context: &InstrumentContext<'_>) -> StrategyResult<InstrumentDecision> {
        if ![FIRST_CLOSE_NS, i128::from(LATE_ORDER_NS)]
            .into_iter()
            .any(|at| context.time.as_of == &OnlyTimestamp::from_unix_nanos(at.into()))
            || context.factors.get("close")?.is_none()
        {
            return InstrumentDecision::hold("outside the controlled entry");
        }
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
            "65000.00".parse()?,
            OnlyTimeInForce::Gtc,
            "controlled funding position",
        )?)
    }
}

fn configuration(
    rows: Value,
    kernel: &str,
    venue_config: &Value,
    revision: &str,
) -> RunConfiguration {
    let mut config: Value = serde_json::from_str(include_str!(
        "../../../../test-data/crypto-backtest/usdm-official-funding-controlled-v1.json"
    ))
    .unwrap();
    let scope = Scope::decode(&json!({"engine":config["engine"],"runtime":config["runtime"],
        "gateway":config["gateway"],"account":config["account"],"generation":config["generation"],"runtime_kind":"BACKTEST"})).unwrap();
    let cash = OnlyMoney::from_record(
        &json!({"schema_version":1,"amount":config["initial_cash"],"currency":config["currency"]}),
    )
    .unwrap();
    let venue = VirtualBroker::new(scope, kernel, cash, venue_config).unwrap();
    let terms = &mut config["perpetual"];
    let mut policy: Value =
        serde_json::from_str(terms["compiled_policy_json"].as_str().unwrap()).unwrap();
    let controlled_binding = digest(&json!([
        RULE,
        terms["policy_fingerprint"],
        START_MS,
        END_MS
    ]));
    for key in ["coverage_start", "account_coverage_start", "as_of"] {
        policy[key] = json!("2026-12-01T15:57:00Z");
    }
    for key in ["coverage_end", "account_coverage_end"] {
        policy[key] = json!("2026-12-01T16:08:00Z");
    }
    policy["binding_fingerprint"] = json!(controlled_binding);
    policy["scenario"] = json!(RULE);
    policy["rules_sha256"] = json!(controlled_binding);
    policy["rules_authority"]["purpose"] = json!("CONTROLLED_MILLISECOND_SETTLEMENT");
    policy["funding_schedule"]["provider_semantic_version"] = json!(RULE);
    let body = policy.to_string();
    let policy_sha = original_sha256(body.as_bytes());
    let rules = OnlyStaticLimitRules::from_compiled_policy_json(&body, &policy_sha).unwrap();
    terms["compiled_policy_json"] = json!(body);
    terms["policy_fingerprint"] = json!(policy_sha);
    terms["market_binding"] = json!(controlled_binding);
    terms["funding_schedule"] = policy["funding_schedule"].clone();
    let sample_start_ns = START_MS * 1_000_000;
    let sample_end_ns = END_MS * 1_000_000;
    terms["funding_replay"] = json!({
        "sample_start_ns":sample_start_ns, "sample_end_ns":sample_end_ns,
        "rule_segments":[{"start_ns":sample_start_ns,"end_ns":sample_end_ns,
            "schedule":terms["funding_schedule"].clone()}]
    });
    terms["limit_rules"] = rules.to_record();
    terms["limit_rules_fingerprint"] = json!(rules.content_fingerprint());
    terms["data_version"] = json!(DATA);
    terms["source"] = json!(SOURCE);
    terms["source_cut_sha256"] = json!(digest(&rows));
    terms["source_rows"] = rows;
    terms["execution_source_binding"] = json!(digest(venue.source_binding()));
    config["profiles"]["cluster"]["revision"] = json!(revision);
    RunConfiguration::from_record(config).unwrap()
}

fn original_bar(bars: &[OnlyBar], sequence: u64) -> Option<&OnlyBar> {
    let index = usize::try_from(sequence.checked_sub(1)?).ok()?;
    bars.get(index)
}

fn omit_posting(result: &Value, operation: &str) -> Value {
    let mut candidate = result.clone();
    let facts = candidate["facts"].as_array_mut().unwrap();
    facts.retain(|fact| fact["input"]["op"] != operation);
    assert_eq!(facts.len() + 1, result["facts"].as_array().unwrap().len());
    for (index, fact) in facts.iter_mut().enumerate() {
        fact["sequence"] = json!(index + 1);
    }
    let inputs = facts.iter().map(|fact| &fact["input"]).collect::<Vec<_>>();
    let trades = facts
        .iter()
        .filter(|fact| fact["input"]["op"] == "FILL")
        .cloned()
        .collect::<Vec<_>>();
    let (rows, counts, input_digest) = (
        facts.len(),
        inputs.iter().map(|input| digest(input)).collect::<Vec<_>>(),
        digest(&json!(inputs)),
    );
    candidate["manifest"]["inputs"] = json!(counts);
    candidate["source"]["inputs"] = json!(input_digest);
    candidate["source"]["rows"] = json!(rows);
    candidate["closure"]["observed"] = json!(rows);
    candidate["closure"]["expected"] = json!(rows);
    candidate["execution"]["transaction_count"] = json!(rows);
    candidate["execution"]["trade_count"] = json!(trades.len());
    candidate["trades"] = json!(trades);
    if operation == "FUNDING" {
        candidate["source"]
            .as_object_mut()
            .unwrap()
            .remove("funding_prefixes");
    }
    candidate["reconciliation"]["source"] = candidate["source"].clone();
    candidate
}

// Reseal a candidate trace with the original scope, dropping the chosen fact's
// publication and optionally its birth. Its hash chain remains internally valid.
fn omit_broker_fact(
    trace: &[u8],
    bars: &[OnlyBar],
    fact: &Value,
    omit_birth: bool,
) -> (Vec<u8>, String) {
    let mut body: Value = serde_json::from_slice(trace).unwrap();
    let identity = Fact::decode(fact).unwrap().identity().to_owned();
    let steps = body["steps"].as_array_mut().unwrap();
    let before = steps.len();
    steps.retain(|step| {
        step["action"]["kind"] != "PUBLISHED" || step["action"]["identity"] != identity
    });
    assert_eq!(steps.len() + 1, before);
    if omit_birth {
        let mut removed = 0;
        for step in steps {
            let born = step["born"].as_array_mut().unwrap();
            let count = born.len();
            born.retain(|row| row["fact"] != *fact);
            removed += count - born.len();
        }
        assert_eq!(removed, 1);
    }
    reseal_source_trace(body, bars, 0)
}

fn with_broker_head(result: &Value, head: &Value) -> Value {
    let mut candidate = result.clone();
    candidate["source"]["broker_source_head"] = head.clone();
    candidate["reconciliation"]["source"] = candidate["source"].clone();
    candidate
}

fn reference_row(source: &Value, kind: &str, revision: u64, visible_ns: u64, price: &str) -> Value {
    let mut fact = source["facts"][0].clone();
    let identity = format!("controlled-{kind}-{}-{revision}", fact["source_sequence"]);
    let original =
        json!({"id":identity,"kind":kind,"time":fact["ts_event"],"price":price}).to_string();
    let checksum = original_sha256(original.as_bytes());
    fact["kind"] = json!(kind);
    fact["fact_id"] = json!(identity);
    fact["revision"] = json!(revision);
    fact["ts_init"] = json!(
        OnlyTimestamp::from_unix_nanos(visible_ns.into())
            .to_datetime_exact()
            .unwrap()
            .to_string()
    );
    fact["value"] = json!({"schema_version":1,"value":price,"precision":2});
    fact["provider_evidence_id"] = json!(identity);
    fact["source_record_hash"] = json!(checksum);
    json!({"raw":original,"raw_sha256":checksum,"facts":[fact]})
}

fn reseal_source_trace(mut body: Value, bars: &[OnlyBar], from: usize) -> (Vec<u8>, String) {
    let mut prior = if from == 0 {
        digest(&body["binding"])
    } else {
        body["steps"][from - 1]["hash"].as_str().unwrap().to_owned()
    };
    let steps = body["steps"].as_array_mut().unwrap();
    for (index, step) in steps.iter_mut().enumerate().skip(from) {
        let action = &step["action"];
        let input = match action["kind"].as_str().unwrap() {
            kind @ ("CLOCK" | "DRAIN") => json!([kind, action["at"]]),
            "BAR_REFERENCE" => {
                let sequence = action["sequence"].as_u64().unwrap();
                json!([
                    "BAR",
                    sequence,
                    original_bar(bars, sequence).unwrap().to_record()
                ])
            }
            "COMMAND" => json!([
                if action["ready"] == true {
                    "COMMAND"
                } else {
                    "NOT_READY"
                },
                action["command"]
            ]),
            "PUBLISHED" => json!(["PUBLISHED", action["identity"], action["content"]]),
            other => panic!("unexpected original broker action {other}"),
        };
        let mut outputs = String::new();
        let born = step["born"].as_array().unwrap();
        for row in born {
            outputs = source_fact_link(
                &outputs,
                &Fact::decode(&row["fact"]).unwrap(),
                &row["stream_at"],
            );
        }
        let sequence = (index + 1) as u64;
        let head = source_step_digest(
            &prior,
            sequence,
            &input,
            born.len() as u64,
            &outputs,
            step["protocol"].as_str(),
        );
        step["sequence"] = json!(sequence);
        step["previous"] = json!(prior);
        step["hash"] = json!(head);
        prior = head;
    }
    body["head"] = json!(prior);
    let bytes = serde_json::to_vec(&body).unwrap();
    let digest = original_sha256(&bytes);
    (bytes, digest)
}

pub(super) fn check_input_funding() {
    check_perpetual_replay(false);
}

pub(super) fn check_reference_replay() {
    check_perpetual_replay(true);
}

/// Fixed canonical rows exercise Runtime through its public finite replay entry.
fn controlled_market_input() -> (Vec<OnlyBar>, Vec<Value>) {
    let bar_template: Vec<Value> = serde_json::from_str(include_str!(
        "../../../../test-data/crypto-backtest/usdm-contract-bars-v1.json"
    ))
    .unwrap();
    let reference_template = source_row_templates()[0]["facts"][0].clone();
    let bars = (START_MS..END_MS)
        .step_by(MINUTE_MS as usize)
        .map(|open| {
            let mut record = bar_template[0].clone();
            record["trading_day"] = json!("2026-12-01");
            record["bar_start"] = time(open as u64 * 1_000_000);
            record["bar_end"] = time((open + MINUTE_MS) as u64 * 1_000_000);
            record["ts_event"] = record["bar_end"].clone();
            record["ts_init"] = record["bar_end"].clone();
            OnlyBar::from_record(&record).unwrap()
        })
        .collect();
    let rows = (START_MS..=END_MS)
        .step_by(MINUTE_MS as usize)
        .map(|close| {
            let mut record = reference_template.clone();
            let event = close as u64 * 1_000_000;
            record["source"] = json!(SOURCE);
            record["data_version"] = json!(DATA);
            record["source_sequence"] = json!(close / MINUTE_MS);
            record["ts_event"] = time(event);
            reference_row(
                &json!({"facts":[record]}),
                "MARK",
                0,
                event + 1_000_000_000,
                "60000.00",
            )
        })
        .collect();
    (bars, rows)
}

fn source_row_templates() -> Vec<Value> {
    serde_json::from_str(include_str!(
        "../../../../test-data/crypto-backtest/usdm-source-rows.json"
    ))
    .unwrap()
}

fn time(ns: u64) -> Value {
    json!(
        OnlyTimestamp::from_unix_nanos(ns.into())
            .to_datetime_exact()
            .unwrap()
            .to_string()
    )
}

fn controlled_funding_pair(timing: &FundingTiming) -> Value {
    let templates = source_row_templates();
    let mut facts = templates[1]["facts"].as_array().unwrap().clone();
    let raw = json!({"fixture":"controlled settlement","exact_ns":timing.exact_ns(),
        "mark":"60998.32397826","rate":"0.00008935"})
    .to_string();
    let sha = original_sha256(raw.as_bytes());
    let exact = time(timing.exact_ns());
    let visible = time(timing.observed_ns().div_ceil(1000) * 1000);
    facts[0]["fact_id"] = json!("controlled-funding-mark");
    facts[0]["value"] = json!({"schema_version":1,"value":"60998.32397826","precision":8});
    facts[0]["ts_event"] = exact.clone();
    facts[1]["fact_id"] = json!("controlled-funding-rate");
    facts[1]["rate"] = json!("0.00008935");
    facts[1]["funding_time"] = exact;
    for fact in &mut facts {
        fact["ts_init"] = visible.clone();
        fact["data_version"] = json!(DATA);
        fact["source"] = json!(SOURCE);
        fact["source_sequence"] = json!(SLOT_MS / MINUTE_MS);
        fact["provider_evidence_id"] = json!("controlled-funding-row");
        fact["source_record_hash"] = json!(sha);
    }
    json!({"raw":raw,"raw_sha256":sha,"facts":facts,"funding_timing":timing.to_record()})
}

fn check_perpetual_replay(check_reference_versions: bool) {
    let timing = FundingTiming::from_record(&json!({"version":1,"kind":"CONTROLLED_REPLAY",
        "slot_ns":SLOT_MS * 1_000_000,"exact_ns":1_796_140_800_007_000_000u64,
        "cutoff_ns":1_796_140_800_007_000_000u64,"observed_ns":OBSERVED_NS,
        "rule_version":RULE,"before":[],"after":[]}))
    .unwrap();
    let pair = controlled_funding_pair(&timing);
    let (bars, rows) = controlled_market_input();
    let contract_pin = digest(&json!(
        bars.iter()
            .map(OnlyDomainModel::to_record)
            .collect::<Vec<_>>()
    ));
    let source = Source::new(
        &contract_pin,
        &contract_pin,
        &digest(&json!(rows)),
        DATA,
        1,
        bars.len() as u64,
    )
    .unwrap();
    let start = OnlyTimestamp::from_unix_millis(START_MS.into());
    let replay = SingleInstrumentReplay::new(source, bars.clone(), &start).unwrap();
    let calendar = OnlyTradingCalendar::from_record(&json!({"schema_version":1,"calendar_id":{"schema_version":1,"value":"utc-continuous"},
        "venue_id":{"schema_version":1,"value":"BINANCE"},"timezone":{"schema_version":1,"name":"UTC"},
        "sessions":[{"schema_version":1,"name":"regular","opens_at":"00:00:00","closes_at":"00:00:00",
            "session_type":"REGULAR","belongs_to_trading_day_offset":0,"allows_orders":true,"allows_market_data":true}],
        "holidays":[],"weekend_days":[],"session_profile_id":null,"special_schedules":[],"calendar_version":1,"effective_from":null,"effective_to":null})).unwrap();
    let (kernel, registry) = crate::trading::backtest::perpetual_fixture_registry();
    let entry = OpenBeforeSettlement::ENTRY_POINT;
    let close = NamedFactorExpr::compile("close", "$close").unwrap();
    let factors = [FrozenFactor {
        revision: digest(&json!([DATA, "close", "$close"])),
        expression: close,
    }];
    let definition = StrategyDefinition::new(
        StrategySchedule::InstrumentBarClose,
        original_sha256(&registry.artifact_manifest(entry).unwrap()),
        [(
            String::from("close"),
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
    let strategy = registry.load(entry, definition).unwrap();
    let revision = strategy.definition().fingerprint();
    let venue_config = json!({"matching":{"type":"NEXT_BAR_LINEAR_PERPETUAL"}});
    let terminal_at = END_MS * 1_000_000 + 1_000_000_000;
    let clock_steps = [OBSERVED_NS - 1, OBSERVED_NS];
    let input_pin = PerpetualBacktestRequest::input_fingerprint(&replay, terminal_at, &clock_steps);
    let runtime = OnlyAlphaRuntime::new().unwrap();
    let first_cancel = Some("cancel-late-funding-test-order");
    let replay_run =
        |pair: &Value,
         clock_steps: &[u64],
         cancel_id: Option<&str>,
         extra_rows: &[Value],
         consume: &mut dyn FnMut(&TradingEvent, EventOutcome) -> Result<(), Error>| {
            let mut run_rows = rows.clone();
            run_rows.extend_from_slice(extra_rows);
            run_rows.push(pair.clone());
            let configuration =
                configuration(Value::Array(run_rows), kernel, &venue_config, revision);
            let pin =
                PerpetualBacktestRequest::input_fingerprint(&replay, terminal_at, clock_steps);
            let binding = RunBinding::for_callback(
                &configuration,
                kernel,
                &pin,
                revision,
                revision,
                strategy.execution_fingerprint(),
            )
            .unwrap();
            let mut task = runtime
                .backtest_perpetual(PerpetualBacktestRequest {
                    replay: &replay,
                    calendar: &calendar,
                    configuration: &configuration,
                    binding: &binding,
                    strategy: &strategy,
                    factors: &factors,
                    venue_config: &venue_config,
                    terminal_at,
                    clock_steps,
                })
                .unwrap();
            if let Some(cancel_id) = cancel_id {
                let paused = task.run(|event, outcome| {
                    if let EventOutcome::Market(bar) = &outcome
                        && bar.timestamp() == &OnlyTimestamp::from_unix_nanos(LATE_ORDER_NS.into())
                    {
                        assert_eq!(bar.intents().len(), 1);
                        return Err(Error("pause before late fill".into()));
                    }
                    consume(event, outcome)
                });
                assert!(
                    matches!(paused, Err(TradingRunError::Consumption { error, .. }) if error.0 == "pause before late fill")
                );
                let late_admission = task
                    .session()
                    .retained_facts()
                    .iter()
                    .map(|fact| fact.input())
                    .find(|input| input["op"] == "ADMIT" && input["time"] == LATE_ORDER_NS)
                    .unwrap();
                let request = OnlyCancelOrderRequest::from_record(&json!({
                    "schema_version":1,
                    "request_id":{"schema_version":1,"value":cancel_id},
                    "order_id":{"schema_version":1,"value":late_admission["payload"]["order"]},
                    "reason":"cancel late order before matching",
                    "metadata":{}
                }))
                .unwrap();
                task.request_cancel(&request).unwrap();
            }
            assert!(matches!(
                task.run(consume).unwrap(),
                TradingRunState::Drained
            ));
            let (completed, venue) = task.finish().unwrap();
            (completed, venue, configuration)
        };
    let run = |pair: &Value, clock_steps: &[u64], cancel_id: Option<&str>| {
        replay_run(pair, clock_steps, cancel_id, &[], &mut |_, _| Ok(()))
    };
    if check_reference_versions {
        let event_ns = ((SLOT_MS - MINUTE_MS) * 1_000_000) as u64;
        let stamp = |ns| OnlyTimestamp::from_unix_nanos(i128::from(ns).into());
        let at = event_ns + 30_000_000_000;
        let lookup = |ns| {
            let timestamp = stamp(ns).to_datetime_exact().unwrap().to_string();
            rows.iter()
                .find(|row| row["facts"][0]["ts_event"] == timestamp)
                .unwrap()
        };
        let current = lookup(event_ns);
        let older = lookup(event_ns - (MINUTE_MS * 1_000_000) as u64);
        let original_index =
            reference_row(current, "INDEX", 0, event_ns + 1_000_000_000, "60500.00");
        let run_prefix = |extra_rows: &[Value]| {
            let mut visible_bars = Vec::new();
            let (completed, venue, config) = replay_run(
                &pair,
                &clock_steps,
                None,
                extra_rows,
                &mut |event, outcome| {
                    if let (TradingEvent::Market(bar), EventOutcome::Market(outcome)) =
                        (event, outcome)
                        && bar.timestamp() < &stamp(at)
                    {
                        visible_bars.push((
                            bar.timestamp().clone(),
                            bar.cohort()[0].clone(),
                            outcome.values().to_vec(),
                            outcome.intents().to_vec(),
                        ));
                    }
                    Ok(())
                },
            );
            let result = completed.economic_result();
            let prefix_references = completed
                .facts()
                .iter()
                .map(|fact| fact.input())
                .filter(|input| {
                    matches!(input["op"].as_str(), Some("MARK" | "INDEX"))
                        && input["time"].as_u64().unwrap() < at
                })
                .map(|input| (input["time"].clone(), input["payload"]["fact"].clone()))
                .collect::<Vec<_>>();
            let fills = completed
                .facts()
                .iter()
                .map(|fact| fact.input())
                .filter(|input| input["op"] == "FILL" && input["time"].as_u64().unwrap() < at)
                .map(|input| {
                    let fill = &input["payload"]["broker"]["record"]["payload"]["fill"];
                    json!([
                        input["time"],
                        fill["ts_event"],
                        fill["venue_trade_id"],
                        fill["price"],
                        fill["quantity"]
                    ])
                })
                .collect::<Vec<_>>();
            let revisions = completed
                .facts()
                .iter()
                .map(|fact| fact.input())
                .filter(|input| {
                    matches!(input["op"].as_str(), Some("MARK" | "INDEX"))
                        && input["payload"]["fact"]["revision"] == 1
                })
                .map(|input| {
                    (
                        input["time"].as_u64().unwrap(),
                        input["payload"]["fact"].clone(),
                    )
                })
                .collect::<Vec<_>>();
            let equity = result["account_equity_timeline"].as_array().unwrap();
            let valuation_by_reference = |record: &Value| {
                completed
                    .facts()
                    .iter()
                    .map(|fact| fact.input())
                    .find(|input| input["payload"]["fact"] == *record)
                    .is_some_and(|input| {
                        equity
                            .iter()
                            .any(|point| point["provenance"]["upstream_cause"] == digest(input))
                    })
            };
            let (retained, pin) = venue.funding_source_trace().unwrap();
            let cold_read = |body: &Value| {
                verify_finite_backtest_result_with_funding_source(
                    body,
                    completed.account_checkpoint(),
                    config.shared_record(),
                    kernel,
                    &input_pin,
                    0..=terminal_at,
                    FiniteFundingSource {
                        bytes: &retained,
                        expected_digest: &pin,
                        frozen_bar: |sequence| original_bar(&bars, sequence),
                    },
                )
            };
            cold_read(result).unwrap();
            let settled = &completed.state()["execution"]["perpetual"]["funding"];
            let funding_id = pair["facts"][1]["fact_id"].as_str().unwrap();
            assert_eq!(settled[funding_id]["cashflow"]["amount"], "-0.01090040");
            assert_eq!(
                settled[funding_id]["mark_fact_id"],
                pair["facts"][0]["fact_id"]
            );
            if revisions.is_empty() {
                let missing = omit_posting(result, "INDEX");
                assert!(
                    matches!(cold_read(&missing), Err(error) if error.0 == "RESULT_FINITE_REFERENCE_MISSING")
                );
            } else {
                let mut reversed = result.clone();
                let facts = reversed["facts"].as_array_mut().unwrap();
                let mut index_inputs = facts
                    .iter_mut()
                    .filter(|fact| fact["input"]["op"] == "INDEX");
                let original = index_inputs.next().unwrap();
                let revision = index_inputs.next().unwrap();
                assert!(index_inputs.next().is_none());
                for key in ["time", "payload"] {
                    std::mem::swap(&mut original["input"][key], &mut revision["input"][key]);
                }
                for row in [original, revision] {
                    row["transaction"] = json!(format!("ETX-{}", digest(&row["input"])));
                }
                assert!(
                    matches!(cold_read(&reversed), Err(error) if error.0 == "RESULT_FINITE_REFERENCE_ORDER")
                );
            }
            for row in extra_rows {
                let record = &row["facts"][0];
                if record["revision"] == 1 {
                    assert_eq!(
                        valuation_by_reference(record),
                        record["kind"] == "MARK"
                            && record["ts_event"] == current["facts"][0]["ts_event"]
                    );
                }
            }
            ((visible_bars, prefix_references, fills), revisions)
        };
        let (prefix, revisions) = run_prefix(std::slice::from_ref(&original_index));
        assert!(revisions.is_empty());
        assert!(prefix.0.iter().any(|(_, _, values, intents)| {
            values.iter().flatten().any(Option::is_some) && !intents.is_empty()
        }));
        assert!(
            prefix
                .1
                .iter()
                .any(|(_, fact)| fact == &original_index["facts"][0])
        );
        assert!(
            prefix
                .1
                .iter()
                .any(|(_, fact)| fact == &current["facts"][0])
        );
        assert_eq!(prefix.2.len(), 1);
        for (mark, index) in [("60123.45", "60876.54"), ("60765.43", "60234.56")] {
            let mark_revision = reference_row(current, "MARK", 1, at, mark);
            let index_revision = reference_row(current, "INDEX", 1, at + 1_000, index);
            let old_mark_revision = reference_row(older, "MARK", 1, at + 2_000, "60300.00");
            let rows = [
                original_index.clone(),
                index_revision.clone(),
                old_mark_revision.clone(),
                mark_revision.clone(),
            ];
            let (with_suffix, applied) = run_prefix(&rows);
            assert_eq!(with_suffix, prefix);
            assert_eq!(
                applied,
                [
                    (at, mark_revision["facts"][0].clone()),
                    (at + 1_000, index_revision["facts"][0].clone()),
                    (at + 2_000, old_mark_revision["facts"][0].clone())
                ]
            );
        }
        return;
    }
    let (completed, venue, original_configuration) = run(&pair, &clock_steps, first_cancel);
    let posting = completed
        .facts()
        .iter()
        .filter(|fact| fact.input()["op"] == "FUNDING")
        .map(|fact| fact.input())
        .collect::<Vec<_>>();
    let [posting] = posting.as_slice() else {
        panic!("预期准确入账一次");
    };
    assert_eq!(posting["time"], OBSERVED_NS);
    assert_eq!(posting["payload"]["fact"], pair["facts"][1]);
    assert_eq!(posting["payload"]["mark_fact"], pair["facts"][0]);
    let result = completed.economic_result();
    let trade = result["trades"].as_array().unwrap();
    assert_eq!(trade.len(), 1);
    let original_trade = &trade[0]["input"]["payload"]["broker"]["record"];
    assert_eq!(
        original_trade["payload"]["fill"]["quantity"]["value"],
        "0.002"
    );
    let entries = &completed.state()["execution"]["perpetual"]["funding"];
    let id = pair["facts"][1]["fact_id"].as_str().unwrap();
    let expected = "-0.01090040";
    assert_eq!(entries[id]["cashflow"]["amount"], expected);
    let timeline = result["account_equity_timeline"].as_array().unwrap();
    let funding_cause = digest(posting);
    let adjustment = timeline
        .windows(2)
        .find(|points| points[1]["provenance"]["upstream_cause"] == funding_cause)
        .unwrap();
    let cash = |point: &Value| -> OnlyDecimal {
        point["snapshot"]["cash"].as_str().unwrap().parse().unwrap()
    };
    assert_eq!(
        only_subtract(&cash(&adjustment[1]), &cash(&adjustment[0])).unwrap(),
        expected.parse().unwrap()
    );
    let (initial, final_at) = (0, terminal_at);
    let check = |body: &Value,
                 account: &Value,
                 configuration: &RunConfiguration,
                 bytes: &[u8],
                 expected_digest: &str,
                 frozen_bars: &[OnlyBar]| {
        verify_finite_backtest_result_with_funding_source(
            body,
            account,
            configuration.shared_record(),
            kernel,
            &input_pin,
            initial..=final_at,
            FiniteFundingSource {
                bytes,
                expected_digest,
                frozen_bar: |sequence| original_bar(frozen_bars, sequence),
            },
        )
    };
    let (bytes, source_digest) = venue.funding_source_trace().unwrap();
    drop(venue);
    check(
        result,
        completed.account_checkpoint(),
        &original_configuration,
        &bytes,
        &source_digest,
        &bars,
    )
    .unwrap();

    let mut shifted_configuration = original_configuration.record().clone();
    shifted_configuration["perpetual"]["funding_replay"]["sample_start_ns"] =
        json!(START_MS * 1_000_000 + 1);
    let shifted_configuration = RunConfiguration::from_record(shifted_configuration).unwrap();
    let mut shifted_result = result.clone();
    shifted_result["scope"] = shifted_configuration.record().clone();
    shifted_result["manifest"]["configuration"] = json!(shifted_configuration.fingerprint());
    shifted_result["source"]["configuration"] = json!(shifted_configuration.fingerprint());
    shifted_result["reconciliation"]["source"] = shifted_result["source"].clone();
    assert!(matches!(check(
            &shifted_result, completed.account_checkpoint(), &shifted_configuration,
            &bytes, &source_digest, &bars,
        ), Err(error) if error.0 == "RESULT_FINITE_FUNDING_SLOT_WINDOW"));

    // Let the already requested cancel mature before the last Bar so that no
    // original trade, terminal observation or funding frontier needs that Bar.
    let tail_clocks = [OBSERVED_NS - 1, OBSERVED_NS, (LATE_ORDER_NS + 1_000) as u64];
    let (tail_run, tail_venue, tail_configuration) = run(&pair, &tail_clocks, first_cancel);
    let tail_input_pin =
        PerpetualBacktestRequest::input_fingerprint(&replay, terminal_at, &tail_clocks);
    let (tail_bytes, tail_digest) = tail_venue.funding_source_trace().unwrap();
    let read_tail = |body: &Value, bytes: &[u8], expected_digest: &str| {
        verify_finite_backtest_result_with_funding_source(
            body,
            tail_run.account_checkpoint(),
            tail_configuration.shared_record(),
            kernel,
            &tail_input_pin,
            initial..=final_at,
            FiniteFundingSource {
                bytes,
                expected_digest,
                frozen_bar: |sequence| original_bar(&bars, sequence),
            },
        )
    };
    let tail_result = tail_run.economic_result();
    read_tail(tail_result, &tail_bytes, &tail_digest).unwrap();

    let mut shortened: Value = serde_json::from_slice(&tail_bytes).unwrap();
    let steps = shortened["steps"].as_array_mut().unwrap();
    let tail_bar = steps
        .iter()
        .rposition(|step| step["action"]["kind"] == "BAR_REFERENCE")
        .unwrap();
    let removed = steps.remove(tail_bar);
    assert_eq!(removed["action"]["sequence"], bars.len());
    assert_eq!(removed["born"], json!([]));
    let removed_sequence = removed["sequence"].as_u64().unwrap();
    for anchor in shortened["application_order"]["anchors"]
        .as_array_mut()
        .unwrap()
    {
        let position = anchor[0].as_u64().unwrap();
        if position >= removed_sequence {
            anchor[0] = json!(position - 1);
        }
    }
    let (shortened_bytes, shortened_digest) = reseal_source_trace(shortened, &bars, tail_bar);
    let broker_binding = tail_configuration.record()["perpetual"]["execution_source_binding"]
        .as_str()
        .unwrap();
    let shortened_trace = FundingSourceTrace::read(
        &shortened_bytes,
        &shortened_digest,
        broker_binding,
        |sequence| original_bar(&bars, sequence),
    )
    .unwrap();
    assert_eq!(shortened_trace.drain_at_ns(), Some(terminal_at as u64));
    assert_eq!(
        shortened_trace.economic_market_window(),
        (START_MS * 1_000_000) as u64..((END_MS - MINUTE_MS) * 1_000_000) as u64,
    );
    let shortened_result = with_broker_head(tail_result, &json!(shortened_trace.head()));
    assert!(
        matches!(read_tail(&shortened_result, &shortened_bytes, &shortened_digest),
            Err(error) if error.0 == "RESULT_FINITE_FUNDING_SLOT_WINDOW")
    );

    assert!(matches!(verify_finite_backtest_result(
        result,
        completed.account_checkpoint(),
        original_configuration.record(),
        kernel,
        &input_pin,
        initial,
        final_at,
    ), Err(error) if error.0 == "RESULT_FINITE_FUNDING_SOURCE_REQUIRED"));

    // Same frozen Run and original funding prefix. The only host decision
    // after funding is whether to cancel the second order before its fill.
    let (filled, filled_venue, filled_configuration) = run(&pair, &clock_steps, None);
    let filled_result = filled.economic_result();
    let filled_trades = filled_result["trades"].as_array().unwrap();
    assert_eq!(filled_trades.len(), 2);
    assert_eq!(&filled_trades[0], &trade[0]);
    assert!(filled_trades[1]["input"]["time"].as_u64().unwrap() > OBSERVED_NS);
    assert_eq!(
        filled_configuration.record(),
        original_configuration.record()
    );
    assert_eq!(filled_result["run"], result["run"]);
    assert_eq!(
        filled_result["manifest"]["input_pin"],
        result["manifest"]["input_pin"]
    );
    assert_eq!(
        filled_result["source"]["funding_prefixes"],
        result["source"]["funding_prefixes"]
    );
    assert_ne!(
        filled_result["source"]["broker_source_head"],
        result["source"]["broker_source_head"]
    );
    let (filled_bytes, filled_digest) = filled_venue.funding_source_trace().unwrap();
    drop(filled_venue);
    check(
        filled_result,
        filled.account_checkpoint(),
        &original_configuration,
        &filled_bytes,
        &filled_digest,
        &bars,
    )
    .unwrap();

    for (candidate, account, original, trace, pin) in [
        (
            filled_result,
            filled.account_checkpoint(),
            result,
            &bytes,
            &source_digest,
        ),
        (
            result,
            completed.account_checkpoint(),
            filled_result,
            &filled_bytes,
            &filled_digest,
        ),
    ] {
        let wrong = with_broker_head(candidate, &original["source"]["broker_source_head"]);
        let rejected = check(&wrong, account, &original_configuration, trace, pin, &bars);
        assert_eq!(
            rejected.err().as_ref().map(|error| error.0.as_str()),
            Some("RESULT_FINITE_BROKER_RELATION")
        );
    }

    let (cancelled, cancelled_venue, cancelled_configuration) = run(
        &pair,
        &clock_steps,
        Some("cancel-late-funding-test-order-alt"),
    );
    let cancelled_result = cancelled.economic_result();
    let terminal = |result: &Value| {
        let terminals = result["facts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|fact| &fact["input"])
            .filter(|input| input["op"] == "TERMINAL")
            .map(|input| input["payload"]["broker"]["record"].clone())
            .collect::<Vec<_>>();
        assert_eq!(terminals.len(), 1);
        assert_eq!(terminals[0]["kind"], "CANCELLED");
        terminals.into_iter().next().unwrap()
    };
    let original_terminal = terminal(result);
    let alternate_terminal = terminal(cancelled_result);
    let terminal_fact = Fact::decode(&original_terminal).unwrap();
    assert_eq!(
        terminal_fact.identity(),
        Fact::decode(&alternate_terminal).unwrap().identity()
    );
    assert_eq!(original_terminal["ts_init"], alternate_terminal["ts_init"]);
    assert_eq!(original_terminal["payload"], alternate_terminal["payload"]);
    assert_ne!(
        original_terminal["causation"],
        alternate_terminal["causation"]
    );
    assert_eq!(cancelled_result["trades"], result["trades"]);
    assert_eq!(cancelled_result["run"], result["run"]);
    assert_eq!(
        cancelled_result["manifest"]["input_pin"],
        result["manifest"]["input_pin"]
    );
    assert_eq!(
        cancelled_configuration.record(),
        original_configuration.record()
    );
    assert_eq!(
        cancelled_result["source"]["funding_prefixes"],
        result["source"]["funding_prefixes"]
    );
    assert_ne!(
        cancelled_result["source"]["broker_source_head"],
        result["source"]["broker_source_head"]
    );
    let (cancelled_bytes, cancelled_digest) = cancelled_venue.funding_source_trace().unwrap();
    drop(cancelled_venue);
    check(
        cancelled_result,
        cancelled.account_checkpoint(),
        &original_configuration,
        &cancelled_bytes,
        &cancelled_digest,
        &bars,
    )
    .unwrap();

    let cancellations = [
        (
            cancelled_result,
            cancelled.account_checkpoint(),
            result,
            &bytes,
            &source_digest,
        ),
        (
            result,
            completed.account_checkpoint(),
            cancelled_result,
            &cancelled_bytes,
            &cancelled_digest,
        ),
    ];
    let rejections = cancellations.map(|(candidate, account, original, trace, pin)| {
        let wrong = with_broker_head(candidate, &original["source"]["broker_source_head"]);
        check(&wrong, account, &original_configuration, trace, pin, &bars)
            .err()
            .map(|error| error.0)
    });
    assert_eq!(
        rejections.each_ref().map(|error| error.as_deref()),
        [Some("RESULT_FINITE_BROKER_RELATION"); 2],
        "错配撤单双向均应拒绝"
    );

    let check_trace = |bytes: &[u8], pin: &str, expected: &str| {
        let trace: Value = serde_json::from_slice(bytes).unwrap();
        let wrong = with_broker_head(result, &trace["head"]);
        let failure = check(
            &wrong,
            completed.account_checkpoint(),
            &original_configuration,
            bytes,
            pin,
            &bars,
        )
        .err();
        assert_eq!(
            failure.as_ref().map(|error| error.0.as_str()),
            Some(expected)
        );
    };
    let late_accept = result["facts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|fact| &fact["input"])
        .find(|input| input["op"] == "ACCEPT" && input["time"].as_u64().unwrap() > OBSERVED_NS)
        .unwrap();
    for fact in [
        &late_accept["payload"]["broker"]["record"],
        &original_terminal,
    ] {
        let (unpublished, pin) = omit_broker_fact(&bytes, &bars, fact, false);
        check_trace(&unpublished, &pin, "BROKER_SOURCE_OBSERVATION_MISSING");
    }

    let mut late: Value = serde_json::from_slice(&bytes).unwrap();
    let steps = late["steps"].as_array_mut().unwrap();
    let index = steps
        .iter()
        .position(|step| {
            step["action"]["kind"] == "PUBLISHED"
                && step["action"]["identity"] == terminal_fact.identity()
        })
        .unwrap();
    let publication = steps.remove(index);
    steps.push(publication);
    let (published_late, pin) = reseal_source_trace(late, &bars, index);
    check_trace(&published_late, &pin, "RESULT_FINITE_BROKER_RELATION");

    let mut early: Value = serde_json::from_slice(&bytes).unwrap();
    let steps = early["steps"].as_array_mut().unwrap();
    let (index, birth) = steps
        .iter_mut()
        .enumerate()
        .find_map(|(index, step)| {
            let born = step["born"].as_array_mut().unwrap();
            born.iter_mut()
                .find(|item| item["fact"] == original_terminal)
                .map(|birth| (index, birth))
        })
        .unwrap();
    birth["stream_at"] = json!(terminal_at);
    let (published_early, pin) = reseal_source_trace(early, &bars, index);
    check_trace(&published_early, &pin, "BROKER_FUNDING_TRACE_PUBLICATION");

    // Use the original fill from the same frozen venue as a witnessed member
    // of a controlled cutoff millisecond, before or after the position snapshot.
    let trade_digest = digest(original_trade);
    let same_millisecond = original_trade["ts_event"].as_u64().unwrap();
    assert_eq!(
        same_millisecond,
        ((START_MS + 2 * MINUTE_MS) * 1_000_000) as u64
    );
    let mut cutoff_record = timing.to_record();
    cutoff_record["cutoff_ns"] = json!(same_millisecond);
    for (side, amount) in [("before", expected), ("after", "0.00000000")] {
        let mut declared = cutoff_record.clone();
        declared[side] = json!([trade_digest]);
        let timing = FundingTiming::from_record(&declared).unwrap();
        let pair = controlled_funding_pair(&timing);
        let (completed, venue, configuration) = run(&pair, &clock_steps, first_cancel);
        let result: Value =
            serde_json::from_slice(&serde_json::to_vec(completed.economic_result()).unwrap())
                .unwrap();
        let account: Value =
            serde_json::from_slice(&serde_json::to_vec(completed.account_checkpoint()).unwrap())
                .unwrap();
        let trade = &result["trades"][0]["input"]["payload"]["broker"]["record"];
        assert_eq!(trade, original_trade);
        let entries = &completed.state()["execution"]["perpetual"]["funding"];
        assert_eq!(entries[id]["cashflow"]["amount"], amount);
        assert_eq!(
            result["source"]["funding_prefixes"][id],
            entries[id]["origin"]
        );
        let (bytes, source_digest) = venue.funding_source_trace().unwrap();
        drop(venue);
        drop(completed);
        check(
            &result,
            &account,
            &configuration,
            &bytes,
            &source_digest,
            &bars,
        )
        .unwrap();
        if side != "before" {
            continue;
        }

        let verify = |trace: &[u8], pin: &str, frozen_bars: &[OnlyBar]| {
            check(&result, &account, &configuration, trace, pin, frozen_bars)
        };
        assert!(
            matches!(verify(&[], &source_digest, &bars), Err(error) if error.0 == "BROKER_FUNDING_TRACE_MISSING")
        );
        assert!(
            matches!(verify(&bytes, UNRELATED_SHA, &bars), Err(error) if error.0 == "BROKER_FUNDING_TRACE_DIGEST")
        );
        assert!(
            matches!(verify(&bytes, &source_digest, &[]), Err(error) if error.0 == "BROKER_FUNDING_TRACE_BAR")
        );
        for (omit_birth, expected) in [
            (false, "BROKER_SOURCE_OBSERVATION_MISSING"),
            (true, "FUNDING_CUTOFF_ORDER_UNPROVEN"),
        ] {
            let (candidate, repinned) = omit_broker_fact(&bytes, &bars, trade, omit_birth);
            assert!(
                matches!(verify(&candidate, &repinned, &bars), Err(error) if error.0 == expected)
            );
        }
        let (_, other, _) = run(
            &pair,
            &[same_millisecond + 2_000_000, OBSERVED_NS - 1, OBSERVED_NS],
            first_cancel,
        );
        let (other_bytes, other_digest) = other.funding_source_trace().unwrap();
        assert!(
            matches!(verify(&other_bytes, &other_digest, &bars), Err(error) if error.0 == "RESULT_FINITE_FUNDING_PREFIX")
        );

        // Give an otherwise valid trace a different suffix. Keep every source
        // step through the original observation byte-for-byte unchanged.
        let mut alternate: Value = serde_json::from_slice(&bytes).unwrap();
        let steps = alternate["steps"].as_array_mut().unwrap();
        let at = steps
            .iter()
            .position(|step| step["action"] == json!({"kind":"CLOCK","at":OBSERVED_NS}))
            .unwrap()
            + 1;
        steps.insert(at, json!({"schema_version":1,"action":{"kind":"CLOCK","at":OBSERVED_NS+1},"born":[],"protocol":null,"dispatch":null}));
        let (alternate_bytes, alternate_digest) = reseal_source_trace(alternate, &bars, at);
        let binding = configuration.record()["perpetual"]["execution_source_binding"]
            .as_str()
            .unwrap();
        let source =
            FundingSourceTrace::read(&alternate_bytes, &alternate_digest, binding, |sequence| {
                original_bar(&bars, sequence)
            })
            .unwrap();
        let history = source
            .funding_history_at(timing.cutoff(), OBSERVED_NS)
            .unwrap();
        let (closure, members) = history
            .funding_closure_at(binding, timing.cutoff(), OBSERVED_NS)
            .unwrap();
        assert_eq!(
            *closure,
            result["source"]["funding_prefixes"][id]["economic_prefix"]
        );
        assert_eq!(members.values().next(), Some(&trade_digest));
        assert_ne!(result["source"]["broker_source_head"], source.head());
        assert!(
            matches!(verify(&alternate_bytes, &alternate_digest, &bars), Err(error) if error.0 == "RESULT_FINITE_FUNDING_TRACE_HEAD")
        );

        let mut wrong = result.clone();
        wrong["source"]["funding_prefixes"][id]["economic_prefix"]["hash"] = json!(UNRELATED_SHA);
        wrong["reconciliation"]["source"] = wrong["source"].clone();
        assert!(
            matches!(check(&wrong, &account, &configuration, &bytes, &source_digest, &bars),
            Err(error) if error.0 == "RESULT_FINITE_FUNDING_PREFIX")
        );
        for (operation, expected) in [
            ("FUNDING", "RESULT_FINITE_FUNDING_SLOT_MISSING"),
            ("FILL", "RESULT_FINITE_FUNDING_TRADE_MISSING"),
        ] {
            let candidate = omit_posting(&result, operation);
            let failure = check(
                &candidate,
                &account,
                &configuration,
                &bytes,
                &source_digest,
                &bars,
            )
            .err();
            assert_eq!(
                failure.as_ref().map(|error| error.0.as_str()),
                Some(expected),
                "缺少 {operation} 时必须优先报告原证错配"
            );
            if operation == "FUNDING" {
                assert!(
                    matches!(verify_finite_backtest_result(&candidate, &account, configuration.record(), kernel, &input_pin, initial, final_at),
                    Err(error) if error.0 == "RESULT_FINITE_FUNDING_SOURCE_REQUIRED")
                );
            }
        }
    }
}
