use crate::{
    CompletedSession, EventOutcome, ExecutionPort, NamedFactorExpr, OnlyAlphaRuntime, RunBinding,
    RunConfiguration, TradingEvent, TradingRunState,
    session::fingerprint,
    trading::{
        backtest::{
            MinuteReplay, PagedMinuteReplay, PerpetualBacktestRequest, PerpetualBacktestTask,
            SingleInstrumentReplay, Source,
        },
        callback::FrozenFactor,
    },
};
use onlyalpha_broker::{Fact, Scope};
use onlyalpha_broker_virtual::{CompletedMemoryVenue, VirtualBroker};
use onlyalpha_domain::{
    base::OnlyDomainModel,
    calendar::OnlyTradingCalendar,
    enums::{OnlyOrderSide, OnlyTimeInForce},
    market::OnlyBar,
    market_rules::OnlyStaticLimitRules,
    time::OnlyTimestamp,
    trading::{
        OnlyCloseScope, OnlyExecutionIntent, OnlyExposureConstraint, OnlyPositionEffect,
        OnlyPositionMode, OnlyPositionSide,
    },
    value::{OnlyCurrency, OnlyMoney},
};
use onlyalpha_execution::{Error, digest};
use onlyalpha_strategy::{
    callback::{
        CallbackStrategy, InstrumentContext, InstrumentDecision, InstrumentStrategy,
        NativeInstrumentEntry, NativeInstrumentRegistry, NativeInstrumentStrategy,
        StrategyParameter, StrategyResult, StrategySchedule,
    },
    definition::{FactorBinding, StrategyDefinition},
};
use serde_json::{Value, json};
use std::sync::OnceLock;

const BOUNDARY: u64 = 1_788_249_600_000_000_000;
const MINUTE: u64 = 60_000_000_000;
const MICROSECOND: u64 = 1_000;

#[path = "usdm_public_backtest.rs"]
mod usdm_public_backtest;

fn fixture_record() -> Value {
    serde_json::from_str(include_str!(
        "../../../../test-data/execution/linear-perpetual.json"
    ))
    .unwrap()
}

fn stamp(at: u64) -> OnlyTimestamp {
    OnlyTimestamp::from_unix_nanos(at.into())
}

fn utc(at: u64) -> String {
    stamp(at).to_datetime_exact().unwrap().to_string()
}

fn bar(close_at: u64, price: &str) -> OnlyBar {
    let mut record = fixture_record()["venue_bar"].clone();
    for field in ["open", "high", "low", "close"] {
        record[field]["value"] = json!(price);
    }
    record["bar_start"] = json!(utc(close_at - MINUTE));
    record["bar_end"] = json!(utc(close_at));
    record["ts_event"] = record["bar_end"].clone();
    record["ts_init"] = record["bar_end"].clone();
    record["trading_day"] = json!("2026-09-01");
    OnlyBar::from_record(&record).unwrap()
}

fn reference_rows(funding_rate: &str, funding_visible: u64) -> Value {
    let fixture = fixture_record();
    let mut opening_mark = fixture["inputs"][0]["payload"]["fact"].clone();
    opening_mark["value"]["value"] = json!("100.00");
    let opening_raw = json!({"at":opening_mark["ts_event"], "price":"100.00"}).to_string();
    json!([
        {"raw_sha256":digest(opening_raw.as_bytes()),"raw":opening_raw,"facts":[opening_mark]},
        funding_row(BOUNDARY, funding_visible, "110.00", funding_rate, 50)
    ])
}

fn funding_row(
    boundary: u64,
    funding_visible: u64,
    mark_price: &str,
    funding_rate: &str,
    sequence: u64,
) -> Value {
    let fixture = fixture_record();
    let mut boundary_mark = fixture["inputs"][5]["payload"]["fact"].clone();
    let mut funding = fixture["inputs"][6]["payload"]["fact"].clone();
    boundary_mark["value"]["value"] = json!(mark_price);
    boundary_mark["ts_event"] = json!(utc(boundary));
    funding["funding_time"] = boundary_mark["ts_event"].clone();
    boundary_mark["ts_init"] = json!(utc(funding_visible));
    funding["ts_init"] = boundary_mark["ts_init"].clone();
    boundary_mark["fact_id"] = json!(format!("mark-{sequence}"));
    funding["fact_id"] = json!(format!("funding-{sequence}"));
    for fact in [&mut boundary_mark, &mut funding] {
        fact["source_sequence"] = json!(sequence);
        fact["provider_evidence_id"] = json!(format!("source-row-{sequence}"));
    }
    funding["rate"] = json!(funding_rate);
    let funding_raw =
        json!({"at":boundary_mark["ts_event"], "price":mark_price, "rate":funding_rate})
            .to_string();
    let funding_sha = digest(funding_raw.as_bytes());
    boundary_mark["source_record_hash"] = json!(funding_sha);
    funding["source_record_hash"] = json!(funding_sha);
    json!({"raw_sha256":funding_sha,"raw":funding_raw,"facts":[boundary_mark,funding]})
}

fn controlled_funding_row(slot: u64, exact: u64, observed: u64, sequence: u64) -> Value {
    let mut row = funding_row(
        exact,
        observed.div_ceil(MICROSECOND) * MICROSECOND,
        "125.00",
        "0.004",
        sequence,
    );
    row["funding_timing"] = json!({"version":1,"kind":"CONTROLLED_REPLAY",
        "slot_ns":slot,"exact_ns":exact,"cutoff_ns":exact,"observed_ns":observed,
        "rule_version":"offline-v1","before":[],"after":[]});
    row
}

struct OrderStep<'a> {
    at: u64,
    side: OnlyPositionSide,
    effect: OnlyPositionEffect,
    quantity: &'a str,
    limit: &'a str,
}

struct Scripted<const ALTERNATE: bool>;

impl<const ALTERNATE: bool> InstrumentStrategy for Scripted<ALTERNATE> {
    const ENTRY_POINT: &'static str = if ALTERNATE {
        "perpetual_alternate"
    } else {
        "perpetual"
    };
    const INSTANCE: Self = Self;
    const FACTORS: &'static [&'static str] = &["close"];

    fn on_bar(&self, ctx: &InstrumentContext<'_>) -> StrategyResult<InstrumentDecision> {
        assert!(
            !ALTERNATE,
            "substituted entry must be refused before callback"
        );
        let at = ctx.time.as_of.unix_nanos().to_string();
        assert!(ctx.factors.get("close")?.is_some());
        let Some(StrategyParameter::Integer(code)) = ctx.params.get(&format!("action_{at}")) else {
            return InstrumentDecision::hold("wait for the planned bar");
        };
        let (side, position, effect, constraint) = match code {
            1 => (
                OnlyOrderSide::Buy,
                OnlyPositionSide::Long,
                OnlyPositionEffect::Open,
                OnlyExposureConstraint::None,
            ),
            2 => (
                OnlyOrderSide::Sell,
                OnlyPositionSide::Short,
                OnlyPositionEffect::Open,
                OnlyExposureConstraint::None,
            ),
            3 => (
                OnlyOrderSide::Sell,
                OnlyPositionSide::Long,
                OnlyPositionEffect::Close,
                OnlyExposureConstraint::ReduceOnly,
            ),
            4 => (
                OnlyOrderSide::Buy,
                OnlyPositionSide::Short,
                OnlyPositionEffect::Close,
                OnlyExposureConstraint::ReduceOnly,
            ),
            _ => panic!("unexpected fixture action"),
        };
        let decimal = |name: &str| match &ctx.params[&format!("{name}_{at}")] {
            StrategyParameter::Decimal(decimal) => decimal.clone(),
            _ => panic!("unexpected fixture value"),
        };
        if let Some(StrategyParameter::Decimal(expected)) =
            ctx.params.get(&format!("expected_position_{at}"))
        {
            let applied = ctx.position.expect("strategy must see the applied trade");
            assert_eq!(applied.side(), position);
            assert_eq!(applied.quantity(), expected);
        }
        let execution = OnlyExecutionIntent::new(
            side,
            position,
            effect,
            OnlyCloseScope::Any,
            constraint,
            OnlyPositionMode::Netting,
        )?;
        InstrumentDecision::contract_order(onlyalpha_domain::strategy::OrderIntent::contract_limit(
            ctx.instrument.clone(),
            execution,
            decimal("quantity"),
            decimal("limit"),
            OnlyTimeInForce::Gtc,
            if *code == 3 && ctx.params.contains_key("signal_cooldown_bars") {
                // 作者自报止盈，但宿主没有配置止盈。实际退出仍须使用信号冷却。
                "take-profit"
            } else {
                "scripted contract order"
            },
        )?)
    }
}

struct BacktestFixture {
    replay: SingleInstrumentReplay,
    calendar: OnlyTradingCalendar,
    configuration: RunConfiguration,
    binding: RunBinding,
    strategy: NativeInstrumentStrategy,
    factors: Vec<FrozenFactor>,
    venue_config: Value,
    terminal_at: i64,
    clock_steps: Vec<u64>,
}

struct FixtureEconomics<'a> {
    signal_cooldown_bars: Option<i64>,
    loss_size_bps: Option<i64>,
    multiplier: &'a str,
    opening_fee: &'a str,
    expected_positions: &'a [(u64, &'a str)],
    margin_segments: Option<Value>,
    funding_offset_seconds: u64,
    terminal_at: Option<i64>,
    sample_start: Option<u64>,
    funding_rule_segments: Option<Value>,
}

impl Default for FixtureEconomics<'_> {
    fn default() -> Self {
        Self {
            signal_cooldown_bars: None,
            loss_size_bps: None,
            multiplier: "0.5",
            opening_fee: "0.05",
            expected_positions: &[],
            margin_segments: None,
            funding_offset_seconds: 0,
            terminal_at: None,
            sample_start: None,
            funding_rule_segments: None,
        }
    }
}

fn venue_config() -> Value {
    json!({"matching":{"type":"NEXT_BAR_LINEAR_PERPETUAL"}})
}

fn synthetic_source(rows: usize) -> Source {
    Source::new(
        &"b".repeat(64),
        &"c".repeat(64),
        &"d".repeat(64),
        "synthetic-v1",
        1,
        rows as u64,
    )
    .unwrap()
}

pub(crate) fn perpetual_fixture_registry() -> &'static (String, &'static NativeInstrumentRegistry) {
    static REGISTRY: OnceLock<(String, &'static NativeInstrumentRegistry)> = OnceLock::new();
    static ENTRIES: [NativeInstrumentEntry; 3] = [
        NativeInstrumentEntry::of::<Scripted<false>>(),
        NativeInstrumentEntry::of::<Scripted<true>>(),
        crate::tests::CONTROLLED_FUNDING_ENTRY,
    ];
    REGISTRY.get_or_init(|| {
        let executable = digest(&std::fs::read(std::env::current_exe().unwrap()).unwrap());
        let registry = NativeInstrumentRegistry::install(&executable, &ENTRIES).unwrap();
        (executable, registry)
    })
}

fn registry() -> &'static NativeInstrumentRegistry {
    perpetual_fixture_registry().1
}

fn calendar() -> OnlyTradingCalendar {
    OnlyTradingCalendar::from_record(&json!({
        "schema_version":1,"calendar_id":{"schema_version":1,"value":"perpetual"},
        "venue_id":{"schema_version":1,"value":"TST"},
        "timezone":{"schema_version":1,"name":"UTC"},
        "sessions":[{"schema_version":1,"name":"regular","opens_at":"00:00:00","closes_at":"00:00:00",
            "session_type":"REGULAR","belongs_to_trading_day_offset":0,"allows_orders":true,"allows_market_data":true}],
        "holidays":[],"weekend_days":[],"session_profile_id":null,"special_schedules":[],
        "calendar_version":1,"effective_from":null,"effective_to":null
    }))
    .unwrap()
}

