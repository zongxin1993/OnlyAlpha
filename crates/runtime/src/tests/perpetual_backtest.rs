use crate::{
    CompletedSession, EventOutcome, ExecutionPort, NamedFactorExpr, OnlyAlphaRuntime, RunBinding,
    RunConfiguration, TradingEvent, TradingRunState,
    session::fingerprint,
    trading::{
        backtest::{
            PerpetualBacktestRequest, PerpetualBacktestTask, SingleInstrumentReplay, Source,
        },
        callback::FrozenFactor,
    },
};
use onlyalpha_broker::{Fact, Scope};
use onlyalpha_broker_virtual::VirtualBroker;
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
            "scripted contract order",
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
    opening_fee: &'a str,
    expected_positions: &'a [(u64, &'a str)],
    margin_segments: Option<Value>,
}

impl Default for FixtureEconomics<'_> {
    fn default() -> Self {
        Self {
            opening_fee: "0.05",
            expected_positions: &[],
            margin_segments: None,
        }
    }
}

fn venue_config() -> Value {
    json!({"matching":{"type":"NEXT_BAR_LINEAR_PERPETUAL"}})
}

fn registry() -> &'static NativeInstrumentRegistry {
    static REGISTRY: OnceLock<&'static NativeInstrumentRegistry> = OnceLock::new();
    static ENTRIES: [NativeInstrumentEntry; 2] = [
        NativeInstrumentEntry::of::<Scripted<false>>(),
        NativeInstrumentEntry::of::<Scripted<true>>(),
    ];
    REGISTRY.get_or_init(|| NativeInstrumentRegistry::install(&"a".repeat(64), &ENTRIES).unwrap())
}

fn calendar() -> OnlyTradingCalendar {
    OnlyTradingCalendar::from_record(&json!({
        "schema_version":1,"calendar_id":{"schema_version":1,"value":"perpetual"},
        "venue_id":{"schema_version":1,"value":"TST"},
        "timezone":{"schema_version":1,"name":"UTC"},
        "sessions":[{"schema_version":1,"name":"regular","opens_at":"00:00:00","closes_at":"23:59:59",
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
        let start = OnlyTimestamp::from_datetime(*bars[0].bar_start());
        let end = OnlyTimestamp::from_datetime(*bars.last().unwrap().bar_end());
        let terminal_at = i64::try_from(end.unix_nanos()).unwrap() + 1_000;
        let source = Source::new(
            &"b".repeat(64),
            &"c".repeat(64),
            &"d".repeat(64),
            "synthetic-v1",
            1,
            bars.len() as u64,
        )
        .unwrap();
        let replay = SingleInstrumentReplay::new(source, bars, &start).unwrap();
        let calendar = calendar();
        let factors = vec![FrozenFactor {
            revision: "e".repeat(64),
            expression: NamedFactorExpr::compile("close", "$close").unwrap(),
        }];
        let entry = Scripted::<false>::ENTRY_POINT;
        let mut parameters = std::collections::BTreeMap::new();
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
        config["instruments"][0]["multiplier"] = json!("0.5");
        let terms = &mut config["perpetual"];
        terms["currency"] = currency;
        terms["multiplier"] = json!("0.5");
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
        policy["contract_multiplier"] = json!("0.5");
        policy["margin_segments"] = terms["margin_segments"].clone();
        let policy_body = policy.to_string();
        let policy_sha = digest(policy_body.as_bytes());
        let rules =
            OnlyStaticLimitRules::from_compiled_policy_json(&policy_body, &policy_sha).unwrap();
        terms["compiled_policy_json"] = json!(policy_body);
        terms["policy_fingerprint"] = json!(policy_sha);
        terms["limit_rules"] = rules.to_record();
        terms["limit_rules_fingerprint"] = json!(rules.content_fingerprint());
        terms["source_cut_sha256"] = json!(fingerprint(&rows));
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
        let runtime = OnlyAlphaRuntime::new().unwrap();
        let mut task = runtime.backtest_perpetual(self.request()).unwrap();
        assert!(matches!(
            task.run(on_event).unwrap(),
            TradingRunState::Drained
        ));
        finish(task)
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
        .filter_map(|fact| {
            (fact.input()["op"] == "FILL")
                .then(|| &fact.input()["payload"]["broker"]["record"]["payload"]["fill"])
        })
        .collect()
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