impl BacktestFixture {
    fn new(
        bars: Vec<OnlyBar>,
        orders: &[OrderStep<'_>],
        rows: Value,
        venue_config: Value,
        clock_steps: Vec<u64>,
    ) -> Self {
        Self::with_economics(
            bars,
            orders,
            rows,
            venue_config,
            clock_steps,
            FixtureEconomics::default(),
        )
    }

    fn with_economics(
        bars: Vec<OnlyBar>,
        orders: &[OrderStep<'_>],
        rows: Value,
        venue_config: Value,
        clock_steps: Vec<u64>,
        economics: FixtureEconomics<'_>,
    ) -> Self {
        let kernel = "a".repeat(64);
        let first_start = OnlyTimestamp::from_datetime(*bars[0].bar_start());
        let start = economics
            .sample_start
            .map(|start| OnlyTimestamp::from_unix_nanos(start.into()))
            .unwrap_or(first_start);
        let sample_end = OnlyTimestamp::from_datetime(*bars.last().unwrap().bar_end());
        let end = OnlyTimestamp::from_datetime(*bars.last().unwrap().ts_init());
        let terminal_at = economics
            .terminal_at
            .unwrap_or_else(|| i64::try_from(end.unix_nanos()).unwrap() + 1_000);
        let source = synthetic_source(bars.len());
        let replay = SingleInstrumentReplay::new(source, bars, &start).unwrap();
        let calendar = calendar();
        let factors = vec![FrozenFactor {
            revision: "e".repeat(64),
            expression: NamedFactorExpr::compile("close", "$close").unwrap(),
        }];
        let entry = Scripted::<false>::ENTRY_POINT;
        let mut parameters = std::collections::BTreeMap::new();
        if let Some(n) = economics.signal_cooldown_bars {
            parameters.insert("signal_cooldown_bars".into(), StrategyParameter::Integer(n));
        }
        if let Some(bps) = economics.loss_size_bps {
            parameters.insert("loss_size_after".into(), StrategyParameter::Integer(1));
            parameters.insert("loss_size_bps".into(), StrategyParameter::Integer(bps));
        }
        for order in orders {
            let code = match (order.side, order.effect) {
                (OnlyPositionSide::Long, OnlyPositionEffect::Open) => 1,
                (OnlyPositionSide::Short, OnlyPositionEffect::Open) => 2,
                (OnlyPositionSide::Long, OnlyPositionEffect::Close) => 3,
                (OnlyPositionSide::Short, OnlyPositionEffect::Close) => 4,
                _ => panic!("unexpected fixture action"),
            };
            parameters.insert(
                format!("action_{}", order.at),
                StrategyParameter::Integer(code),
            );
            parameters.insert(
                format!("quantity_{}", order.at),
                StrategyParameter::Decimal(order.quantity.parse().unwrap()),
            );
            parameters.insert(
                format!("limit_{}", order.at),
                StrategyParameter::Decimal(order.limit.parse().unwrap()),
            );
        }
        for (at, quantity) in economics.expected_positions {
            parameters.insert(
                format!("expected_position_{at}"),
                StrategyParameter::Decimal(quantity.parse().unwrap()),
            );
        }
        let definition = StrategyDefinition::new(
            StrategySchedule::InstrumentBarClose,
            digest(&registry().artifact_manifest(entry).unwrap()),
            [(
                "close".into(),
                FactorBinding {
                    revision: factors[0].revision.clone(),
                    expression_sha256: factors[0].expression_sha256(),
                },
            )]
            .into(),
            parameters,
            replay.strategy_input(&calendar).unwrap(),
        )
        .unwrap();
        let strategy = registry().load(entry, definition).unwrap();
        let fixture = fixture_record();
        let mut config = fixture["config"].clone();
        let scope =
            Scope::decode(&fixture["inputs"][3]["payload"]["broker"]["record"]["scope"]).unwrap();
        let currency =
            json!({"schema_version":1,"code":"USDT","precision":8,"currency_type":"CRYPTO"});
        let cash = OnlyMoney::new(
            "100.00000000".parse().unwrap(),
            OnlyCurrency::from_record(&currency).unwrap(),
        )
        .unwrap();
        let venue = VirtualBroker::new(scope, &kernel, cash, &venue_config).unwrap();
        config["initial_cash"] = json!("100.00000000");
        config["capitals"]["cluster"] = json!("100.00000000");
        config["profiles"]["cluster"]["revision"] = json!(strategy.definition().fingerprint());
        config["currency"] = currency.clone();
        config["instruments"][0]["multiplier"] = json!(economics.multiplier);
        let terms = &mut config["perpetual"];
        terms["currency"] = currency;
        terms["multiplier"] = json!(economics.multiplier);
        if let Some(segments) = economics.margin_segments {
            terms["margin_segments"] = segments;
        } else {
            terms["margin_segments"][0]["initial_slope"] = json!("0.2");
            terms["margin_segments"][0]["maintenance_slope"] = json!("0.1");
        }
        for schedule in terms["fee_catalog"]["schedules"].as_array_mut().unwrap() {
            schedule["scope"]["currency"] = json!("USDT");
            let rules = schedule["rules"].as_array_mut().unwrap();
            if let Some(taker) = rules.iter_mut().find(|rule| rule["id"] == "taker") {
                taker["terms"][0] = json!({"kind":"RATE","basis":"CONTRACTS","amount":"0.05"});
                if economics.opening_fee != "0.05" {
                    let mut open_taker = taker.clone();
                    taker["offset"] = json!("CLOSE");
                    open_taker["id"] = json!("taker-open");
                    open_taker["offset"] = json!("OPEN");
                    open_taker["terms"][0]["amount"] = json!(economics.opening_fee);
                    rules.push(open_taker);
                }
            }
        }
        let mut policy: Value =
            serde_json::from_str(terms["compiled_policy_json"].as_str().unwrap()).unwrap();
        policy["settlement_currency"] = json!("USDT");
        policy["contract_multiplier"] = json!(economics.multiplier);
        policy["margin_segments"] = terms["margin_segments"].clone();
        terms["funding_schedule"]["boundary_offset_seconds"] =
            json!(economics.funding_offset_seconds);
        policy["funding_schedule"]["boundary_offset_seconds"] =
            json!(economics.funding_offset_seconds);
        let policy_body = policy.to_string();
        let policy_sha = digest(policy_body.as_bytes());
        let rules =
            OnlyStaticLimitRules::from_compiled_policy_json(&policy_body, &policy_sha).unwrap();
        terms["compiled_policy_json"] = json!(policy_body);
        terms["policy_fingerprint"] = json!(policy_sha);
        terms["limit_rules"] = rules.to_record();
        terms["limit_rules_fingerprint"] = json!(rules.content_fingerprint());
        terms["source_cut_sha256"] = json!(fingerprint(&rows));
        if rows
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row.get("funding_timing").is_some())
            || economics.funding_rule_segments.is_some()
        {
            let start = u64::try_from(start.unix_nanos()).unwrap();
            let end = u64::try_from(sample_end.unix_nanos()).unwrap();
            let segments = economics.funding_rule_segments.unwrap_or_else(|| {
                json!([
                    {"start_ns":start,"end_ns":end,"schedule":terms["funding_schedule"]}
                ])
            });
            terms["funding_replay"] = json!({
                "sample_start_ns":start, "sample_end_ns":end, "rule_segments":segments,
            });
        }
        terms["source_rows"] = rows;
        terms["execution_source_binding"] = json!(onlyalpha_broker::digest(venue.source_binding()));
        let configuration = RunConfiguration::from_record(config).unwrap();
        let input_pin =
            PerpetualBacktestRequest::input_fingerprint(&replay, terminal_at, &clock_steps);
        let revision = strategy.definition().fingerprint();
        let binding = RunBinding::for_callback(
            &configuration,
            &kernel,
            &input_pin,
            revision,
            revision,
            strategy.execution_fingerprint(),
        )
        .unwrap();
        Self {
            replay,
            calendar,
            configuration,
            binding,
            strategy,
            factors,
            venue_config,
            terminal_at,
            clock_steps,
        }
    }

    fn request(&self) -> PerpetualBacktestRequest<'_> {
        PerpetualBacktestRequest {
            replay: &self.replay,
            calendar: &self.calendar,
            configuration: &self.configuration,
            binding: &self.binding,
            strategy: &self.strategy,
            factors: &self.factors,
            venue_config: &self.venue_config,
            terminal_at: self.terminal_at,
            clock_steps: &self.clock_steps,
        }
    }

    fn run(&self) -> CompletedSession {
        self.run_observing(|_, _| Ok(()))
    }

    fn run_observing(
        &self,
        on_event: impl FnMut(&TradingEvent, EventOutcome) -> Result<(), Error>,
    ) -> CompletedSession {
        self.run_with_venue(on_event).0
    }

    fn run_with_venue(
        &self,
        on_event: impl FnMut(&TradingEvent, EventOutcome) -> Result<(), Error>,
    ) -> (CompletedSession, CompletedMemoryVenue) {
        let runtime = OnlyAlphaRuntime::new().unwrap();
        let mut task = runtime.backtest_perpetual(self.request()).unwrap();
        assert!(matches!(
            task.run(on_event).unwrap(),
            TradingRunState::Drained
        ));
        task.finish().unwrap()
    }

    fn read_funded_result(
        &self,
        result: &Value,
        checkpoint: &Value,
        venue: &CompletedMemoryVenue,
    ) -> Result<onlyalpha_execution::VerifiedFiniteBacktestResult, Error> {
        self.read_funded_result_until(result, checkpoint, venue, self.terminal_at)
    }

    fn read_funded_result_until(
        &self,
        result: &Value,
        checkpoint: &Value,
        venue: &CompletedMemoryVenue,
        terminal_at: i64,
    ) -> Result<onlyalpha_execution::VerifiedFiniteBacktestResult, Error> {
        let (bytes, expected_digest) = venue.funding_source_trace().unwrap();
        self.read_funded_trace(result, checkpoint, terminal_at, &bytes, &expected_digest)
    }

    fn read_funded_trace(
        &self,
        result: &Value,
        checkpoint: &Value,
        terminal_at: i64,
        bytes: &[u8],
        expected_digest: &str,
    ) -> Result<onlyalpha_execution::VerifiedFiniteBacktestResult, Error> {
        let frozen_bar = |sequence: u64| {
            sequence
                .checked_sub(1)
                .and_then(|index| self.replay.inputs.records().get(index as usize))
                .map(|input| input.bar())
        };
        onlyalpha_execution::verify_finite_backtest_result_with_funding_source(
            result,
            checkpoint,
            self.configuration.shared_record(),
            self.binding.record()["kernel_artifact"].as_str().unwrap(),
            self.binding.record()["input_pin"].as_str().unwrap(),
            0..=terminal_at,
            onlyalpha_execution::FiniteFundingSource {
                bytes,
                expected_digest,
                frozen_bar,
            },
        )
    }
}

fn finish(task: PerpetualBacktestTask<'_>) -> CompletedSession {
    task.finish().unwrap().0
}

fn golden_fixture(side: OnlyPositionSide, clocks: Vec<u64>) -> BacktestFixture {
    let bars = ["100.00", "100.00", "110.00", "120.00", "90.00"]
        .into_iter()
        .enumerate()
        .map(|(row, price)| bar(BOUNDARY - MINUTE + row as u64 * MINUTE, price))
        .collect();
    let orders = [
        OrderStep {
            at: BOUNDARY - MINUTE,
            side,
            effect: OnlyPositionEffect::Open,
            quantity: "2",
            limit: "100",
        },
        OrderStep {
            at: BOUNDARY + MINUTE,
            side,
            effect: OnlyPositionEffect::Close,
            quantity: "1",
            limit: "120",
        },
        OrderStep {
            at: BOUNDARY + 2 * MINUTE,
            side,
            effect: OnlyPositionEffect::Close,
            quantity: "1",
            limit: "90",
        },
    ];
    BacktestFixture::with_economics(
        bars,
        &orders,
        reference_rows("0.001", BOUNDARY),
        venue_config(),
        clocks,
        FixtureEconomics {
            expected_positions: &[(BOUNDARY + MINUTE, "2"), (BOUNDARY + 2 * MINUTE, "1")],
            ..FixtureEconomics::default()
        },
    )
}

fn trade_facts(result: &CompletedSession) -> Vec<&Value> {
    result
        .facts()
        .iter()
        .filter(|fact| fact.input()["op"] == "FILL")
        .map(|fact| &fact.input()["payload"]["broker"]["record"]["payload"]["fill"])
        .collect()
}

#[test]
fn paged_minute_replay_shares_original_bars_and_preserves_funded_results() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let fixture = golden_fixture(OnlyPositionSide::Long, vec![BOUNDARY + MICROSECOND]);
    let bars = fixture
        .replay
        .inputs()
        .records()
        .iter()
        .map(|input| input.bar().clone())
        .collect::<Vec<_>>();
    let start = stamp(BOUNDARY - 2 * MINUTE);
    let end = stamp(BOUNDARY + 3 * MINUTE);
    let source = synthetic_source(bars.len());
    let flat =
        SingleInstrumentReplay::new_for_window(source.clone(), bars.clone(), &start, &end).unwrap();
    let reads = Arc::new(AtomicUsize::new(0));
    let calls = Arc::clone(&reads);
    let fail_read = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let fail = Arc::clone(&fail_read);
    let paged = PagedMinuteReplay::try_for_window(
        source,
        move |page| {
            assert_eq!(page, 0);
            calls.fetch_add(1, Ordering::Relaxed);
            assert!(!fail.load(Ordering::Relaxed), "simulated BAR loader panic");
            Ok(bars.clone())
        },
        &start,
        &end,
    )
    .unwrap();
    let pin = |input: &dyn MinuteReplay| {
        PerpetualBacktestRequest::input_fingerprint(
            input,
            fixture.terminal_at,
            &fixture.clock_steps,
        )
    };
    assert_eq!(pin(&flat), pin(&paged));
    let revision = fixture.strategy.definition().fingerprint();
    let binding = RunBinding::for_callback(
        &fixture.configuration,
        fixture.binding.record()["kernel_artifact"]
            .as_str()
            .unwrap(),
        &pin(&flat),
        revision,
        revision,
        fixture.strategy.execution_fingerprint(),
    )
    .unwrap();
    let run = |replay: &dyn MinuteReplay| {
        use onlyalpha_domain::strategy::ReadonlyAccountState;
        use onlyalpha_strategy::callback::{OpenOrder, StrategyFactors};
        let runtime = OnlyAlphaRuntime::new().unwrap();
        let mut request = fixture.request();
        request.replay = replay;
        request.binding = &binding;
        let next = AtomicUsize::new(0);
        let observe = |_: &StrategyFactors,
                       account: &ReadonlyAccountState,
                       _: &[OpenOrder],
                       _: &InstrumentDecision,
                       identity: &str| {
            let row = next.fetch_add(1, Ordering::Relaxed);
            let original = &flat.inputs().records()[row];
            assert_eq!(account.timestamp().unix_nanos(), &original.visible_ns());
            assert_eq!(identity, original.identity());
            Ok(())
        };
        let task = runtime
            .backtest_perpetual_observed(request, &observe)
            .unwrap();
        task.with_page_prefetch(|mut task| {
            assert!(matches!(
                task.run(|_, _| Ok(())).unwrap(),
                TradingRunState::Drained
            ));
            assert_eq!(next.load(Ordering::Relaxed), flat.len());
            task.finish().unwrap()
        })
        .unwrap()
    };
    let (full, original) = run(&flat);
    let (actual, venue) = run(&paged);
    // 冻结一次，运行一次。事件端口、券商与观察者共用当前页。
    assert_eq!(reads.load(Ordering::Relaxed), 2);
    assert_eq!(trade_facts(&actual).len(), 3);
    assert_eq!(
        actual.economic_result()["final_account"]["cash"],
        "104.69000000"
    );
    assert_eq!(actual.economic_result(), full.economic_result());
    assert_eq!(actual.account_checkpoint(), full.account_checkpoint());
    assert_eq!(actual.equity_points(), full.equity_points());
    let (bytes, digest) = venue.funding_source_trace().unwrap();
    assert_eq!(
        original.funding_source_trace().unwrap(),
        (bytes.clone(), digest.clone())
    );
    let mut cursor = paged.cursor();
    onlyalpha_broker::source_recovery::FundingSourceTrace::read(
        &bytes,
        &digest,
        fixture.configuration.record()["perpetual"]["execution_source_binding"]
            .as_str()
            .unwrap(),
        |seq| {
            Some(
                cursor
                    .get(usize::try_from(seq.checked_sub(1)?).ok()?)
                    .ok()?
                    .bar()
                    .clone(),
            )
        },
    )
    .unwrap();
    assert_eq!(reads.load(Ordering::Relaxed), 3);

    // 新任务重开冻结原件时读者崩溃。即使调用者只关心提前结束，
    // 外层也必须等读者退出，不能交付一个貌似成功的值。
    fail_read.store(true, Ordering::Relaxed);
    let mut request = fixture.request();
    request.replay = &paged;
    request.binding = &binding;
    let failed = OnlyAlphaRuntime::new()
        .unwrap()
        .backtest_perpetual(request)
        .unwrap()
        .with_page_prefetch(|mut task| {
            assert!(task.run(|_, _| Ok(())).is_err());
        });
    assert_eq!(
        failed.unwrap_err().0,
        "BACKTEST_REPLAY_MINUTE_PREFETCH_WORKER"
    );
    assert_eq!(reads.load(Ordering::Relaxed), 4);
}

fn controlled_two_page_bars() -> Vec<OnlyBar> {
    let mut template = bar(BOUNDARY, "100.00").to_record();
    let mut bars = Vec::new();
    for row in 0..1441 {
        let opening = BOUNDARY + row * MINUTE;
        template["bar_start"] = json!(utc(opening));
        for key in ["bar_end", "ts_event", "ts_init"] {
            template[key] = json!(utc(opening + MINUTE));
        }
        bars.push(OnlyBar::from_record(&template).unwrap());
    }
    bars
}

#[test]
fn minute_prefetch_delivers_each_verified_page_or_first_failure_at_its_boundary() {
    use super::SharedMinuteCursor;
    use std::sync::{Mutex, mpsc};
    fn send_sync<T: Send + Sync>() {}
    send_sync::<crate::trading::backtest::MinuteReplayCursor<'_>>();
    let mut first = controlled_two_page_bars();
    let tail = Mutex::new(Ok::<_, Error>(first.pop().unwrap()));
    let (opened, pages) = mpsc::channel();
    let replay = PagedMinuteReplay::try_for_window(
        synthetic_source(1441),
        |page| {
            opened.send(page).unwrap();
            match page {
                0 => Ok(first.clone()),
                1 => tail.lock().unwrap().clone().map(|bar| vec![bar]),
                _ => panic!("past the last page"),
            }
        },
        &stamp(BOUNDARY),
        &stamp(BOUNDARY + 1441 * MINUTE),
    )
    .unwrap();
    assert_eq!(pages.try_iter().collect::<Vec<_>>(), [0, 1]);
    let check = |expected: Option<&str>| {
        std::thread::scope(|scope| {
            let bars = SharedMinuteCursor::new(&replay, true);
            let worker = bars.prefetch(scope).unwrap();
            assert!(bars.prefetch(scope).is_err());
            assert!(bars.current_identity(0).is_err());
            assert_eq!(bars.with_row(0, |row| Ok(row.sequence())).unwrap(), 1);
            // 等待下一页确实已开始读取。即使其原件失败，当前页也仍可完整交付。
            assert_eq!(pages.recv().unwrap(), 0);
            assert_eq!(pages.recv().unwrap(), 1);
            assert!(bars.current_identity(1440).is_err());
            let current = bars.with_row(1439, |row| Ok(row.identity())).unwrap();
            assert_eq!(bars.current_identity(1439).unwrap(), current);
            if let Some(expected) = expected {
                for _ in 0..2 {
                    assert_eq!(bars.with_row(1440, |_| Ok(())).unwrap_err().0, expected);
                }
                assert!(bars.current_identity(1440).is_err());
            } else {
                let last = bars.with_row(1440, |row| Ok(row.identity())).unwrap();
                assert_eq!(bars.current_identity(1440).unwrap(), last);
                assert!(bars.current_identity(1439).is_err());
            }
            worker.join().unwrap();
            assert!(pages.try_recv().is_err());
        })
    };
    check(None);
    *tail.lock().unwrap() = Ok(bar(BOUNDARY + 1441 * MINUTE, "99.00"));
    check(Some("BACKTEST_REPLAY_MINUTE_PAGE_IDENTITY"));
    *tail.lock().unwrap() = Err(Error("CONTROLLED_READ_ERROR".into()));
    check(Some("CONTROLLED_READ_ERROR"));
}

#[test]
fn minute_prefetch_stops_when_the_task_drops_before_accepting_a_page() {
    use super::SharedMinuteCursor;
    use std::sync::mpsc;
    let (opened, pages) = mpsc::channel();
    let replay = PagedMinuteReplay::try_for_window(
        synthetic_source(1),
        |page| {
            opened.send(page).unwrap();
            Ok(vec![bar(BOUNDARY + MINUTE, "100.00")])
        },
        &stamp(BOUNDARY),
        &stamp(BOUNDARY + MINUTE),
    )
    .unwrap();
    assert_eq!(pages.recv().unwrap(), 0);
    std::thread::scope(|scope| {
        let bars = SharedMinuteCursor::new(&replay, true);
        let worker = bars.prefetch(scope).unwrap();
        assert_eq!(pages.recv().unwrap(), 0);
        drop(bars);
        worker.join().unwrap();
    });
}

#[test]
fn paged_minute_replay_checks_each_reopen_and_global_visibility_across_pages() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    let bars = controlled_two_page_bars();
    let source = synthetic_source(bars.len());
    let start = stamp(BOUNDARY);
    let end = stamp(BOUNDARY + 1441 * MINUTE);
    let flat =
        SingleInstrumentReplay::new_for_window(source.clone(), bars.clone(), &start, &end).unwrap();
    let changed = Arc::new(AtomicBool::new(false));
    let altered = Arc::clone(&changed);
    let paged = PagedMinuteReplay::try_for_window(
        source.clone(),
        move |page| match page {
            0 => Ok(bars[..1440].to_vec()),
            1 if altered.load(Ordering::Relaxed) => {
                Ok(vec![bar(BOUNDARY + 1441 * MINUTE, "99.00")])
            }
            1 => Ok(bars[1440..].to_vec()),
            _ => panic!("attempted to read past the last page"),
        },
        &start,
        &end,
    )
    .unwrap();
    let pin = |input: &dyn MinuteReplay| {
        PerpetualBacktestRequest::input_fingerprint(
            input,
            (BOUNDARY + 1441 * MINUTE + MICROSECOND) as i64,
            &[],
        )
    };
    assert_eq!(pin(&flat), pin(&paged));
    assert!(paged.flat().is_err());
    let origin = BOUNDARY as i64;
    let until = (BOUNDARY + 1441 * MINUTE) as i64;
    for replay in [&flat as &dyn MinuteReplay, &paged] {
        assert!(replay.matches_minute_grid(flat.instrument_id(), origin, until));
        assert!(!replay.matches_minute_grid(flat.instrument_id(), origin + MINUTE as i64, until));
        assert!(!replay.matches_minute_grid(flat.instrument_id(), origin, until - MINUTE as i64));
    }
    assert_eq!(paged.index_of(&start), None);
    assert_eq!(paged.index_of(&stamp(BOUNDARY + 1440 * MINUTE + 1)), None);
    assert_eq!(paged.index_of(&end), Some(1440));
    let mut first = paged.cursor();
    for row in [1439, 1440] {
        let (bar, identity) = first.get_with_identity(row).unwrap();
        assert_eq!(bar, &flat.inputs().records()[row]);
        assert_eq!(identity, flat.inputs().records()[row].identity());
    }
    assert!(first.get(1441).is_err());
    changed.store(true, Ordering::Relaxed);
    // 已验证页不可被外层改写。独立游标及离页后的重开都要重新核对原件。
    assert_eq!(first.get(1440).unwrap().sequence(), 1441);
    assert_eq!(
        first.get_with_identity(1440).unwrap().1,
        flat.inputs().records()[1440].identity()
    );
    assert!(paged.cursor().get_with_identity(1440).is_err());
    assert!(paged.cursor().get(1440).is_err());
    assert_eq!(first.get(0).unwrap().sequence(), 1);
    assert_eq!(
        first.get_with_identity(0).unwrap().1,
        flat.inputs().records()[0].identity()
    );
    assert_eq!(
        first.get(1440).unwrap_err().0,
        "BACKTEST_REPLAY_MINUTE_PAGE_IDENTITY"
    );
    let duplicate = move |page| {
        let rows = flat.inputs().records();
        if page == 0 {
            Ok(rows[..1440].iter().map(|row| row.bar().clone()).collect())
        } else {
            Ok(vec![rows[1439].bar().clone()])
        }
    };
    assert_eq!(
        PagedMinuteReplay::try_for_window(source, duplicate, &start, &end)
            .err()
            .unwrap()
            .0,
        "BACKTEST_REPLAY_SOURCE_ORDER_OR_GAP"
    );
}

#[test]
fn perpetual_delayed_bar_decision_cannot_match_an_earlier_ohlc_interval() {
    let first_end = BOUNDARY - MINUTE;
    let fill_bar_end = BOUNDARY + MINUTE;
    let fill_visible = fill_bar_end + 2_000_000;
    let observed = |at, visible| {
        let mut record = bar(at, "100.00").to_record();
        record["ts_init"] = json!(utc(visible));
        OnlyBar::from_record(&record).unwrap()
    };
    for (receive_offset, submit_delay) in [(1_000_000, 0), (0, 1_000_000), (0, 1)] {
        let first_visible = first_end + receive_offset;
        let mut settings = venue_config();
        settings["latency"] = json!({"submit_ns":submit_delay});
        let fixture = BacktestFixture::new(
            vec![
                observed(first_end, first_visible),
                bar(BOUNDARY, "100.00"),
                observed(fill_bar_end, fill_visible),
            ],
            &[OrderStep {
                at: first_visible,
                side: OnlyPositionSide::Long,
                effect: OnlyPositionEffect::Open,
                quantity: "2",
                limit: "100",
            }],
            reference_rows("0.004", BOUNDARY),
            settings,
            vec![BOUNDARY + MICROSECOND],
        );
        assert!(!fixture.replay.matches_minute_grid(
            fixture.replay.instrument_id(),
            (first_end - MINUTE) as i64,
            fill_bar_end as i64,
        ));
        let mut decisions = Vec::new();
        let result = fixture.run_observing(|_, outcome| {
            if let EventOutcome::Market(outcome) = outcome {
                decisions.push((outcome.timestamp().clone(), outcome.intents().len()));
            }
            Ok(())
        });
        assert_eq!(
            decisions,
            [
                (stamp(first_visible), 1),
                (stamp(BOUNDARY), 0),
                (stamp(fill_visible), 0)
            ]
        );
        let fills = trade_facts(&result);
        assert_eq!(fills.len(), 1);
        assert_eq!(fills[0]["ts_event"]["unix_nanos"], fill_visible);
        assert_eq!(fills[0]["price"]["value"], "100.00");
        assert_eq!(
            account_at_operation(&result, "FUNDING", 0)["cash"],
            "100.00000000"
        );
    }
}

fn account_at_operation<'a>(
    result: &'a CompletedSession,
    operation: &str,
    occurrence: usize,
) -> &'a Value {
    let input = result
        .facts()
        .iter()
        .filter(|fact| fact.input()["op"] == operation)
        .nth(occurrence)
        .unwrap()
        .input();
    let cause = fingerprint(input);
    &result.economic_result()["account_equity_timeline"]
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .find(|point| point["provenance"]["upstream_cause"] == cause)
        .unwrap()["snapshot"]
}

#[test]
pub(crate) fn same_nanosecond_mark_and_bar_fill_keep_the_original_runtime_order() {
    for latency in [0, MINUTE] {
        let tied = BOUNDARY + latency;
        let visible = BOUNDARY + 2 * MINUTE + MICROSECOND;
        let mut rows = reference_rows("0.004", visible);
        rows[1] = controlled_funding_row(BOUNDARY, BOUNDARY + 7_000_000, visible, 50);
        let mut mark = rows[0]["facts"][0].clone();
        let original = json!({"kind":"MARK","observed_ns":tied,"price":"115.00"}).to_string();
        let raw_digest = digest(original.as_bytes());
        mark["ts_event"] = json!(utc(tied));
        mark["ts_init"] = json!(utc(tied));
        mark["source_sequence"] = json!(51);
        mark["fact_id"] = json!("tied-mark");
        mark["source_record_hash"] = json!(raw_digest);
        mark["provider_evidence_id"] = json!("tied-mark-observation");
        mark["value"]["value"] = json!("115.00");
        rows.as_array_mut()
            .unwrap()
            .push(json!({"raw":original,"raw_sha256":raw_digest,"facts":[mark]}));
        let mut venue_config = venue_config();
        venue_config["latency"] = json!({"fill_ns":latency});
        let fixture = BacktestFixture::new(
            (0..4)
                .map(|row| bar(BOUNDARY - MINUTE + row * MINUTE, "100.00"))
                .collect(),
            &[OrderStep {
                at: BOUNDARY - MINUTE,
                side: OnlyPositionSide::Long,
                effect: OnlyPositionEffect::Open,
                quantity: "2",
                limit: "100",
            }],
            rows,
            venue_config,
            vec![BOUNDARY + MICROSECOND, visible],
        );
        let (completed, venue) = fixture.run_with_venue(|_, _| Ok(()));
        let result = completed.economic_result();
        let verified = fixture
            .read_funded_result(result, completed.account_checkpoint(), &venue)
            .unwrap();
        assert_eq!(verified.equity_points(), completed.equity_points());
        let facts = result["facts"].as_array().unwrap();
        let mark_at = facts
            .iter()
            .position(|row| row["input"]["payload"]["fact"]["fact_id"] == "tied-mark")
            .unwrap();
        let fill_at = facts
            .iter()
            .position(|row| row["input"]["op"] == "FILL")
            .unwrap();
        assert!(mark_at < fill_at);
        assert_eq!(facts[mark_at]["input"]["time"], json!(tied));
        assert_eq!(facts[fill_at]["input"]["time"], json!(tied));
        assert_eq!(
            facts[fill_at]["input"]["payload"]["broker"]["record"]["ts_event"],
            json!(BOUNDARY)
        );
        let fill_account = account_at_operation(&completed, "FILL", 0);
        assert_eq!(fill_account["occupied_margin"], "20.00000000");
        assert_eq!(fill_account["maintenance_required"], "11.50000000");
        assert_eq!(fill_account["equity"], "114.90000000");

        let mut reordered = result.clone();
        let changed = reordered["facts"].as_array_mut().unwrap();
        changed.swap(mark_at, fill_at);
        for (index, row) in changed.iter_mut().enumerate() {
            row["sequence"] = facts[index]["sequence"].clone();
            for field in ["runtime_sequence", "input_id"] {
                row["input"][field] = facts[index]["input"][field].clone();
            }
            row["transaction"] = json!(format!("ETX-{}", fingerprint(&row["input"])));
        }
        let input_digests = changed
            .iter()
            .map(|row| fingerprint(&row["input"]))
            .collect::<Vec<_>>();
        let input_digest = fingerprint(&json!(
            changed.iter().map(|row| &row["input"]).collect::<Vec<_>>()
        ));
        reordered["trades"] = json!([changed[mark_at].clone()]);
        reordered["manifest"]["inputs"] = json!(input_digests);
        reordered["source"]["inputs"] = json!(input_digest);
        reordered["reconciliation"]["source"] = reordered["source"].clone();
        assert!(
            matches!(fixture.read_funded_result(&reordered, completed.account_checkpoint(), &venue),
            Err(error) if error.0 == "RESULT_FINITE_APPLICATION_ORDER")
        );

        let (original, _) = venue.funding_source_trace().unwrap();
        let original: Value = serde_json::from_slice(&original).unwrap();
        let mut without_order = original.clone();
        without_order["schema_version"] = json!(1);
        without_order
            .as_object_mut()
            .unwrap()
            .remove("application_order");
        let mut foreign_order = original.clone();
        foreign_order["application_order"]["input_pin"] = json!("e".repeat(64));
        let mark_position = original["application_order"]["anchors"][mark_at][0]
            .as_u64()
            .unwrap();
        let mut after_bar = original.clone();
        after_bar["application_order"]["anchors"][mark_at][0] = json!(mark_position + 1);
        let publication_of = |fact: &Value| {
            let identity = &fact["input"]["payload"]["broker"]["id"];
            original["steps"]
                .as_array()
                .unwrap()
                .iter()
                .find(|step| {
                    step["action"]["kind"] == "PUBLISHED" && step["action"]["identity"] == *identity
                })
                .and_then(|step| step["sequence"].as_u64())
                .unwrap()
        };
        let before_fill_publication = publication_of(&facts[fill_at]) - 1;
        let mut before_publication = original.clone();
        let anchors = before_publication["application_order"]["anchors"]
            .as_array_mut()
            .unwrap();
        assert!(mark_position <= before_fill_publication);
        // The actor publishes its due batch before applying each observation.
        // Preserve monotonic anchors by putting any earlier batch application
        // at this same predecessor, after its own earlier publication.
        for (anchor, fact) in anchors[mark_at + 1..fill_at]
            .iter_mut()
            .zip(&facts[mark_at + 1..fill_at])
        {
            if anchor[0].as_u64().unwrap() > before_fill_publication {
                assert_eq!(fact["input"]["op"], "ACCEPT");
                assert!(publication_of(fact) <= before_fill_publication);
                anchor[0] = json!(before_fill_publication);
            }
        }
        anchors[fill_at][0] = json!(before_fill_publication);
        let cases = [
            (
                "omitted",
                without_order,
                "RESULT_FINITE_APPLICATION_ORDER_MISSING",
            ),
            (
                "foreign",
                foreign_order,
                "RESULT_FINITE_APPLICATION_ORDER_BINDING",
            ),
            ("after_bar", after_bar, "RESULT_FINITE_APPLICATION_ORDER"),
            (
                "before_publication",
                before_publication,
                "RESULT_FINITE_APPLICATION_ORDER",
            ),
        ];
        for (case, trace, expected) in cases {
            let bytes = serde_json::to_vec(&trace).unwrap();
            let source_pin = digest(&bytes);
            let verify = fixture.read_funded_trace(
                result,
                completed.account_checkpoint(),
                fixture.terminal_at,
                &bytes,
                &source_pin,
            );
            assert_eq!(
                verify.err().as_ref().map(|error| error.0.as_str()),
                Some(expected),
                "{case} for fill latency {latency}"
            );
        }
    }
}

#[test]
fn millisecond_funding_uses_original_position_after_later_fill_and_cold_reads() {
    for (side, funded_cash) in [
        (OnlyPositionSide::Long, "98.85000000"),
        (OnlyPositionSide::Short, "100.85000000"),
    ] {
        check_late_millisecond_funding(side, funded_cash);
    }
}

fn check_late_millisecond_funding(side: OnlyPositionSide, funded_cash: &str) {
    let exact = BOUNDARY + 7_000_000;
    let visible = BOUNDARY + 2 * MINUTE + 35_576_001;
    let mut rows = reference_rows("0.004", BOUNDARY);
    let settlement = controlled_funding_row(BOUNDARY, exact, visible, 50);
    rows[1] = settlement.clone();
    let bars = (0..5)
        .map(|row| bar(BOUNDARY - MINUTE + row * MINUTE, "100.00"))
        .collect();
    let orders = [
        OrderStep {
            at: BOUNDARY - MINUTE,
            side,
            effect: OnlyPositionEffect::Open,
            quantity: "2",
            limit: "100",
        },
        OrderStep {
            at: BOUNDARY + MINUTE,
            side,
            effect: OnlyPositionEffect::Close,
            quantity: "1",
            limit: "100",
        },
    ];
    let fixture = BacktestFixture::with_economics(
        bars,
        &orders,
        rows,
        venue_config(),
        vec![visible - 1, visible],
        FixtureEconomics {
            multiplier: "1",
            ..FixtureEconomics::default()
        },
    );
    let (result, venue) = fixture.run_with_venue(|_, _| Ok(()));
    let fund = result
        .facts()
        .iter()
        .find(|entry| entry.input()["op"] == "FUNDING")
        .unwrap();
    let trades = trade_facts(&result);
    assert_eq!(trades.len(), 2);
    assert_eq!(fund.input()["time"], json!(visible));
    assert_eq!(fund.input()["payload"]["fact"], settlement["facts"][1]);
    assert_eq!(fund.input()["payload"]["mark_fact"], settlement["facts"][0]);
    assert_eq!(
        account_at_operation(&result, "FILL", 1)["cash"],
        "99.85000000"
    );
    assert_eq!(
        account_at_operation(&result, "FUNDING", 0)["cash"],
        funded_cash
    );
    assert_eq!(
        account_at_operation(&result, "FUNDING", 0)["unrealized_pnl"],
        "0.00000000"
    );
    assert_eq!(
        result.state()["execution"]["perpetual"]["boundaries"],
        json!({utc(BOUNDARY):"funding-50"})
    );
    let body = result.economic_result();
    assert_eq!(
        body["scope"]["perpetual"]["source_rows"][1]["funding_timing"]["observed_ns"],
        visible
    );
    let read =
        |body: &Value, checkpoint: &Value| fixture.read_funded_result(body, checkpoint, &venue);
    read(body, result.account_checkpoint()).unwrap();
    let mut modified = body.clone();
    modified["scope"]["perpetual"]["source_rows"][1]["funding_timing"]["observed_ns"] =
        json!(visible - 1);
    assert!(read(&modified, result.account_checkpoint()).is_err());
}

#[test]
fn repeated_millisecond_observations_book_only_the_first_original_pair() {
    let exact = BOUNDARY + 7_000_000;
    let first_visible = BOUNDARY + 15_000_000;
    let repeat_visible = first_visible + 2_000_000;
    let first = controlled_funding_row(BOUNDARY, exact, first_visible, 50);
    let mut repeat = controlled_funding_row(BOUNDARY, exact, repeat_visible, 51);
    // Same source sequence and economic decimal values with different original row spellings.
    repeat["facts"][0]["value"]["value"] = json!("125.000");
    repeat["facts"][0]["value"]["precision"] = json!(3);
    repeat["facts"][1]["rate"] = json!("0.0040");
    let raw = json!({"at":utc(exact),"observed_at":utc(repeat_visible),"price":"125.000","rate":"0.0040"}).to_string();
    let raw_digest = digest(raw.as_bytes());
    repeat["raw"] = json!(raw);
    repeat["raw_sha256"] = json!(raw_digest);
    for fact in repeat["facts"].as_array_mut().unwrap() {
        fact["source_sequence"] = json!(50);
        fact["source_record_hash"] = json!(raw_digest);
    }
    for settlement_clock in [first_visible, repeat_visible + MICROSECOND] {
        let opening_mark = reference_rows("0.004", BOUNDARY)[0].clone();
        let fixture = BacktestFixture::with_economics(
            [BOUNDARY - MINUTE, BOUNDARY, BOUNDARY + MINUTE]
                .into_iter()
                .map(|at| bar(at, "100.00"))
                .collect(),
            &[OrderStep {
                at: BOUNDARY - MINUTE,
                side: OnlyPositionSide::Long,
                effect: OnlyPositionEffect::Open,
                quantity: "2",
                limit: "100",
            }],
            json!([opening_mark, first, repeat]),
            venue_config(),
            vec![settlement_clock],
            FixtureEconomics {
                multiplier: "1",
                ..FixtureEconomics::default()
            },
        );
        let (completed, venue) = fixture.run_with_venue(|_, _| Ok(()));
        let funding: Vec<_> = completed
            .facts()
            .iter()
            .filter(|fact| fact.input()["op"] == "FUNDING")
            .map(|fact| fact.input())
            .collect();
        let [posting] = funding.as_slice() else {
            panic!("one posting expected");
        };
        assert_eq!(posting["time"], settlement_clock);
        assert_eq!(posting["payload"]["mark_fact"], first["facts"][0]);
        assert_eq!(posting["payload"]["fact"], first["facts"][1]);
        let result = completed.economic_result();
        assert_eq!(result["final_account"]["cash"], "98.90000000");
        assert_eq!(result["scope"]["perpetual"]["source_rows"][2], repeat);
        fixture
            .read_funded_result(result, completed.account_checkpoint(), &venue)
            .unwrap();
    }
}

pub(crate) fn run_funding_candidate_regressions() {
    explicit_funding_orders_by_original_nanoseconds_then_frozen_row();
    explicit_funding_candidate_visibility_includes_terminal_nanosecond();
    funding_sample_excludes_warmup_and_next_day_slots();
    controlled_funding_day_restores_only_the_three_report_slots();
    funding_application_requires_its_original_clock_and_publications();
}

#[test]
fn funding_application_requires_its_original_clock_and_publications() {
    let visible = BOUNDARY + 15_000_000;
    let exact = BOUNDARY + 7_000_000;
    for latency in [0, visible - BOUNDARY] {
        let opening_mark = reference_rows("0.004", BOUNDARY)[0].clone();
        let mut settings = venue_config();
        settings["latency"] = json!({"fill_ns":latency});
        let fixture = BacktestFixture::new(
            [BOUNDARY - MINUTE, BOUNDARY, BOUNDARY + MINUTE]
                .into_iter()
                .map(|at| bar(at, "100.00"))
                .collect(),
            &[OrderStep {
                at: BOUNDARY - MINUTE,
                side: OnlyPositionSide::Long,
                effect: OnlyPositionEffect::Open,
                quantity: "2",
                limit: "100",
            }],
            json!([
                opening_mark,
                controlled_funding_row(BOUNDARY, exact, visible, 50)
            ]),
            settings,
            vec![visible],
        );
        let (completed, venue) = fixture.run_with_venue(|_, _| Ok(()));
        let result = completed.economic_result();
        fixture
            .read_funded_result(result, completed.account_checkpoint(), &venue)
            .unwrap();
        let facts = result["facts"].as_array().unwrap();
        let fill = facts
            .iter()
            .position(|row| row["input"]["op"] == "FILL")
            .unwrap();
        let funding = facts
            .iter()
            .position(|row| row["input"]["op"] == "FUNDING")
            .unwrap();
        assert_eq!(funding, fill + 1);
        assert_eq!(facts[funding]["input"]["time"], json!(visible));
        let closure = &result["source"]["funding_prefixes"]["funding-50"]["economic_prefix"];
        let clock = closure["sequence"].as_u64().unwrap();
        assert_eq!(closure["visible_at_ns"], json!(visible));

        let (bytes, _) = venue.funding_source_trace().unwrap();
        let mut changed: Value = serde_json::from_slice(&bytes).unwrap();
        let clock_step = &changed["steps"][usize::try_from(clock - 1).unwrap()];
        assert_eq!(clock_step["action"], json!({"kind":"CLOCK","at":visible}));
        let fill_identity = &facts[fill]["input"]["payload"]["broker"]["id"];
        let published = changed["steps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|step| {
                step["action"]["kind"] == "PUBLISHED"
                    && step["action"]["identity"] == *fill_identity
            })
            .and_then(|step| step["sequence"].as_u64())
            .unwrap();
        let anchors = changed["application_order"]["anchors"]
            .as_array_mut()
            .unwrap();
        if latency == 0 {
            assert!(published < clock);
            anchors[funding][0] = json!(clock - 1);
        } else {
            assert_eq!(facts[fill]["input"]["time"], json!(visible));
            assert!(published > clock);
            anchors[fill][0] = json!(clock);
            anchors[funding][0] = json!(clock);
        }
        assert!(
            anchors
                .windows(2)
                .all(|pair| pair[0][0].as_u64() <= pair[1][0].as_u64())
        );
        let bytes = serde_json::to_vec(&changed).unwrap();
        let error = fixture
            .read_funded_trace(
                result,
                completed.account_checkpoint(),
                fixture.terminal_at,
                &bytes,
                &digest(&bytes),
            )
            .err()
            .unwrap();
        assert_eq!(
            error.0, "RESULT_FINITE_FUNDING_APPLICATION_FRONTIER",
            "fill latency {latency}"
        );
    }
}

fn explicit_funding_orders_by_original_nanoseconds_then_frozen_row() {
    let exact = BOUNDARY + 7_000_000;
    let observed = BOUNDARY + 15_000_001;
    for offset in [0, 1] {
        let first = controlled_funding_row(BOUNDARY, exact, observed, 90);
        let competing = controlled_funding_row(BOUNDARY, exact, observed + offset, 10);
        let opening = reference_rows("0.004", BOUNDARY)[0].clone();
        let ordered_rows = if offset == 0 {
            json!([opening, first, competing])
        } else {
            // Both facts project to the same microsecond; original observed nanoseconds win.
            assert_eq!(
                first["facts"][1]["ts_init"],
                competing["facts"][1]["ts_init"]
            );
            json!([opening, competing, first])
        };
        let fixture = BacktestFixture::new(
            vec![bar(BOUNDARY, "100.00"), bar(BOUNDARY + MINUTE, "100.00")],
            &[],
            ordered_rows,
            venue_config(),
            vec![observed + 1],
        );
        let (completed, venue) = fixture.run_with_venue(|_, _| Ok(()));
        let result = completed.economic_result();
        let posting = result["facts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|fact| fact["input"]["op"] == "FUNDING")
            .unwrap();
        assert_eq!(posting["input"]["payload"]["fact"], first["facts"][1]);
        assert_eq!(posting["input"]["payload"]["mark_fact"], first["facts"][0]);
        fixture
            .read_funded_result(result, completed.account_checkpoint(), &venue)
            .unwrap();

        let mut forged = result.clone();
        let fact = forged["facts"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|fact| fact["input"]["op"] == "FUNDING")
            .unwrap();
        let alternate_id = &competing["facts"][1]["fact_id"];
        fact["input"]["payload"]["fact"] = competing["facts"][1].clone();
        fact["input"]["payload"]["mark_fact"] = competing["facts"][0].clone();
        fact["input"]["payload"]["mark_fact_id"] = competing["facts"][0]["fact_id"].clone();
        fact["input"]["source_ref"] = json!(format!("PERP-FUNDING-{}", fingerprint(alternate_id)));
        fact["transaction"] = json!(format!("ETX-{}", fingerprint(&fact["input"])));
        let error = fixture
            .read_funded_result(&forged, completed.account_checkpoint(), &venue)
            .err()
            .unwrap();
        assert_eq!(error.0, "EXECUTION_FUNDING_FIRST_CANDIDATE");
    }
}

fn explicit_funding_candidate_visibility_includes_terminal_nanosecond() {
    let exact = BOUNDARY + 7_000_000;
    let terminal = BOUNDARY + MINUTE + MICROSECOND;
    let fixture = |conflict_visible| {
        let opening = reference_rows("0.004", BOUNDARY)[0].clone();
        let first = controlled_funding_row(BOUNDARY, exact, BOUNDARY + 15_000_000, 50);
        let competing = controlled_funding_row(BOUNDARY, exact + 1_000_000, conflict_visible, 51);
        BacktestFixture::with_economics(
            vec![bar(BOUNDARY, "100.00"), bar(BOUNDARY + MINUTE, "100.00")],
            &[],
            json!([opening, first, competing]),
            venue_config(),
            vec![BOUNDARY + 15_000_000],
            FixtureEconomics {
                terminal_at: Some(i64::try_from(terminal).unwrap()),
                ..FixtureEconomics::default()
            },
        )
    };
    let admitted = fixture(terminal + 1);
    let (completed, venue) = admitted.run_with_venue(|_, _| Ok(()));
    let result = completed.economic_result();
    admitted
        .read_funded_result(result, completed.account_checkpoint(), &venue)
        .unwrap();

    let early_terminal = terminal - 1;
    let early_time = stamp(early_terminal).to_record();
    let mut early = result.clone();
    early["run"]["final_time"] = early_time.clone();
    early["manifest"]["final_time"] = early_time;
    let error = admitted
        .read_funded_result_until(
            &early,
            completed.account_checkpoint(),
            &venue,
            i64::try_from(early_terminal).unwrap(),
        )
        .err()
        .unwrap();
    assert_eq!(error.0, "RESULT_FINITE_FUNDING_DRAIN");

    let conflicted = fixture(terminal);
    let runtime = OnlyAlphaRuntime::new().unwrap();
    let mut task = runtime.backtest_perpetual(conflicted.request()).unwrap();
    let failed = task.run(|_, _| Ok(()));
    assert!(
        matches!(failed, Err(crate::TradingRunError::Source(ref e)) if e.0.contains("EXECUTION_FUNDING_CONFLICT")),
        "{failed:?}"
    );
    assert_eq!(
        task.session()
            .retained_facts()
            .iter()
            .filter(|fact| fact.input()["op"] == "FUNDING")
            .count(),
        1
    );

    // Audit a claimed successful result against a frozen suffix which observes the conflict.
    let mut claimed = result.clone();
    claimed["scope"] = conflicted.configuration.record().clone();
    let error = conflicted
        .read_funded_result(&claimed, completed.account_checkpoint(), &venue)
        .err()
        .unwrap();
    assert_eq!(error.0, "RESULT_FINITE_FUNDING_CONFLICT");
}

fn funding_sample_excludes_warmup_and_next_day_slots() {
    const MIDNIGHT: u64 = BOUNDARY + 16 * 60 * MINUTE;
    const SWITCH: u64 = MIDNIGHT + MINUTE;
    const LAST_CLOSE: u64 = SWITCH + MINUTE;
    let previous = MIDNIGHT - 60 * MINUTE;
    let visible = MIDNIGHT + 30_000_000;
    let switched_visible = SWITCH + 30_000_000;
    let terminal = LAST_CLOSE + 50_000_000;
    let opening = reference_rows("0.004", BOUNDARY)[0].clone();
    let prior_day = controlled_funding_row(previous, previous, previous + 7_000_000, 48);
    let same_day = controlled_funding_row(MIDNIGHT, MIDNIGHT + 7_000_000, visible, 50);
    let mut after_sample = controlled_funding_row(LAST_CLOSE, LAST_CLOSE, terminal, 51);
    after_sample["funding_timing"]["rule_version"] = json!("offline-v2");
    let mut switched = controlled_funding_row(SWITCH, SWITCH + 7_000_000, switched_visible, 52);
    switched["funding_timing"]["rule_version"] = json!("offline-v2");
    let sampled_bar = |close, delivery| {
        let mut record = bar(close, "100.00").to_record();
        record["trading_day"] = json!("2026-09-02");
        record["ts_init"] = json!(utc(delivery));
        OnlyBar::from_record(&record).unwrap()
    };
    let fixture = |rows| {
        BacktestFixture::with_economics(
            vec![
                bar(previous, "100.00"),
                bar(MIDNIGHT, "100.00"),
                sampled_bar(SWITCH, SWITCH),
                sampled_bar(LAST_CLOSE, terminal - MICROSECOND),
            ],
            &[],
            rows,
            venue_config(),
            vec![visible, switched_visible],
            FixtureEconomics {
                sample_start: Some(MIDNIGHT),
                terminal_at: Some(i64::try_from(terminal).unwrap()),
                funding_rule_segments: Some(json!([
                    {"start_ns":previous,"end_ns":SWITCH,"schedule":{
                        "interval_seconds":3600,"boundary_offset_seconds":0,
                        "provider_semantic_version":"offline-v1","valuation_price_kind":"MARK"
                    }},
                    {"start_ns":SWITCH,"end_ns":LAST_CLOSE + MINUTE,"schedule":{
                        "interval_seconds":60,"boundary_offset_seconds":0,
                        "provider_semantic_version":"offline-v2","valuation_price_kind":"MARK"
                    }}
                ])),
                ..FixtureEconomics::default()
            },
        )
    };
    let missing_midnight = fixture(json!([opening, prior_day, switched, after_sample]));
    let wrong_mappings = [
        (LAST_CLOSE + 1_000_000_000, "FUNDING_TIMING_SCHEDULE"),
        (LAST_CLOSE + MINUTE, "FUNDING_TIMING_SCHEDULE"),
        (LAST_CLOSE, "FUNDING_SETTLEMENT_SLOT_CONFLICT"),
    ]
    .map(|(slot, reason)| {
        let mut relabeled = controlled_funding_row(slot, MIDNIGHT + 7_000_000, terminal, 53);
        relabeled["funding_timing"]["rule_version"] = json!("offline-v2");
        (
            fixture(json!([
                opening,
                prior_day,
                same_day,
                switched,
                after_sample,
                relabeled
            ])),
            reason,
        )
    });
    let fixture = fixture(json!([
        opening,
        prior_day,
        same_day,
        switched,
        after_sample
    ]));
    let mut unmapped = fixture.configuration.record().clone();
    let terms = &mut unmapped["perpetual"];
    terms["source_rows"][4]
        .as_object_mut()
        .unwrap()
        .remove("funding_timing");
    terms["source_cut_sha256"] = json!(fingerprint(&terms["source_rows"]));
    let error = RunConfiguration::from_record(unmapped).err().unwrap();
    assert_eq!(error.0, "EXECUTION_FUNDING_TIMING_REQUIRED");
    let (completed, venue) = fixture.run_with_venue(|_, _| Ok(()));
    let postings = completed
        .facts()
        .iter()
        .filter(|fact| fact.input()["op"] == "FUNDING")
        .collect::<Vec<_>>();
    assert_eq!(postings.len(), 2);
    assert_eq!(postings[0].input()["payload"]["fact"], same_day["facts"][1]);
    assert_eq!(postings[1].input()["payload"]["fact"], switched["facts"][1]);
    fixture
        .read_funded_result(
            completed.economic_result(),
            completed.account_checkpoint(),
            &venue,
        )
        .unwrap();

    assert_shifted_funding_window_rejected(&fixture, &completed, &venue, SWITCH);

    let runtime = OnlyAlphaRuntime::new().unwrap();
    for (wrong, reason) in wrong_mappings {
        let error = runtime.backtest_perpetual(wrong.request()).err().unwrap();
        assert!(error.0.contains(reason), "{}", error.0);

        let mut claimed = completed.economic_result().clone();
        claimed["scope"] = wrong.configuration.record().clone();
        let error = wrong
            .read_funded_result(&claimed, completed.account_checkpoint(), &venue)
            .err()
            .unwrap();
        assert!(error.0.contains(reason), "{}", error.0);
    }
    assert_missing_midnight_pair(&missing_midnight, &completed, &venue);
}

fn assert_shifted_funding_window_rejected(
    fixture: &BacktestFixture,
    completed: &CompletedSession,
    venue: &CompletedMemoryVenue,
    start: u64,
) {
    let mut shifted = completed.economic_result().clone();
    let report = &mut shifted["scope"]["perpetual"]["funding_replay"];
    report["sample_start_ns"] = json!(start);
    report["rule_segments"]
        .as_array_mut()
        .unwrap()
        .retain(|segment| segment["end_ns"].as_u64().unwrap() > start);
    let changed_scope = json!(fingerprint(&shifted["scope"]));
    shifted["manifest"]["configuration"] = changed_scope.clone();
    shifted["source"]["configuration"] = changed_scope;
    shifted["reconciliation"]["source"] = shifted["source"].clone();
    let error = fixture
        .read_funded_result(&shifted, completed.account_checkpoint(), venue)
        .err()
        .unwrap();
    assert_eq!(error.0, "RESULT_FINITE_SCOPE");
}

fn assert_missing_midnight_pair(
    missing_midnight: &BacktestFixture,
    completed: &CompletedSession,
    venue: &CompletedMemoryVenue,
) {
    let runtime = OnlyAlphaRuntime::new().unwrap();
    let mut task = runtime
        .backtest_perpetual(missing_midnight.request())
        .unwrap();
    let failed = task.run(|_, _| Ok(()));
    assert!(
        matches!(failed, Err(crate::TradingRunError::Source(ref error)) if error.0.contains("VENUE_FUNDING_UNRESOLVED")),
        "{failed:?}"
    );
    assert!(
        task.session()
            .retained_facts()
            .iter()
            .all(|fact| fact.input()["op"] != "FUNDING")
    );
    let mut claimed = completed.economic_result().clone();
    claimed["scope"] = missing_midnight.configuration.record().clone();
    let error = missing_midnight
        .read_funded_result(&claimed, completed.account_checkpoint(), venue)
        .err()
        .unwrap();
    assert_eq!(error.0, "RESULT_FINITE_FUNDING_SLOT_MISSING");
}

fn controlled_funding_day_restores_only_the_three_report_slots() {
    const STEP: u64 = 4 * 60 * MINUTE;
    const START: u64 = BOUNDARY + 4 * STEP;
    const END: u64 = START + 6 * STEP;
    const VISIBLE: u64 = END + 50_000_000;
    const DRAIN: u64 = VISIBLE + MICROSECOND;
    // 模拟 UTC 四小时柱。前三根只预热，从前日 12 点开始，末柱在次日零点后可见。
    let bars = (0..9)
        .map(|index| {
            let close = START - 2 * STEP + index * STEP;
            let mut record = bar(close, "100.00").to_record();
            let formation = &mut record["bar_type"]["semantic"]["formation"];
            formation["window_minutes"] = json!(STEP / MINUTE);
            formation["stride_minutes"] = json!(STEP / MINUTE);
            record["bar_start"] = json!(utc(close - STEP));
            if close > START {
                record["trading_day"] = json!("2026-09-02");
            }
            if close == END {
                record["ts_init"] = json!(utc(VISIBLE));
            }
            OnlyBar::from_record(&record).unwrap()
        })
        .collect::<Vec<_>>();
    let mut rows = json!([reference_rows("0.004", BOUNDARY)[0]]);
    for index in 0..5 {
        let slot = START - 2 * STEP + index * 2 * STEP;
        rows.as_array_mut().unwrap().push(controlled_funding_row(
            slot,
            slot + 7_000_000,
            slot + 30_000_000,
            50 + index,
        ));
    }
    let fixture = |rows| {
        BacktestFixture::with_economics(
            bars.clone(),
            &[OrderStep {
                at: START + STEP,
                side: OnlyPositionSide::Long,
                effect: OnlyPositionEffect::Open,
                quantity: "2",
                limit: "100",
            }],
            rows,
            venue_config(),
            vec![
                START + 30_000_000,
                START + 2 * STEP + 30_000_000,
                START + 4 * STEP + 30_000_000,
            ],
            FixtureEconomics {
                multiplier: "1",
                sample_start: Some(START),
                terminal_at: Some(DRAIN as i64),
                funding_rule_segments: Some(json!([{
                    "start_ns":START - 3 * STEP,"end_ns":END + STEP,"schedule":{
                        "interval_seconds":28800,"boundary_offset_seconds":0,
                        "provider_semantic_version":"offline-v1","valuation_price_kind":"MARK"
                    }
                }])),
                ..FixtureEconomics::default()
            },
        )
    };
    let full = fixture(rows.clone());
    let (completed, venue) = full.run_with_venue(|_, _| Ok(()));
    let state = &completed.state()["execution"]["perpetual"];
    assert_eq!(
        state["boundaries"],
        json!({utc(START):"funding-51",utc(START + 2 * STEP):"funding-52",utc(START + 4 * STEP):"funding-53"})
    );
    // 零点空仓仍须处理。04 点下单，08 点成交后两个截点各扣 2 × 125 × 0.004。
    assert_eq!(
        trade_facts(&completed)[0]["ts_event"]["unix_nanos"],
        START + 2 * STEP
    );
    for (id, amount) in [
        ("funding-51", "0.00000000"),
        ("funding-52", "-1.00000000"),
        ("funding-53", "-1.00000000"),
    ] {
        assert_eq!(state["funding"][id]["cashflow"]["amount"], amount);
    }
    assert_eq!(
        completed.economic_result()["final_account"]["cash"],
        "97.90000000"
    );
    rows.as_array_mut().unwrap().remove(2);
    assert_missing_midnight_pair(&fixture(rows), &completed, &venue);
    assert_shifted_funding_window_rejected(&full, &completed, &venue, START + 2 * STEP);

    let (bytes, pin) = venue.funding_source_trace().unwrap();
    let retained =
        serde_json::to_vec(&(completed.economic_result(), completed.account_checkpoint())).unwrap();
    let equity = completed.equity_points().to_vec();
    drop((completed, venue));
    let trace = onlyalpha_broker::source_recovery::FundingSourceTrace::read(
        &bytes,
        &pin,
        full.configuration.record()["perpetual"]["execution_source_binding"]
            .as_str()
            .unwrap(),
        |seq| bars.get(seq.checked_sub(1)? as usize),
    )
    .unwrap();
    assert_eq!(trace.economic_market_window(), START - 3 * STEP..END);
    assert_eq!(trace.market_bar_count(), 9);
    assert!(trace.bar_step_at(END).is_none());
    assert!(trace.bar_step_at(VISIBLE).is_some());
    assert_eq!(trace.drain_at_ns(), Some(DRAIN));
    let (result, checkpoint): (Value, Value) = serde_json::from_slice(&retained).unwrap();
    let recovered = full
        .read_funded_trace(&result, &checkpoint, full.terminal_at, &bytes, &pin)
        .unwrap();
    assert_eq!(recovered.equity_points(), equity);
}

#[test]
fn conflicting_millisecond_observations_cannot_book_one_nominal_slot_twice() {
    let exact = BOUNDARY + 7_000_000;
    let first_visible = BOUNDARY + 15_000_000;
    let later_visible = first_visible + 2_000_000;
    for (competing_time, competing_cutoff, competitor_visible) in [
        (exact + 1_000_000, exact + 1_000_000, first_visible),
        (exact + 1_000_000, exact + 1_000_000, later_visible),
        (exact, exact + 1_000_000, first_visible),
        (exact, exact + 1_000_000, later_visible),
    ] {
        let mut rows = reference_rows("0.004", BOUNDARY);
        rows[1] = controlled_funding_row(BOUNDARY, exact, first_visible, 50);
        let mut competing =
            controlled_funding_row(BOUNDARY, competing_time, competitor_visible, 51);
        competing["funding_timing"]["cutoff_ns"] = json!(competing_cutoff);
        rows.as_array_mut().unwrap().push(competing);
        let bars = vec![
            bar(BOUNDARY - MINUTE, "100.00"),
            bar(BOUNDARY, "100.00"),
            bar(BOUNDARY + MINUTE, "100.00"),
        ];
        let fixture = BacktestFixture::with_economics(
            bars,
            &[OrderStep {
                at: BOUNDARY - MINUTE,
                side: OnlyPositionSide::Long,
                effect: OnlyPositionEffect::Open,
                quantity: "2",
                limit: "100",
            }],
            rows,
            venue_config(),
            vec![first_visible, later_visible],
            FixtureEconomics {
                multiplier: "1",
                ..FixtureEconomics::default()
            },
        );
        let runtime = OnlyAlphaRuntime::new().unwrap();
        let mut task = runtime.backtest_perpetual(fixture.request()).unwrap();
        let result = task.run(|_, _| Ok(()));
        assert!(
            matches!(result, Err(crate::TradingRunError::Source(ref error)) if error.0.contains("VENUE_FUNDING_UNRESOLVED") && error.0.contains("EXECUTION_FUNDING_CONFLICT")),
            "{result:?}"
        );
        let session = task.session();
        let postings: Vec<_> = session
            .retained_facts()
            .iter()
            .filter(|fact| fact.input()["op"] == "FUNDING")
            .collect();
        let cash = session.account_snapshot().unwrap()["cash"].clone();
        if competitor_visible == first_visible {
            assert!(postings.is_empty());
            assert_eq!(cash, "99.90000000");
        } else {
            assert_eq!(postings.len(), 1);
            assert_eq!(
                postings[0].input()["payload"]["fact"]["fact_id"],
                "funding-50"
            );
            assert_eq!(cash, "98.90000000");
        }
    }
}

#[test]
fn midnight_close_uses_the_nominal_day_even_when_the_exact_time_crosses_midnight() {
    const MIDNIGHT: u64 = BOUNDARY + 16 * 60 * MINUTE;
    let opened = MIDNIGHT - 2 * MINUTE;
    let visible = MIDNIGHT + 20_000_000;
    let cases = [
        (MIDNIGHT - 1_000_000_000, MIDNIGHT + 7_000_000, 3599, true),
        (MIDNIGHT, MIDNIGHT - 7_000_000, 0, false),
    ];
    for (slot, exact, offset, owed) in cases {
        let mut rows = reference_rows("0.004", BOUNDARY);
        let opening_mark = &mut rows[0]["facts"][0];
        opening_mark["ts_event"] = json!(utc(opened));
        opening_mark["ts_init"] = opening_mark["ts_event"].clone();
        let raw = json!({"at":opening_mark["ts_event"],"price":"100.00"}).to_string();
        rows[0]["raw_sha256"] = json!(digest(raw.as_bytes()));
        rows[0]["raw"] = json!(raw);
        rows[1] = controlled_funding_row(slot, exact, visible, 50);
        let fixture = BacktestFixture::with_economics(
            vec![bar(MIDNIGHT - MINUTE, "100.00"), bar(MIDNIGHT, "100.00")],
            &[OrderStep {
                at: MIDNIGHT - MINUTE,
                side: OnlyPositionSide::Long,
                effect: OnlyPositionEffect::Open,
                quantity: "2",
                limit: "100",
            }],
            rows,
            venue_config(),
            vec![visible],
            FixtureEconomics {
                multiplier: "1",
                funding_offset_seconds: offset,
                terminal_at: Some(i64::try_from(visible + MICROSECOND).unwrap()),
                funding_rule_segments: Some(json!([
                    {"start_ns":opened,"end_ns":MIDNIGHT + 1_000_000_000,"schedule":{
                        "interval_seconds":3600,"boundary_offset_seconds":offset,
                        "provider_semantic_version":"offline-v1","valuation_price_kind":"MARK"
                    }}
                ])),
                ..FixtureEconomics::default()
            },
        );
        let (result, venue) = fixture.run_with_venue(|_, _| Ok(()));
        assert_eq!(trade_facts(&result).len(), 1);
        let postings = result
            .facts()
            .iter()
            .filter(|entry| entry.input()["op"] == "FUNDING")
            .collect::<Vec<_>>();
        if owed {
            assert_eq!(postings.len(), 1);
            assert_eq!(postings[0].input()["time"], visible);
            assert_eq!(
                postings[0].input()["payload"]["fact"]["funding_time"],
                utc(exact)
            );
            assert_eq!(
                result.state()["execution"]["perpetual"]["boundaries"],
                json!({utc(slot):"funding-50"})
            );
            assert_eq!(
                result.economic_result()["final_account"]["cash"],
                "98.90000000"
            );
        } else {
            assert!(postings.is_empty());
            assert_eq!(
                result.economic_result()["final_account"]["cash"],
                "99.90000000"
            );
        }
        fixture
            .read_funded_result(
                result.economic_result(),
                result.account_checkpoint(),
                &venue,
            )
            .unwrap();
    }
}

#[test]
fn perpetual_funding_debits_long_and_credits_short_by_one_usdt() {
    for (side, expected_delta, expected_cash) in [
        (OnlyPositionSide::Long, "-1.00000000", "98.90000000"),
        (OnlyPositionSide::Short, "1.00000000", "100.90000000"),
    ] {
        let rate_visible = BOUNDARY + MICROSECOND;
        let mut rows = reference_rows("0.004", rate_visible);
        let settlement = funding_row(BOUNDARY, rate_visible, "125.00", "0.004", 50);
        rows[1] = settlement.clone();
        let fixture = BacktestFixture::with_economics(
            vec![
                bar(BOUNDARY - MINUTE, "100.00"),
                bar(BOUNDARY, "100.00"),
                bar(BOUNDARY + MINUTE, "100.00"),
            ],
            &[OrderStep {
                at: BOUNDARY - MINUTE,
                side,
                effect: OnlyPositionEffect::Open,
                quantity: "2",
                limit: "100",
            }],
            rows,
            venue_config(),
            vec![rate_visible],
            FixtureEconomics {
                multiplier: "1",
                ..FixtureEconomics::default()
            },
        );
        let completed = fixture.run();
        let fills = trade_facts(&completed);
        assert_eq!(fills.len(), 1);
        assert_eq!(fills[0]["quantity"]["value"], "2");
        assert_eq!(fills[0]["price"]["value"], "100.00");
        assert_eq!(
            account_at_operation(&completed, "FILL", 0)["cash"],
            "99.90000000"
        );
        assert_eq!(
            account_at_operation(&completed, "FUNDING", 0)["cash"],
            expected_cash
        );
        assert_eq!(
            completed.economic_result()["final_account"]["cash"],
            expected_cash
        );

        let entries: Vec<_> = completed
            .facts()
            .iter()
            .filter(|entry| entry.input()["op"] == "FUNDING")
            .collect();
        let [applied] = entries.as_slice() else {
            panic!("expected one applied funding fact");
        };
        assert_eq!(applied.input()["payload"]["fact"], settlement["facts"][1]);
        assert_eq!(
            applied.input()["payload"]["mark_fact_id"],
            settlement["facts"][0]["fact_id"]
        );
        let state = completed.state();
        let postings = state["execution"]["perpetual"]["funding"]
            .as_object()
            .unwrap();
        assert_eq!(postings.len(), 1);
        let posting = &postings["funding-50"]["cashflow"];
        assert_eq!(posting["source_fact"], "funding-50");
        assert_eq!(posting["amount"], expected_delta);
    }
}

#[test]
fn perpetual_backtest_strategy_funds_and_releases_margin_for_both_sides() {
    for (side, funded_cash, partial_cash, partial_pnl, expected_cash) in [
        (
            OnlyPositionSide::Long,
            "99.79000000",
            "109.74000000",
            "5.00000000",
            "104.69000000",
        ),
        (
            OnlyPositionSide::Short,
            "100.01000000",
            "89.96000000",
            "-5.00000000",
            "94.91000000",
        ),
    ] {
        let fixture = golden_fixture(side, vec![BOUNDARY + MICROSECOND]);
        let completed = fixture.run();
        let fills = trade_facts(&completed);
        let actual = fills
            .iter()
            .map(|fill| {
                (
                    fill["quantity"]["value"].as_str().unwrap(),
                    fill["price"]["value"].as_str().unwrap(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(actual, [("2", "100.00"), ("1", "120.00"), ("1", "90.00")]);
        assert_eq!(
            completed
                .facts()
                .iter()
                .filter(|fact| fact.input()["op"] == "FUNDING")
                .count(),
            1
        );
        let result = completed.economic_result();
        assert_eq!(result["execution"]["trade_count"], 3);
        assert_eq!(result["final_account"]["cash"], expected_cash);
        assert_eq!(result["final_account"]["equity"], expected_cash);
        let (realized, funded_equity, funded_available) = if side == OnlyPositionSide::Long {
            ("5.00000000", "109.79000000", "89.79000000")
        } else {
            ("-5.00000000", "90.01000000", "70.01000000")
        };
        assert_eq!(result["final_account"]["realized_pnl"], realized);
        assert_eq!(result["final_account"]["fees"], "0.20000000");
        assert_eq!(result["final_account"]["occupied_margin"], "0.00000000");
        assert_eq!(
            result["final_account"]["maintenance_required"],
            "0.00000000"
        );
        let funding = account_at_operation(&completed, "FUNDING", 0);
        assert_eq!(funding["cash"], funded_cash);
        assert_eq!(funding["equity"], funded_equity);
        assert_eq!(funding["available_margin"], funded_available);
        assert_eq!(funding["fees"], "0.10000000");
        assert_eq!(funding["occupied_margin"], "20.00000000");
        assert_eq!(funding["maintenance_required"], "11.00000000");
        let partial = account_at_operation(&completed, "FILL", 1);
        assert_eq!(partial["cash"], partial_cash);
        assert_eq!(partial["unrealized_pnl"], partial_pnl);
        assert_eq!(partial["occupied_margin"], "10.00000000");
        assert_eq!(partial["maintenance_required"], "5.50000000");
        let facts = |session: &CompletedSession| {
            session
                .facts()
                .iter()
                .map(|fact| fact.record())
                .collect::<Vec<_>>()
        };
        let replay = fixture.run();
        assert_eq!(replay.economic_result(), result);
        assert_eq!(facts(&replay), facts(&completed));

        let runtime = OnlyAlphaRuntime::new().unwrap();
        let mut task = runtime.backtest_perpetual(fixture.request()).unwrap();
        let after_accept = task.run(|event, outcome| {
            if let TradingEvent::Venue(fact) = event
                && fact.record()["kind"] == "ACCEPTED"
            {
                assert!(matches!(outcome, EventOutcome::VenueObserved));
                return Err(Error("pause after order acceptance".into()));
            }
            Ok(())
        });
        assert!(matches!(
            after_accept,
            Err(crate::TradingRunError::Consumption { error, .. })
                if error.0 == "pause after order acceptance"
        ));
        let after_funding_bar = task.run(|_, outcome| {
            if let EventOutcome::Market(outcome) = outcome
                && outcome.timestamp() == &stamp(BOUNDARY)
            {
                return Err(Error("pause after funding boundary bar".into()));
            }
            Ok(())
        });
        assert!(matches!(
            after_funding_bar,
            Err(crate::TradingRunError::Consumption { error, .. })
                if error.0 == "pause after funding boundary bar"
        ));
        assert!(matches!(
            task.run(|_, _| Ok(())).unwrap(),
            TradingRunState::Drained
        ));
        let batched = finish(task);
        assert_eq!(facts(&batched), facts(&completed));
        assert_eq!(batched.economic_result(), result);
    }
}

#[test]
fn loss_sizing_only_reduces_a_new_net_long_after_a_losing_round() {
    use OnlyPositionEffect::{Close, Open};
    use OnlyPositionSide::{Long, Short};

    // 两手多单从 100 跌至 90 并清仓。下一笔同样报两手，只有开多按半仓成交。
    for (side, expected) in [(Short, "2"), (Long, "1")] {
        let bars = [
            "100.00", "100.00", "90.00", "90.00", "90.00", "90.00", "90.00",
        ]
        .into_iter()
        .enumerate()
        .map(|(row, price)| bar(BOUNDARY - MINUTE + row as u64 * MINUTE, price))
        .collect();
        let orders = [
            (BOUNDARY - MINUTE, Long, Open, "2", "100"),
            (BOUNDARY + MINUTE, Long, Close, "2", "90"),
            (BOUNDARY + 2 * MINUTE, side, Open, "2", "90"),
            (BOUNDARY + 4 * MINUTE, side, Close, expected, "90"),
        ]
        .map(|(at, side, effect, quantity, limit)| OrderStep {
            at,
            side,
            effect,
            quantity,
            limit,
        });
        let fixture = BacktestFixture::with_economics(
            bars,
            &orders,
            reference_rows("0", BOUNDARY),
            venue_config(),
            vec![BOUNDARY + MICROSECOND],
            FixtureEconomics {
                loss_size_bps: Some(5000),
                expected_positions: &[(BOUNDARY + 4 * MINUTE, expected)],
                ..FixtureEconomics::default()
            },
        );
        let completed = fixture.run();
        let fills = trade_facts(&completed);
        assert_eq!(fills.len(), 4);
        assert_eq!(fills[2]["quantity"]["value"], expected);
        assert_eq!(fills[3]["quantity"]["value"], expected);
    }
}

#[test]
fn independent_equal_pnl_cycles_are_both_booked_in_perpetual_backtest() {
    let bars = [
        "100.00", "100.00", "110.00", "110.00", "100.00", "110.00", "110.00",
    ]
    .into_iter()
    .enumerate()
    .map(|(row, price)| bar(BOUNDARY - MINUTE + row as u64 * MINUTE, price))
    .collect();
    let orders = [
        (BOUNDARY - MINUTE, OnlyPositionEffect::Open, "100"),
        (BOUNDARY + MINUTE, OnlyPositionEffect::Close, "110"),
        (BOUNDARY + 2 * MINUTE, OnlyPositionEffect::Open, "100"),
        (BOUNDARY + 4 * MINUTE, OnlyPositionEffect::Close, "110"),
    ]
    .map(|(at, effect, limit)| OrderStep {
        at,
        side: OnlyPositionSide::Long,
        effect,
        quantity: "1",
        limit,
    });
    let fixture = BacktestFixture::with_economics(
        bars,
        &orders,
        reference_rows("0", BOUNDARY),
        venue_config(),
        vec![BOUNDARY + MICROSECOND],
        FixtureEconomics {
            opening_fee: "0.1",
            ..FixtureEconomics::default()
        },
    );
    let runtime = OnlyAlphaRuntime::new().unwrap();
    let mut task = runtime.backtest_perpetual(fixture.request()).unwrap();
    assert!(matches!(
        task.run(|_, _| Ok(())).unwrap(),
        TradingRunState::Drained
    ));
    let session = task.session();
    let original = session
        .retained_facts()
        .iter()
        .rev()
        .find(|fact| fact.input()["op"] == "FILL")
        .unwrap();
    let duplicate = Fact::decode(&original.input()["payload"]["broker"]["record"]).unwrap();
    let sequence = session.sequence();
    let state = session.state().unwrap();
    task.task.execution_mut().observe_venue(&duplicate).unwrap();
    let after_duplicate = task.session();
    assert_eq!(after_duplicate.sequence(), sequence);
    assert_eq!(after_duplicate.state().unwrap(), state);
    let completed = finish(task);
    let fills = trade_facts(&completed);
    assert_eq!(fills.len(), 4);
    assert_ne!(fills[1]["trade_id"], fills[3]["trade_id"]);
    assert_eq!(fills[1]["price"], fills[3]["price"]);
    assert_eq!(
        account_at_operation(&completed, "FILL", 1)["cash"],
        "104.85000000"
    );
    let result = completed.economic_result();
    assert_eq!(result["final_account"]["cash"], "109.70000000");
    assert_eq!(result["final_account"]["fees"], "0.30000000");
    assert_eq!(result["final_account"]["occupied_margin"], "0.00000000");
    assert_eq!(
        result["final_account"]["maintenance_required"],
        "0.00000000"
    );
    assert_eq!(fixture.run().economic_result(), result);
}

#[test]
fn perpetual_binding_rejects_replaced_native_entry_and_same_alias_factor() {
    let fixture = golden_fixture(OnlyPositionSide::Long, vec![BOUNDARY + MICROSECOND]);
    let runtime = OnlyAlphaRuntime::new().unwrap();
    let entry = Scripted::<true>::ENTRY_POINT;
    let definition = fixture.strategy.definition();
    let alternate = StrategyDefinition::new(
        StrategySchedule::InstrumentBarClose,
        digest(&registry().artifact_manifest(entry).unwrap()),
        definition.factors().clone(),
        definition.params().clone(),
        definition.input().clone(),
    )
    .unwrap();
    let alternate = registry().load(entry, alternate).unwrap();
    let mut request = fixture.request();
    request.strategy = &alternate;
    assert_eq!(
        runtime.backtest_perpetual(request).err().unwrap().0,
        "BACKTEST_REPLAY_PERPETUAL_RUN_BINDING"
    );
    let altered = [FrozenFactor {
        revision: fixture.factors[0].revision.clone(),
        expression: NamedFactorExpr::compile("close", "$close + 1").unwrap(),
    }];
    let mut request = fixture.request();
    request.factors = &altered;
    assert_eq!(
        runtime.backtest_perpetual(request).err().unwrap().0,
        "CALLBACK_FACTOR_BINDING"
    );
}

#[test]
fn perpetual_assembly_does_not_return_reusable_strategy_verification() {
    use onlyalpha_domain::{
        identifiers::OnlyInstrumentId,
        strategy::{NamedFactor, OrderIntent, ReadonlyAccountState},
    };

    struct Untrusted;

    impl crate::StrategyPort for Untrusted {
        fn decide(
            &self,
            _: &OnlyInstrumentId,
            _: &[NamedFactor],
            _: &ReadonlyAccountState,
        ) -> Result<Vec<OrderIntent>, Error> {
            panic!("unverified strategy must never reach a callback")
        }
    }

    let fixture = golden_fixture(OnlyPositionSide::Long, vec![BOUNDARY + MICROSECOND]);
    let runtime = OnlyAlphaRuntime::new().unwrap();
    let task = runtime.backtest_perpetual(fixture.request()).unwrap();
    assert_eq!(
        task.finish().err().unwrap().0,
        "BACKTEST_REPLAY_VENUE_INPUT_OPEN"
    );
    let task = runtime.backtest_perpetual(fixture.request()).unwrap();
    let (_, events, _, execution) = task.task.into_parts();
    let (replay, pending) = events.into_parts();
    assert!(pending.is_none() && replay.virtual_time().is_none());
    assert!(execution.owner().session().retained_facts().is_empty());
    let factors = fixture
        .factors
        .iter()
        .map(|factor| factor.expression.clone())
        .collect();
    let result = runtime.backtest_with_ports(
        replay,
        &fixture.configuration,
        factors,
        Untrusted,
        execution,
    );
    assert_eq!(
        result.err().unwrap().0,
        "PERPETUAL_VERIFIED_STRATEGY_REQUIRED"
    );
}

#[test]
fn perpetual_clock_gap_does_not_match_orders_or_read_the_next_bar_early() {
    let changed_at = BOUNDARY + 2 * MINUTE;
    let later_bar = changed_at + MINUTE;
    let future_funding = BOUNDARY + 60 * MINUTE;
    let orders = [OrderStep {
        at: BOUNDARY - MINUTE,
        side: OnlyPositionSide::Long,
        effect: OnlyPositionEffect::Open,
        quantity: "1",
        limit: "100",
    }];
    let run =
        |changed_price: &str, mark: &str, rate: &str, expected_fill_at: u64, final_cash: &str| {
            let mut rows = reference_rows("0.001", BOUNDARY);
            rows.as_array_mut().unwrap().push(funding_row(
                future_funding,
                future_funding,
                mark,
                rate,
                51,
            ));
            let fixture = BacktestFixture::new(
                vec![
                    bar(BOUNDARY - MINUTE, "100.00"),
                    bar(changed_at, changed_price),
                    bar(later_bar, "100.00"),
                    bar(future_funding + MINUTE, "100.00"),
                ],
                &orders,
                rows,
                venue_config(),
                vec![BOUNDARY + MICROSECOND, future_funding + MICROSECOND],
            );
            let mut decisions = Vec::new();
            let result = fixture.run_observing(|_, outcome| {
                if let EventOutcome::Market(bar) = outcome
                    && bar.timestamp() < &stamp(changed_at)
                {
                    decisions.push((
                        bar.timestamp().clone(),
                        bar.values().to_vec(),
                        bar.intents()
                            .iter()
                            .map(|decision| decision.intent().clone())
                            .collect::<Vec<_>>(),
                    ));
                }
                Ok(())
            });
            let fills = trade_facts(&result);
            assert_eq!(fills.len(), 1);
            assert_eq!(fills[0]["ts_event"]["unix_nanos"], expected_fill_at);
            assert_eq!(fills[0]["price"]["value"], "100.00");
            let funding = account_at_operation(&result, "FUNDING", 0);
            assert_eq!(funding["cash"], "100.00000000");
            assert_eq!(funding["occupied_margin"], "0.00000000");
            assert_eq!(funding["reserved_margin"], "10.00000000");
            assert_eq!(
                account_at_operation(&result, "FUNDING", 1)["cash"],
                final_cash
            );

            let mut prefix = Vec::new();
            for event in result.facts() {
                let raw = event.input();
                if raw["time"].as_u64().unwrap() >= changed_at {
                    break;
                }
                let context = &raw["payload"];
                let data = match raw["op"].as_str() {
                    Some("ADMIT") => json!({
                        "quantity":context["request"]["quantity"],
                        "price":context["request"]["price"],
                        "intent":context["request"]["execution_intent"],
                    }),
                    Some("MARK" | "FUNDING") => context["fact"].clone(),
                    Some("SUBMISSION") => context["outcome"].clone(),
                    Some("ACCEPT") => context["broker"]["record"]["kind"].clone(),
                    _ => panic!("unexpected economic input before the next BAR: {raw}"),
                };
                prefix.push(json!([raw["op"], raw["time"], data]));
            }
            assert_eq!(decisions.len(), 1);
            assert_eq!(decisions[0].2.len(), 1);
            (decisions, prefix, funding.clone())
        };
    assert_eq!(
        run("100.00", "120.00", "0.001", changed_at, "99.89000000"),
        run("110.00", "130.00", "0.002", later_bar, "99.82000000"),
    );
}

#[test]
fn fixed_limit_reentry_uses_the_filled_reduction_despite_another_proposal() {
    // 原卖单挂在 120。另一张委托分别覆盖拒单、两单合计清仓和未成交的增仓单。
    // 固定价、固定量，只配置普通信号冷却。清仓当根再次开仓必须被拦截。
    for (first, action, second, rejected) in [
        ("2", OnlyPositionEffect::Close, "119.999", true),
        ("1", OnlyPositionEffect::Close, "120", false),
        ("2", OnlyPositionEffect::Open, "90", false),
    ] {
        let bars = ["100.00", "100.00", "100.00", "100.00", "120.00", "120.00"]
            .into_iter()
            .enumerate()
            .map(|(row, price)| bar(BOUNDARY - MINUTE + row as u64 * MINUTE, price))
            .collect();
        let orders = [
            (BOUNDARY - MINUTE, OnlyPositionEffect::Open, "2", "100"),
            (BOUNDARY + MINUTE, OnlyPositionEffect::Close, first, "120"),
            (BOUNDARY + 2 * MINUTE, action, first, second),
            (BOUNDARY + 3 * MINUTE, OnlyPositionEffect::Open, "2", "120"),
        ]
        .map(|(at, effect, quantity, limit)| OrderStep {
            at,
            side: OnlyPositionSide::Long,
            effect,
            quantity,
            limit,
        });
        let fixture = BacktestFixture::with_economics(
            bars,
            &orders,
            reference_rows("0", BOUNDARY),
            venue_config(),
            vec![BOUNDARY + MICROSECOND],
            FixtureEconomics {
                signal_cooldown_bars: Some(2),
                ..FixtureEconomics::default()
            },
        );
        let mut denied = false;
        let result = fixture.run_observing(|_, event| {
            if let EventOutcome::Market(row) = event {
                if row.timestamp() == &stamp(BOUNDARY + 2 * MINUTE) {
                    assert_eq!(row.intents().len(), 1);
                    denied = row
                        .facts()
                        .iter()
                        .any(|f| f["kind"] == "PERPETUAL_ADMISSION_REJECTED");
                }
                if row.timestamp() == &stamp(BOUNDARY + 3 * MINUTE) {
                    assert!(row.intents().is_empty());
                }
            }
            Ok(())
        });
        assert_eq!(denied, rejected);
        assert_eq!(trade_facts(&result).len(), if first == "1" { 3 } else { 2 });
        let cancels: Vec<_> = result
            .facts()
            .iter()
            .map(|e| e.input())
            .filter(|e| e["op"] == "CANCEL")
            .collect();
        if action == OnlyPositionEffect::Open {
            assert_eq!(cancels.len(), 1);
            assert_eq!(cancels[0]["time"], BOUNDARY + 3 * MINUTE);
            assert_eq!(cancels[0]["payload"]["reason"], "risk-entry-cancel");
            let add = result
                .facts()
                .iter()
                .map(|e| e.input())
                .find(|e| e["op"] == "ADMIT" && e["time"] == BOUNDARY + 2 * MINUTE)
                .unwrap();
            assert_eq!(cancels[0]["payload"]["order"], add["payload"]["order"]);
        } else {
            assert!(cancels.is_empty());
        }
        assert_eq!(
            result.economic_result()["final_account"]["occupied_margin"],
            "0.00000000"
        );
    }
}

#[test]
fn scaling_in_keeps_an_existing_reduce_only_order_within_its_original_quantity() {
    let bars = ["100.00", "100.00", "100.00", "100.00", "100.00", "120.00"]
        .into_iter()
        .enumerate()
        .map(|(row, price)| bar(BOUNDARY - MINUTE + row as u64 * MINUTE, price))
        .collect();
    let orders = [
        (BOUNDARY - MINUTE, OnlyPositionEffect::Open, "1", "100"),
        (BOUNDARY + MINUTE, OnlyPositionEffect::Close, "1", "120"),
        (BOUNDARY + 2 * MINUTE, OnlyPositionEffect::Open, "2", "100"),
        (BOUNDARY + 3 * MINUTE, OnlyPositionEffect::Close, "3", "120"),
    ]
    .map(|(at, effect, quantity, limit)| OrderStep {
        at,
        side: OnlyPositionSide::Long,
        effect,
        quantity,
        limit,
    });
    let fixture = BacktestFixture::new(
        bars,
        &orders,
        reference_rows("0", BOUNDARY),
        venue_config(),
        vec![BOUNDARY + MICROSECOND],
    );
    let result = fixture.run();
    let fills: Vec<_> = trade_facts(&result)
        .into_iter()
        .map(|fill| {
            (
                fill["quantity"]["value"].as_str().unwrap(),
                fill["price"]["value"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(fills, [("1", "100.00"), ("2", "100.00"), ("1", "120.00")]);
    assert_eq!(result.economic_result()["execution"]["order_count"], 3);
    assert_eq!(
        result.economic_result()["final_account"]["occupied_margin"],
        "20.00000000"
    );
    assert_eq!(
        result.economic_result()["final_account"]["cash"],
        "109.80000000"
    );
}

#[test]
fn pending_funding_waits_for_the_original_fill_and_resumes_in_the_same_run() {
    let bars = ["100.00", "100.00", "100.00", "110.00", "110.00", "110.00"]
        .into_iter()
        .enumerate()
        .map(|(row, price)| bar(BOUNDARY - 2 * MINUTE + row as u64 * MINUTE, price))
        .collect();
    let orders = [
        (BOUNDARY - 2 * MINUTE, OnlyPositionEffect::Open, "1", "90"),
        (BOUNDARY - MINUTE, OnlyPositionEffect::Open, "2", "100"),
        (BOUNDARY, OnlyPositionEffect::Open, "1", "100"),
        (BOUNDARY + MINUTE, OnlyPositionEffect::Close, "2", "110"),
    ]
    .map(|(at, effect, quantity, limit)| OrderStep {
        at,
        side: OnlyPositionSide::Long,
        effect,
        quantity,
        limit,
    });
    let mut settings = venue_config();
    settings["latency"]["fill_ns"] = json!(2 * MICROSECOND);
    settings["latency"]["cancel_ns"] = json!(MICROSECOND);
    let mut rows = reference_rows("0.001", BOUNDARY);
    let opening_time = utc(BOUNDARY - 2 * MINUTE);
    rows[0]["facts"][0]["ts_event"] = json!(opening_time);
    rows[0]["facts"][0]["ts_init"] = json!(opening_time);
    let raw = json!({"at":opening_time,"price":"100.00"}).to_string();
    rows[0]["raw_sha256"] = json!(digest(raw.as_bytes()));
    rows[0]["raw"] = json!(raw);
    let fixture = BacktestFixture::with_economics(
        bars,
        &orders,
        rows,
        settings,
        vec![BOUNDARY + MICROSECOND, BOUNDARY + 2 * MICROSECOND],
        FixtureEconomics {
            expected_positions: &[(BOUNDARY + MINUTE, "2")],
            ..FixtureEconomics::default()
        },
    );
    let runtime = OnlyAlphaRuntime::new().unwrap();
    let mut task = runtime.backtest_perpetual(fixture.request()).unwrap();
    let paused = task.run(|event, output| {
        if let TradingEvent::Venue(fact) = event {
            assert_ne!(fact.record()["kind"], "TRADE");
        }
        if let EventOutcome::Market(outcome) = output
            && outcome.timestamp() == &stamp(BOUNDARY)
        {
            assert_eq!(outcome.intents().len(), 1);
            assert!(
                outcome
                    .facts()
                    .iter()
                    .any(|fact| { fact["reason"] == "MEMORY_PERPETUAL_FUNDING_UNRESOLVED" })
            );
            return Err(Error("pause at the funding boundary".into()));
        }
        Ok(())
    });
    assert!(matches!(
        paused,
        Err(crate::TradingRunError::Consumption { error, .. })
            if error.0 == "pause at the funding boundary"
    ));

    let session = task.session();
    let order = session
        .retained_facts()
        .iter()
        .find_map(|fact| {
            let input = fact.input();
            (input["op"] == "ADMIT" && input["time"] == BOUNDARY - 2 * MINUTE)
                .then(|| input["payload"]["order"].as_str().unwrap().to_owned())
        })
        .unwrap();
    let request = onlyalpha_domain::execution::OnlyCancelOrderRequest::from_record(&json!({
        "schema_version":1,
        "request_id":{"schema_version":1,"value":"cancel-before-funding"},
        "order_id":{"schema_version":1,"value":order},
        "reason":"cancel resting open while funding is pending",
        "metadata":{}
    }))
    .unwrap();
    let reserved = session.account_snapshot().unwrap();
    assert_eq!(reserved["reserved_margin"], "29.00000000");
    assert_eq!(reserved["cash"], "100.00000000");
    let before_cancel = session.sequence();
    let dispatch = task.request_cancel(&request).unwrap();
    assert_eq!(dispatch, onlyalpha_broker::CommandState::Known);
    assert_eq!(task.request_cancel(&request).unwrap(), dispatch);
    let session = task.session();
    assert_eq!(session.sequence(), before_cancel + 1);
    let cancel = session.retained_facts().last().unwrap().input();
    assert_eq!(cancel["op"], "CANCEL");
    assert_eq!(cancel["time"], BOUNDARY);
    let staged = session.account_snapshot().unwrap();
    assert_eq!(staged["reserved_margin"], reserved["reserved_margin"]);
    assert_eq!(staged["cash"], reserved["cash"]);

    let mut saw_cancel = false;
    let mut saw_boundary_trade = false;
    assert!(matches!(
        task.run(|event, output| {
            if let TradingEvent::Venue(fact) = event {
                assert!(matches!(output, EventOutcome::VenueObserved));
                let original = fact.record();
                if original["kind"] == "CANCELLED" {
                    assert!(!saw_cancel && !saw_boundary_trade);
                    assert_eq!(fact.order(), Some(request.order_id().value()));
                    assert_eq!(original["ts_event"], BOUNDARY + MICROSECOND);
                    assert_eq!(original["payload"]["filled"], "0");
                    assert_eq!(original["payload"]["filled_quote"], "0");
                    saw_cancel = true;
                } else if original["kind"] == "TRADE" && original["ts_event"] == BOUNDARY {
                    assert!(saw_cancel && !saw_boundary_trade);
                    assert_eq!(original["payload"]["fill"]["quantity"]["value"], "2");
                    saw_boundary_trade = true;
                }
            }
            Ok(())
        })
        .unwrap(),
        TradingRunState::Drained
    ));
    assert!(saw_cancel && saw_boundary_trade);
    let before_closed_cancel = task.session().sequence();
    let mut fresh = request.to_record();
    fresh["request_id"]["value"] = json!("cancel-after-drain");
    let fresh = onlyalpha_domain::execution::OnlyCancelOrderRequest::from_record(&fresh).unwrap();
    assert_eq!(
        task.request_cancel(&fresh).unwrap_err().0,
        "BACKTEST_REPLAY_VENUE_INPUT_CLOSED"
    );
    assert_eq!(task.session().sequence(), before_closed_cancel);
    let result = finish(task);
    let terminal = result
        .facts()
        .iter()
        .find(|entry| entry.input()["op"] == "TERMINAL")
        .unwrap();
    assert_eq!(terminal.input()["time"], BOUNDARY + MICROSECOND);
    assert_eq!(
        terminal.input()["payload"]["broker"]["record"]["kind"],
        "CANCELLED"
    );
    assert_eq!(
        account_at_operation(&result, "TERMINAL", 0)["reserved_margin"],
        "20.00000000"
    );
    assert_eq!(
        account_at_operation(&result, "TERMINAL", 0)["cash"],
        "100.00000000"
    );
    let funding: Vec<_> = result
        .facts()
        .iter()
        .filter(|entry| entry.input()["op"] == "FUNDING")
        .collect();
    assert_eq!(funding.len(), 1);
    assert_eq!(funding[0].input()["time"], BOUNDARY + 2 * MICROSECOND);
    let fill = result
        .facts()
        .iter()
        .find(|entry| entry.input()["op"] == "FILL")
        .unwrap();
    assert_eq!(fill.input()["time"], BOUNDARY + 2 * MICROSECOND);
    assert!(terminal.sequence() < fill.sequence() && fill.sequence() < funding[0].sequence());
    assert_eq!(trade_facts(&result)[0]["ts_event"]["unix_nanos"], BOUNDARY);
    assert_eq!(
        account_at_operation(&result, "FUNDING", 0)["cash"],
        "99.79000000"
    );
    assert_eq!(
        result.economic_result()["final_account"]["cash"],
        "109.69000000"
    );
}

#[test]
fn late_boundary_mark_is_only_used_for_its_funding_and_wrong_source_stays_unresolved() {
    for mismatch in [
        None,
        Some("source"),
        Some("data_version"),
        Some("instrument_id"),
    ] {
        let bars = ["100.00", "100.00", "130.00"]
            .into_iter()
            .enumerate()
            .map(|(row, price)| bar(BOUNDARY - MINUTE + row as u64 * MINUTE, price))
            .collect();
        let orders = [OrderStep {
            at: BOUNDARY - MINUTE,
            side: OnlyPositionSide::Long,
            effect: OnlyPositionEffect::Open,
            quantity: "2",
            limit: "100",
        }];
        let mut rows = reference_rows("0.001", BOUNDARY + 3 * MICROSECOND);
        let mut current = rows[1]["facts"][0].clone();
        current["fact_id"] = json!("mark-51");
        current["revision"] = json!(0);
        current["source_sequence"] = json!(51);
        current["provider_evidence_id"] = json!("source-row-8");
        current["ts_event"] = json!(utc(BOUNDARY + MICROSECOND));
        current["ts_init"] = current["ts_event"].clone();
        current["value"]["value"] = json!("130.00");
        let raw = json!({"at":current["ts_event"],"price":"130.00"}).to_string();
        let raw_sha256 = digest(raw.as_bytes());
        current["source_record_hash"] = json!(raw_sha256);
        rows.as_array_mut().unwrap().push(json!({
            "raw_sha256":raw_sha256,"raw":raw,"facts":[current],
        }));
        if let Some(field) = mismatch {
            for fact in rows[1]["facts"].as_array_mut().unwrap() {
                if field == "instrument_id" {
                    fact[field]["symbol"]["value"] = json!("OTHER-PERP");
                } else {
                    fact[field] = json!("OTHER");
                }
            }
        }
        let fixture = BacktestFixture::new(bars, &orders, rows, venue_config(), Vec::new());
        let runtime = OnlyAlphaRuntime::new().unwrap();
        let mut task = runtime.backtest_perpetual(fixture.request()).unwrap();
        let result = task.run(|_, _| Ok(()));
        let session = task.session();
        let account = session.account_snapshot().unwrap();
        let funding: Vec<_> = session
            .retained_facts()
            .iter()
            .filter(|entry| entry.input()["op"] == "FUNDING")
            .collect();
        if mismatch.is_none() {
            assert!(matches!(result.unwrap(), TradingRunState::Drained));
            assert_eq!(funding.len(), 1);
            assert_eq!(funding[0].input()["time"], BOUNDARY + MINUTE);
            assert_eq!(
                funding[0].input()["payload"]["mark_fact"]["value"]["value"],
                "110.00"
            );
            assert_eq!(account["cash"], "99.79000000");
        } else {
            assert!(
                matches!(
                    result,
                    Err(crate::TradingRunError::Source(ref error))
                        if error.0.contains("VENUE_FUNDING_UNRESOLVED")
                            && error.0.contains("EXECUTION_MARK_SCOPE")
                ),
                "{mismatch:?}: {result:?}"
            );
            assert!(funding.is_empty());
            assert_eq!(account["cash"], "99.90000000");
        }
        assert_eq!(account["unrealized_pnl"], "30.00000000");
        assert_eq!(account["maintenance_required"], "13.00000000");
    }
}

#[test]
fn funding_mark_and_rate_cannot_claim_one_origin_when_frozen_in_different_rows() {
    let bars = ["100.00", "100.00", "130.00"]
        .into_iter()
        .enumerate()
        .map(|(row, price)| bar(BOUNDARY - MINUTE + row as u64 * MINUTE, price))
        .collect();
    let orders = [OrderStep {
        at: BOUNDARY - MINUTE,
        side: OnlyPositionSide::Long,
        effect: OnlyPositionEffect::Open,
        quantity: "2",
        limit: "100",
    }];
    let mut rows = reference_rows("0.001", BOUNDARY + 3 * MICROSECOND);
    let rate = rows[1]["facts"].as_array_mut().unwrap().pop().unwrap();
    rows[1]["facts"][0]["revision"] = json!(0);
    let raw = r#"{"at":"2026-09-01T08:00:00Z","rate":"0.001"}"#;
    rows.as_array_mut().unwrap().push(json!({
        "raw_sha256": digest(raw.as_bytes()), "raw": raw, "facts": [rate]
    }));
    let fixture = BacktestFixture::new(bars, &orders, rows, venue_config(), Vec::new());
    let runtime = OnlyAlphaRuntime::new().unwrap();
    let mut task = runtime.backtest_perpetual(fixture.request()).unwrap();
    let result = task.run(|_, _| Ok(()));
    assert!(
        matches!(result, Err(crate::TradingRunError::Source(ref error))
            if error.0.contains("EXECUTION_SOURCE_ORIGINAL")),
        "{result:?}"
    );
    assert!(
        task.session()
            .retained_facts()
            .iter()
            .all(|entry| { entry.input()["op"] != "FUNDING" })
    );
    assert_eq!(
        task.session().account_snapshot().unwrap()["cash"],
        "99.90000000"
    );
}

#[test]
fn funding_waits_for_a_frozen_clock_or_bar_even_at_terminal_drain() {
    let close_at = BOUNDARY + MICROSECOND;
    let orders = [OrderStep {
        at: BOUNDARY - MINUTE,
        side: OnlyPositionSide::Long,
        effect: OnlyPositionEffect::Open,
        quantity: "2",
        limit: "100",
    }];
    for clocks in [vec![], vec![close_at]] {
        let expect_funding = !clocks.is_empty();
        let fixture = BacktestFixture::new(
            vec![bar(BOUNDARY - MINUTE, "100.00"), bar(BOUNDARY, "100.00")],
            &orders,
            reference_rows("0.001", close_at),
            venue_config(),
            clocks,
        );
        let runtime = OnlyAlphaRuntime::new().unwrap();
        let mut task = runtime.backtest_perpetual(fixture.request()).unwrap();
        let run = task.run(|_, _| Ok(()));
        let session = task.session();
        let account = session.account_snapshot().unwrap();
        let funding: Vec<_> = session
            .retained_facts()
            .iter()
            .filter(|entry| entry.input()["op"] == "FUNDING")
            .collect();
        if expect_funding {
            assert!(matches!(run.unwrap(), TradingRunState::Drained));
            assert_eq!(funding.len(), 1);
            assert_eq!(funding[0].input()["time"], close_at);
            assert_eq!(account["cash"], "99.79000000");
        } else {
            assert!(matches!(
                run,
                Err(crate::TradingRunError::Source(ref error))
                    if error.0.contains("VENUE_FUNDING_UNRESOLVED")
                        && error.0.contains("BROKER_ECONOMIC_PREFIX_UNPROVEN")
            ));
            assert!(funding.is_empty());
            assert_eq!(account["cash"], "99.90000000");
        }
        assert_eq!(account["unrealized_pnl"], "10.00000000");
        assert_eq!(account["maintenance_required"], "11.00000000");
    }
}

#[test]
fn competing_visible_rates_for_one_boundary_do_not_book_funding() {
    let bars = vec![
        bar(BOUNDARY - MINUTE, "100.00"),
        bar(BOUNDARY, "100.00"),
        bar(BOUNDARY + MINUTE, "110.00"),
    ];
    let orders = [OrderStep {
        at: BOUNDARY - MINUTE,
        side: OnlyPositionSide::Long,
        effect: OnlyPositionEffect::Open,
        quantity: "2",
        limit: "100",
    }];
    let mut rows = reference_rows("0.001", BOUNDARY);
    let mut competing = reference_rows("0.002", BOUNDARY)[1].clone();
    let [mark, funding] = competing["facts"].as_array_mut().unwrap().as_mut_slice() else {
        panic!("expected a funding and MARK pair");
    };
    mark["fact_id"] = json!("mark-51");
    funding["fact_id"] = json!("funding-51");
    for fact in [mark, funding] {
        fact["source_sequence"] = json!(51);
        fact["provider_evidence_id"] = json!("source-row-8");
    }
    rows.as_array_mut().unwrap().push(competing);
    let fixture = BacktestFixture::new(
        bars,
        &orders,
        rows,
        venue_config(),
        vec![BOUNDARY + MICROSECOND],
    );
    let runtime = OnlyAlphaRuntime::new().unwrap();
    let mut task = runtime.backtest_perpetual(fixture.request()).unwrap();
    let result = task.run(|_, _| Ok(()));
    assert!(
        matches!(
            result,
            Err(crate::TradingRunError::Source(ref error))
                if error.0.contains("VENUE_FUNDING_UNRESOLVED")
                    && error.0.contains("EXECUTION_FUNDING_CONFLICT")
        ),
        "{result:?}"
    );
    let session = task.session();
    let account = session.account_snapshot().unwrap();
    assert_eq!(account["cash"], "99.90000000");
    assert_eq!(account["unrealized_pnl"], "10.00000000");
    assert_eq!(account["maintenance_required"], "11.00000000");
    assert!(
        session
            .retained_facts()
            .iter()
            .all(|entry| entry.input()["op"] != "FUNDING")
    );
}

#[test]
fn funding_blocks_opening_when_available_collateral_falls_below_requirement() {
    let opening_at = BOUNDARY - MINUTE;
    let reserve_close_at = BOUNDARY;
    let new_risk_at = BOUNDARY + MINUTE;
    let close_fill_at = BOUNDARY + 3 * MINUTE;
    let orders = [
        (opening_at, OnlyPositionEffect::Open, "2", "100"),
        (reserve_close_at, OnlyPositionEffect::Close, "2", "120"),
        (new_risk_at, OnlyPositionEffect::Open, "8", "100"),
    ]
    .map(|(at, effect, quantity, limit)| OrderStep {
        at,
        side: OnlyPositionSide::Long,
        effect,
        quantity,
        limit,
    });
    for (rate, rejected, available) in [("0", false, "89.90000000"), ("0.1", true, "78.90000000")] {
        let bars = ["100.00", "100.00", "110.00", "100.00", "120.00"]
            .into_iter()
            .enumerate()
            .map(|(row, price)| bar(opening_at + row as u64 * MINUTE, price))
            .collect();
        let fixture = BacktestFixture::new(
            bars,
            &orders,
            reference_rows(rate, BOUNDARY),
            venue_config(),
            vec![BOUNDARY + MICROSECOND],
        );
        let mut observed_new_intent = false;
        let result = fixture.run_observing(|_, output| {
            if let EventOutcome::Market(outcome) = output
                && outcome.timestamp() == &stamp(new_risk_at)
            {
                assert_eq!(outcome.intents().len(), 1);
                assert_eq!(
                    outcome
                        .facts()
                        .iter()
                        .any(|fact| fact["reason"] == "EXECUTION_RISK_DENIED"),
                    rejected
                );
                observed_new_intent = true;
            }
            Ok(())
        });
        assert!(observed_new_intent);
        let funded = account_at_operation(&result, "FUNDING", 0);
        assert_eq!(funded["trade_available"], available);
        assert_eq!(funded["occupied_margin"], "20.00000000");

        let fills = trade_facts(&result);
        assert_eq!(fills.len(), if rejected { 2 } else { 3 });
        let close = fills.last().unwrap();
        assert_eq!(close["ts_event"]["unix_nanos"], close_fill_at);
        assert_eq!(close["quantity"]["value"], "2");
        assert_eq!(close["price"]["value"], "120.00");
        let same_close = |input: &Value| input["payload"]["order"] == close["order_id"]["value"];
        assert!(result.facts().iter().any(|applied| {
            let input = applied.input();
            same_close(input) && input["op"] == "ADMIT" && input["time"] == reserve_close_at
        }));
        assert!(
            result
                .facts()
                .iter()
                .map(|applied| applied.input())
                .take_while(|input| input["op"] != "FUNDING")
                .any(|input| same_close(input) && input["op"] == "ACCEPT")
        );
        if rejected {
            assert_eq!(funded["equity"], "98.90000000");
            let final_account = &result.economic_result()["final_account"];
            assert_eq!(final_account["cash"], "108.80000000");
            assert_eq!(final_account["occupied_margin"], "0.00000000");
            assert_eq!(final_account["maintenance_required"], "0.00000000");
        } else {
            assert_eq!(fills[1]["quantity"]["value"], "8");
        }
    }
}

#[test]
fn margin_tier_denial_keeps_the_pending_open_order_and_its_close_executable() {
    let first_at = BOUNDARY + MINUTE;
    let denied_at = BOUNDARY + 2 * MINUTE;
    let filled_at = BOUNDARY + 3 * MINUTE;
    let closed_at = BOUNDARY + 4 * MINUTE;
    let orders = [
        (first_at, OnlyPositionEffect::Open, "90"),
        (denied_at, OnlyPositionEffect::Open, "100"),
        (filled_at, OnlyPositionEffect::Close, "110"),
    ]
    .map(|(at, effect, limit)| OrderStep {
        at,
        side: OnlyPositionSide::Long,
        effect,
        quantity: "2",
        limit,
    });
    let lower = json!({
        "lower_bound":"0", "upper_bound":"150",
        "initial_slope":"0.2", "initial_intercept":"0",
        "maintenance_slope":"0.1", "maintenance_intercept":"0"
    });
    let higher = json!({
        "lower_bound":"150", "upper_bound":"1000",
        "initial_slope":"0.3", "initial_intercept":"-15",
        "maintenance_slope":"0.1", "maintenance_intercept":"0"
    });
    for (segments, reason) in [
        (json!([lower]), "EXECUTION_MARGIN_NOTIONAL_DOMAIN"),
        (json!([lower, higher]), "EXECUTION_EXISTING_MARGIN_COVERAGE"),
    ] {
        let bars = ["105.00", "105.00", "105.00", "105.00", "90.00", "110.00"]
            .into_iter()
            .enumerate()
            .map(|(row, price)| bar(BOUNDARY - MINUTE + row as u64 * MINUTE, price))
            .collect();
        let fixture = BacktestFixture::with_economics(
            bars,
            &orders,
            reference_rows("0", BOUNDARY),
            venue_config(),
            vec![BOUNDARY + MICROSECOND],
            FixtureEconomics {
                expected_positions: &[(filled_at, "2")],
                margin_segments: Some(segments),
                ..FixtureEconomics::default()
            },
        );
        let mut denied = false;
        let completed = fixture.run_observing(|_, outcome| {
            if let EventOutcome::Market(outcome) = outcome
                && outcome.timestamp() == &stamp(denied_at)
            {
                assert_eq!(outcome.intents().len(), 1);
                assert!(outcome.facts().iter().any(|fact| {
                    fact["kind"] == "PERPETUAL_ADMISSION_REJECTED" && fact["reason"] == reason
                }));
                denied = true;
            }
            Ok(())
        });
        assert!(denied);
        let admissions: Vec<_> = completed
            .facts()
            .iter()
            .map(|entry| entry.input())
            .filter(|input| input["op"] == "ADMIT")
            .collect();
        assert_eq!(admissions.len(), 2);
        assert_eq!(admissions[0]["time"], first_at);
        assert_eq!(admissions[1]["time"], filled_at);
        assert_eq!(
            account_at_operation(&completed, "ACCEPT", 0)["reserved_margin"],
            "18.00000000"
        );
        let fills = trade_facts(&completed);
        assert_eq!(fills.len(), 2);
        for (index, (at, price)) in [(filled_at, "90.00"), (closed_at, "110.00")]
            .into_iter()
            .enumerate()
        {
            assert_eq!(fills[index]["ts_event"]["unix_nanos"], at);
            assert_eq!(fills[index]["quantity"]["value"], "2");
            assert_eq!(fills[index]["price"]["value"], price);
            assert_eq!(
                fills[index]["order_id"]["value"],
                admissions[index]["payload"]["order"]
            );
        }
        let final_account = &completed.economic_result()["final_account"];
        assert_eq!(final_account["cash"], "119.80000000");
        assert_eq!(final_account["fees"], "0.20000000");
        assert_eq!(final_account["reserved_margin"], "0.00000000");
        assert_eq!(final_account["occupied_margin"], "0.00000000");
    }
}
