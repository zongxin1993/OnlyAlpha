use super::{
    BacktestAttributionSelection, BacktestFinishError, BacktestRequest, CompletedCallbackBacktest,
    ExecutionBinding, FrozenReplay, Inputs, MarketInput, NextOpenPolicy, Source,
    single_instrument_input_binding,
};
use crate::trading::{bar_support, memory_run as fixture};
use crate::{OnlyAlphaRuntime, RunBinding, TradingRunError, trading::callback::FrozenFactor};
use onlyalpha_domain::{
    base::OnlyDomainModel,
    calendar::OnlyTradingCalendar,
    market::OnlyBar,
    value::{OnlyPrice, OnlyQuantity},
};
use onlyalpha_execution::Error;
use onlyalpha_strategy::{
    callback::{
        CallbackStrategy, InstrumentContext, InstrumentDecision, PortfolioContext,
        PortfolioDecision, StrategyError, StrategyResult, StrategySchedule,
    },
    definition::{FactorBinding, StrategyDefinition},
};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicUsize, Ordering};

struct Strategy {
    definition: StrategyDefinition,
    execution: String,
    fail: bool,
    calls: AtomicUsize,
}

impl CallbackStrategy for Strategy {
    fn definition(&self) -> &StrategyDefinition {
        &self.definition
    }
    fn execution_fingerprint(&self) -> &str {
        &self.execution
    }

    fn on_bar(&self, ctx: &InstrumentContext<'_>) -> StrategyResult<InstrumentDecision> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        if self.fail {
            return Err(StrategyError::Callback("test callback failure".into()));
        }
        let Some(price) = ctx.factors.get("close")? else {
            return InstrumentDecision::hold("close unavailable");
        };
        let Some((_, quantity)) = [
            ("2", "2"),
            ("3", "5"),
            ("4", "1"),
            ("5", "0"),
            ("99", "6"),
            ("100", "7"),
        ]
        .into_iter()
        .find(|(close, _)| *price == close.parse().unwrap()) else {
            return InstrumentDecision::hold("no target");
        };
        InstrumentDecision::target_quantity(quantity.parse().unwrap(), "test target")
    }

    fn on_rebalance(&self, _: &PortfolioContext<'_>) -> StrategyResult<PortfolioDecision> {
        unreachable!()
    }
}

struct Case {
    fixture: fixture::Fixture,
    strategy: Strategy,
    factors: Vec<FrozenFactor>,
    attribution_economics: bool,
}

impl Case {
    fn new(prices: &[&str], cash: &str, late: bool) -> Self {
        Self::with_economics(prices, cash, late, false)
    }

    fn with_economics(
        prices: &[&str],
        cash: &str,
        late: bool,
        attribution_economics: bool,
    ) -> Self {
        let mut fixture = fixture::parts(cash, false, prices);
        let source = fixture.inputs.records()[0].source().to_owned();
        let rows = fixture
            .inputs
            .records()
            .iter()
            .enumerate()
            .map(|(index, input)| {
                let mut bar = input.bar().to_record();
                if !late {
                    bar["ts_init"] = bar["ts_event"].clone();
                } else {
                    let end = onlyalpha_domain::time::OnlyTimestamp::from_datetime(
                        *input.bar().bar_end(),
                    );
                    bar["ts_init"] = json!(
                        onlyalpha_domain::time::OnlyTimestamp::from_unix_nanos(
                            end.unix_nanos() + 1_000
                        )
                        .to_datetime_exact()
                        .unwrap()
                        .to_string()
                    );
                }
                if attribution_economics && index == 3 {
                    bar["open"]["value"] = json!("100.00");
                    bar["low"]["value"] = json!("100.00");
                }
                MarketInput::new(
                    &source,
                    input.sequence(),
                    "recorded",
                    OnlyBar::from_record(&bar).unwrap(),
                )
                .unwrap()
            })
            .collect::<Vec<_>>();
        let bar = rows[0].bar();
        let calendar =
            OnlyTradingCalendar::from_record(&fixture.spec.policy_settings["calendar"]).unwrap();
        let input_binding = single_instrument_input_binding(
            bar.instrument_id(),
            bar.bar_type().semantic(),
            &calendar,
        )
        .unwrap();
        let factors: Vec<_> = [
            ("close", "$close"),
            ("mean3", "Mean($close, 3)"),
            ("undefined", "$close / ($close - $close)"),
        ]
        .into_iter()
        .map(|(alias, expr)| FrozenFactor {
            revision: onlyalpha_execution::digest(alias.as_bytes()),
            expression: crate::NamedFactorExpr::compile(alias, expr).unwrap(),
        })
        .collect();
        let definition = StrategyDefinition::new(
            StrategySchedule::InstrumentBarClose,
            "e".repeat(64),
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
            Default::default(),
            input_binding,
        )
        .unwrap();
        let strategy = Strategy {
            definition,
            execution: "d".repeat(64),
            fail: false,
            calls: AtomicUsize::new(0),
        };
        let source = Source::new(
            &source,
            fixture.panel.snapshot(),
            &"2".repeat(64),
            "recorded",
            0,
            rows.len() as u64,
        )
        .unwrap();
        fixture.inputs = Inputs::new(vec![source], rows).unwrap();
        let spec = &mut fixture.spec;
        let resolver = if attribution_economics {
            AttributionPolicy::binding_for(&fixture.policy)
        } else {
            fixture.policy.binding()
        };
        let execution = ExecutionBinding::new(
            &spec.configuration,
            &spec.policy_settings,
            spec.initial_ns,
            &spec.cluster,
            &resolver,
            &fixture.venue,
            &fixture.panel,
        )
        .unwrap();
        spec.binding = RunBinding::for_callback(
            &spec.configuration,
            &"b".repeat(64),
            &fixture.inputs.fingerprint(),
            spec.configuration.record()["profiles"][&spec.cluster]["revision"]
                .as_str()
                .unwrap(),
            strategy.definition.fingerprint(),
            &strategy.execution,
        )
        .unwrap()
        .with_execution_fingerprint(execution.fingerprint())
        .unwrap();
        Self {
            fixture,
            strategy,
            factors,
            attribution_economics,
        }
    }

    fn request(&self) -> BacktestRequest<'_> {
        let f = &self.fixture;
        BacktestRequest {
            replay: FrozenReplay::new(&f.panel, f.panel.snapshot(), f.panel.content_digest())
                .unwrap(),
            spec: &f.spec,
            inputs: &f.inputs,
            factors: &self.factors,
            strategy: &self.strategy,
            venue: &f.venue,
        }
    }

    fn policy(&self) -> Box<dyn NextOpenPolicy> {
        let policy = fixture::Policy {
            cfg: self.fixture.policy.cfg.clone(),
            denied: false,
        };
        if self.attribution_economics {
            Box::new(AttributionPolicy(policy))
        } else {
            Box::new(policy)
        }
    }

    fn run(&self) -> CompletedCallbackBacktest {
        let mut task = OnlyAlphaRuntime::new()
            .unwrap()
            .backtest_callback(self.request(), self.policy())
            .unwrap();
        task.run(|_, _| Ok(())).unwrap();
        task.finish().unwrap()
    }

    fn prepare_error(&self) -> Error {
        OnlyAlphaRuntime::new()
            .unwrap()
            .backtest_callback(self.request(), self.policy())
            .err()
            .unwrap()
    }

    fn run_with_attribution(
        &self,
        selection: BacktestAttributionSelection,
    ) -> Result<CompletedCallbackBacktest, Error> {
        let mut task = OnlyAlphaRuntime::new()?.backtest_callback(self.request(), self.policy())?;
        task.run(|_, _| Ok(()))
            .map_err(|error| Error(error.to_string()))?;
        task.finish_with_attribution(selection)
    }

    fn select(&self, start: usize, end: usize) -> BacktestAttributionSelection {
        let inputs = self.fixture.inputs.records();
        BacktestAttributionSelection::new(inputs[start].identity(), inputs[end].identity()).unwrap()
    }
}

struct AttributionPolicy(fixture::Policy);

impl AttributionPolicy {
    fn binding_for(base: &fixture::Policy) -> Value {
        let mut binding = base.binding();
        binding["kind"] = json!("CONTROLLED_ATTRIBUTION_FEE");
        binding["charge"] = json!("5.00");
        binding
    }
}

impl NextOpenPolicy for AttributionPolicy {
    fn binding(&self) -> Value {
        Self::binding_for(&self.0)
    }

    fn analytical_entry_quote(
        &self,
        price: &OnlyPrice,
        quantity: &OnlyQuantity,
        context: &Value,
    ) -> Result<Value, Error> {
        let mut quote = self.0.analytical_entry_quote(price, quantity, context)?;
        quote["charges"]["amount"] = json!("5.00");
        quote["policy_fingerprint"] = json!(super::hash(&self.binding()));
        Ok(quote)
    }

    fn admission(&self, order: &Value, price: &OnlyPrice, context: &Value) -> Result<Value, Error> {
        let mut admission = self.0.admission(order, price, context)?;
        admission["fee_budget"] = json!("5.00");
        Ok(admission)
    }

    fn fill(
        &self,
        order: &Value,
        price: &OnlyPrice,
        quantity: &OnlyQuantity,
        context: &Value,
    ) -> Result<Value, Error> {
        let mut fill = self.0.fill(order, price, quantity, context)?;
        fill["charge_target"] = json!("5.00");
        Ok(fill)
    }
}

fn rows<'a>(run: &'a CompletedCallbackBacktest, family: &str) -> Vec<&'a Value> {
    run.execution_facts()
        .iter()
        .filter(|row| row["family"] == family)
        .map(|row| &row["body"])
        .collect()
}

#[test]
fn finite_callback_replays_exact_targets_original_open_fills_and_ending_state() {
    let case = Case::new(
        &["1.00", "2.00", "3.00", "4.00", "5.00", "6.00", "2.00"],
        "100.00",
        false,
    );
    let run = case.run();
    let bars = rows(&run, "BAR");
    assert_eq!(bars[0]["policy"]["status"], "WARMUP");
    assert!(bars[0]["raw_signal"]["decision"].is_null());
    assert_eq!(
        bars[1]["raw_signal"]["factors"]["mean3"]["missing"],
        "warmup"
    );
    assert_eq!(
        bars[1]["raw_signal"]["factors"]["undefined"]["missing"],
        "missing-observation"
    );
    assert_eq!(bars[5]["policy"]["status"], "HOLD");
    let opens = rows(&run, "OPEN");
    assert_eq!(opens.len(), 7);
    for (index, side, quantity, price) in [
        (2, "BUY", "2", "3.00"),
        (3, "BUY", "3", "4.00"),
        (4, "SELL", "4", "5.00"),
        (5, "SELL", "1", "6.00"),
    ] {
        let open = opens[index];
        let facts = open["venue_facts"].as_array().unwrap();
        assert_eq!(open["status"], "FILLED");
        assert_eq!(open["signal"]["source_sequence"], index);
        assert_eq!(open["signal"]["side"], side);
        assert_eq!(open["execution_price"]["value"], price);
        assert_eq!(facts[0]["kind"], "ACCEPTED");
        assert_eq!(facts[1]["kind"], "TRADE");
        assert_eq!(facts[1]["payload"]["fill"]["quantity"]["value"], quantity);
        assert_eq!(facts[1]["ts_event"], open["opening"]["time"]["unix_nanos"]);
    }
    assert_eq!(rows(&run, "END")[0]["signal"]["reason"], "INPUT_EXHAUSTED");
    let economic = run.session().economic_result();
    assert_eq!(economic["execution"]["trade_count"], 4);
    assert_eq!(economic["final_account"]["cash"], "104.00");
    let second = case.run();
    assert_eq!(run.execution_facts(), second.execution_facts());
    assert_eq!(run.close_curve(), second.close_curve());
    assert_eq!(economic, second.session().economic_result());
    let mut changed = case.request();
    let mut strategy = case.strategy.definition.to_record();
    strategy["artifact_sha256"] = json!("a".repeat(64));
    let strategy = Strategy {
        definition: StrategyDefinition::from_record(&strategy).unwrap(),
        execution: case.strategy.execution.clone(),
        fail: false,
        calls: AtomicUsize::new(0),
    };
    changed.strategy = &strategy;
    assert!(run.verify(&changed, &*case.policy()).is_err());
}

#[test]
fn attribution_replays_selected_closes_and_includes_the_following_open_at_the_same_instant() {
    let case = Case::with_economics(
        &["98.00", "99.00", "100.00", "110.00", "120.00"],
        "1005.00",
        false,
        true,
    );
    let selection = case.select(2, 3);
    let completed = case.run_with_attribution(selection.clone()).unwrap();
    let calls = case.strategy.calls.load(Ordering::Relaxed);
    let evidence = completed.attribution_window().unwrap();
    let start = evidence.start();
    let end = evidence.end();
    assert_eq!(start.owner().equity(), &"1000".parse().unwrap());
    assert_eq!(start.owner().cash(), &"400".parse().unwrap());
    assert_eq!(
        start.owner().positions()[0].market_value,
        "600".parse().unwrap()
    );
    assert_eq!(end.owner().equity(), &"1065".parse().unwrap());
    assert_eq!(
        end.owner().positions()[0].market_value,
        "770".parse().unwrap()
    );
    assert_eq!(end.owner().ledger().equity, "1065".parse().unwrap());
    assert_eq!(
        start.market_identity(),
        case.fixture.inputs.records()[2].identity()
    );
    assert_eq!(
        end.market_identity(),
        case.fixture.inputs.records()[3].identity()
    );
    let [fee] = evidence.fees() else {
        panic!("expected exactly one fee in the window")
    };
    assert_eq!(fee.owner().charges, "5".parse().unwrap());
    assert_eq!(fee.owner().rebates, "0".parse().unwrap());
    assert_eq!(fee.time_nanos(), start.time_nanos());
    assert!(fee.event_ordinal() > start.event_ordinal());
    assert!(fee.event_ordinal() < end.event_ordinal());
    assert!(evidence.account_no_external_flows());
    assert!(evidence.ledger_no_capital_flows());
    assert!(evidence.end_reconciliation_source().is_none());
    assert_eq!(calls, case.strategy.calls.load(Ordering::Relaxed));

    let rebuilt = case.run_with_attribution(selection).unwrap();
    let again = rebuilt.attribution_window().unwrap();
    assert_eq!(evidence.run_fingerprint(), again.run_fingerprint());
    assert_eq!(start.identity(), again.start().identity());
    assert_eq!(end.identity(), again.end().identity());
    assert_eq!(
        fee.owner().fee_instruction,
        again.fees()[0].owner().fee_instruction
    );
    assert_eq!(
        completed.session().economic_result(),
        rebuilt.session().economic_result()
    );
    assert_eq!(
        completed.session().economic_result(),
        case.run().session().economic_result()
    );
}

#[test]
fn attribution_distinguishes_cash_only_closes_and_refuses_foreign_or_unusable_selectors() {
    let case = Case::new(&["9.00", "10.00", "11.00", "12.00"], "100.00", false);
    let completed = case.run_with_attribution(case.select(1, 3)).unwrap();
    let evidence = completed.attribution_window().unwrap();
    assert_ne!(evidence.start().identity(), evidence.end().identity());
    assert_eq!(evidence.start().owner().execution_prefix(), 0);
    assert_eq!(evidence.end().owner().execution_prefix(), 0);
    assert!(evidence.start().owner().positions().is_empty());
    assert_eq!(evidence.start().owner().cash(), &"100".parse().unwrap());
    assert!(evidence.start().owner().valuation_source_ref().is_none());
    assert!(evidence.fees().is_empty());
    assert!(evidence.end_reconciliation_source().is_some());
    assert!(case.run().attribution_window().is_none());

    for (selection, reason) in [
        (case.select(0, 2), "BACKTEST_REPLAY_ATTRIBUTION_START_CLOSE"),
        (case.select(3, 1), "BACKTEST_REPLAY_ATTRIBUTION_CLOSE_ORDER"),
        (
            BacktestAttributionSelection::new(
                "7".repeat(64),
                case.fixture.inputs.records()[2].identity(),
            )
            .unwrap(),
            "BACKTEST_REPLAY_ATTRIBUTION_START_CLOSE",
        ),
    ] {
        assert_eq!(
            case.run_with_attribution(selection).err().unwrap().0,
            reason
        );
    }
    let task = OnlyAlphaRuntime::new()
        .unwrap()
        .backtest_callback(case.request(), case.policy())
        .unwrap();
    assert!(task.finish_with_attribution(case.select(1, 2)).is_err());
}

#[test]
fn typed_backtest_binds_replay_broker_and_economic_results() {
    typed_cash_round_trip(false);
}

#[test]
fn next_open_cash_requires_frozen_model_and_checkpoint6_in_both_passes() {
    typed_cash_round_trip(true);
}

fn typed_cash_round_trip(finite: bool) {
    use super::{BoundCallbackBacktest, SingleInstrumentReplay};
    use crate::RunConfiguration;
    use onlyalpha_broker::Scope;
    use onlyalpha_broker_virtual::NextOpenBroker;
    use onlyalpha_domain::{
        instrument::OnlyInstrument,
        time::OnlyTimestamp,
        value::{OnlyCurrency, OnlyMoney, OnlyQuantity},
    };

    let case = Case::new(
        &["1.00", "2.00", "3.00", "4.00", "5.00", "6.00"],
        "100.00",
        false,
    );
    let f = &case.fixture;
    let bars: Vec<_> = f
        .inputs
        .records()
        .iter()
        .map(|input| input.bar().clone())
        .collect();
    let source = Source::new(
        f.inputs.records()[0].source(),
        f.panel.snapshot(),
        &"2".repeat(64),
        "recorded",
        0,
        bars.len() as u64,
    )
    .unwrap();
    let start = OnlyTimestamp::from_datetime(*bars[1].bar_start());
    assert!(
        SingleInstrumentReplay::new(
            source.clone(),
            bars.clone(),
            &OnlyTimestamp::from_datetime(*bars.last().unwrap().bar_end())
        )
        .is_err()
    );
    let replay = SingleInstrumentReplay::new(source, bars, &start).unwrap();
    assert_eq!(replay.panel().warmup(), 1);
    assert_eq!(replay.panel().periods(), 6);

    let config = f.spec.configuration.record();
    let mut instrument = serde_json::from_str::<Value>(
        include_str!("../../../../test-data/domain/instrument-records-v2.jsonl")
            .lines()
            .next()
            .unwrap(),
    )
    .unwrap()["record"]
        .clone();
    instrument["quote_currency"] = config["currency"].clone();
    instrument["settlement_currency"] = config["currency"].clone();
    instrument["quantity_precision"] = json!(5);
    instrument["step_size"]["precision"] = json!(5);
    let instrument = OnlyInstrument::from_record(&instrument).unwrap();
    let currency = OnlyCurrency::from_record(&config["currency"]).unwrap();
    let money = |amount: &str| OnlyMoney::new(amount.parse().unwrap(), currency.clone()).unwrap();
    let generation = "a".repeat(64);
    let scope = Scope::backtest(
        &"engine".parse().unwrap(),
        &"runtime".parse().unwrap(),
        &"gateway".parse().unwrap(),
        &"account".parse().unwrap(),
        &generation,
    )
    .unwrap();
    let broker = NextOpenBroker::new(
        scope,
        &f.venue.artifact,
        money("100"),
        "1".parse().unwrap(),
        "1".parse().unwrap(),
    )
    .unwrap();
    let cluster = f.spec.cluster.parse().unwrap();
    let configure = |initial: &OnlyMoney, capital: &OnlyMoney, definition: &StrategyDefinition| {
        let constructor = if finite {
            RunConfiguration::next_open_cash_backtest
        } else {
            RunConfiguration::cash_backtest
        };
        constructor(
            broker.scope(),
            &instrument,
            initial,
            &cluster,
            capital,
            definition,
        )
    };
    let definition = &case.strategy.definition;
    assert!(configure(broker.initial_cash(), &money("101"), definition).is_err());
    let configuration = configure(broker.initial_cash(), &money("100"), definition).unwrap();
    if finite {
        assert_eq!(configuration.record()["schema_version"], 5);
        assert_eq!(configuration.record()["account_checkpoint_version"], 6);
        assert!(RunConfiguration::from_record(configuration.record().clone()).is_err());
    }
    let policy = fixture::Policy {
        cfg: configuration.record().clone(),
        denied: false,
    };
    let calendar = OnlyTradingCalendar::from_record(&f.spec.policy_settings["calendar"]).unwrap();
    let baseline = OnlyQuantity::new("4".parse().unwrap(), 5).unwrap();
    let bind = |configuration| {
        BoundCallbackBacktest::new(
            &replay,
            &broker,
            configuration,
            &calendar,
            &baseline,
            &generation,
            &case.strategy,
            &policy,
        )
    };
    assert!(bind(configure(&money("200"), &money("200"), definition).unwrap()).is_err());
    let other_definition = StrategyDefinition::new(
        definition.schedule(),
        "f".repeat(64),
        definition.factors().clone(),
        Default::default(),
        definition.input().clone(),
    )
    .unwrap();
    let wrong_revision =
        configure(broker.initial_cash(), &money("100"), &other_definition).unwrap();
    assert!(matches!(
        bind(wrong_revision),
        Err(error) if error.to_string().contains("CALLBACK_RUN_BINDING")
    ));
    let run = bind(configuration.clone()).unwrap();
    if finite {
        let request = run.request(&case.factors).unwrap();
        let binding = &request.spec.binding;
        assert!(crate::Session::new(&configuration, binding).is_err());
        assert!(
            onlyalpha_execution::WorkingState::for_run(
                configuration.record().clone(),
                binding.fingerprint()
            )
            .is_err()
        );
        assert!(onlyalpha_execution::Components::new(configuration.record().clone()).is_err());
    }
    let mut task = OnlyAlphaRuntime::new()
        .unwrap()
        .backtest_callback(
            run.request(&case.factors).unwrap(),
            Box::new(fixture::Policy {
                cfg: policy.cfg.clone(),
                denied: policy.denied,
            }),
        )
        .unwrap();
    task.run(|_, _| Ok(())).unwrap();
    let result = task.finish().unwrap();
    assert_eq!(
        result.session().account_checkpoint()["schema_version"],
        if finite { 6 } else { 5 }
    );
    if finite {
        let bytes = result.completion_bytes().unwrap();
        let runtime = OnlyAlphaRuntime::new().unwrap();
        let request = run.request(&case.factors).unwrap();
        let proof = runtime
            .verify_callback_completion(&request, &policy, &bytes)
            .unwrap();
        assert_eq!(proof.economic_result(), result.session().economic_result());
        let mut wrong: Value = serde_json::from_slice(&bytes).unwrap();
        wrong["causal_evidence"]["account_checkpoint"]["schema_version"] = json!(5);
        assert!(
            runtime
                .verify_callback_completion(
                    &request,
                    &policy,
                    &onlyalpha_json::compact_bytes(&wrong)
                )
                .is_err()
        );
    }
    assert_eq!(
        result.venue().source_trace()[0].record()["previous"],
        broker.source_fingerprint()
    );
    let fill = &rows(&result, "OPEN")[2]["venue_facts"][1]["payload"]["fill"];
    assert_eq!(fill["quantity"]["value"], "2.00000");
    let summary = result.summary().unwrap();
    assert_eq!(summary.trade_count, 4);
    assert_eq!(summary.cluster, cluster);
    assert_eq!(summary.final_cash, money("104"));
    assert_eq!(summary.cluster_equity, money("104"));
    assert_eq!(summary.cluster_fees, money("4"));
}

#[test]
fn rejects_unbound_input_and_execution_before_callbacks() {
    let mut case = Case::new(&["1.00", "2.00", "3.00"], "100.00", false);
    case.factors[0].revision = "9".repeat(64);
    assert!(
        case.prepare_error()
            .to_string()
            .contains("CALLBACK_FACTOR_BINDING")
    );
    let mut case = Case::new(&["1.00", "2.00", "3.00"], "100.00", false);
    case.strategy.execution = "9".repeat(64);
    assert!(
        case.prepare_error()
            .to_string()
            .contains("CALLBACK_RUN_BINDING")
    );
    let case = Case::new(&["1.00", "2.00", "3.00"], "100.00", true);
    assert!(
        case.prepare_error()
            .to_string()
            .contains("CALLBACK_INPUT_BINDING")
    );
}

#[test]
fn economic_rejection_and_interrupted_tasks_do_not_create_completed_orders() {
    let case = Case::new(&["1.00", "2.00", "3.00"], "5.00", false);
    let run = case.run();
    assert_eq!(rows(&run, "OPEN")[2]["reason"], "INSUFFICIENT_FUNDS");
    assert_eq!(
        run.session().economic_result()["execution"]["order_count"],
        0
    );
    let mut task = OnlyAlphaRuntime::new()
        .unwrap()
        .backtest_callback(case.request(), case.policy())
        .unwrap();
    assert!(matches!(
        task.run(|_, _| Err(Error("test consumer failure".into()))),
        Err(TradingRunError::Consumption { .. })
    ));
    assert!(task.finish().is_err());
    let mut case = case;
    case.strategy.fail = true;
    let mut task = OnlyAlphaRuntime::new()
        .unwrap()
        .backtest_callback(case.request(), case.policy())
        .unwrap();
    assert!(
        task.run(|_, _| Ok(()))
            .unwrap_err()
            .to_string()
            .contains("test callback failure")
    );
    assert!(task.finish().is_err());
}

// 受控策略保留原交易准入与撮合，仅在指定的一次分析报价返回同一规则错误。
struct ControlledQuoteFailure {
    policy: Box<dyn NextOpenPolicy>,
    fail_on: usize,
    calls: std::cell::Cell<usize>,
}

impl NextOpenPolicy for ControlledQuoteFailure {
    fn binding(&self) -> Value {
        self.policy.binding()
    }

    fn required_baseline_quote(
        &self,
        price: &OnlyPrice,
        quantity: &OnlyQuantity,
        context: &Value,
    ) -> Result<Value, BacktestFinishError> {
        self.calls.set(self.calls.get() + 1);
        if self.calls.get() == self.fail_on {
            return Err(BacktestFinishError::InvalidBaselineQuote {
                code: "CONTROLLED_QUOTE".into(),
                source: Error("controlled invalid quote".into()),
            });
        }
        self.policy
            .required_baseline_quote(price, quantity, context)
    }

    fn analytical_entry_quote(
        &self,
        price: &OnlyPrice,
        quantity: &OnlyQuantity,
        context: &Value,
    ) -> Result<Value, Error> {
        self.required_baseline_quote(price, quantity, context)
            .map_err(BacktestFinishError::into_error)
    }

    fn admission(&self, order: &Value, price: &OnlyPrice, context: &Value) -> Result<Value, Error> {
        self.policy.admission(order, price, context)
    }

    fn fill(
        &self,
        order: &Value,
        price: &OnlyPrice,
        quantity: &OnlyQuantity,
        context: &Value,
    ) -> Result<Value, Error> {
        self.policy.fill(order, price, quantity, context)
    }
}

#[test]
fn only_the_required_initial_baseline_quote_retains_the_policy_code_at_finish() {
    let case = Case::new(&["1.00", "2.00", "3.00"], "5.00", false);
    let runtime = OnlyAlphaRuntime::new().unwrap();
    let task = |fail_on| {
        let policy = ControlledQuoteFailure {
            policy: case.policy(),
            fail_on,
            calls: std::cell::Cell::new(0),
        };
        runtime
            .backtest_callback(case.request(), Box::new(policy))
            .unwrap()
    };
    // 资金不足的真实订单拒绝仍允许回测正常完成。
    let mut normal = task(0);
    normal.run(|_, _| Ok(())).unwrap();
    let result = normal.finish_with_cause().unwrap();
    assert_eq!(rows(&result, "OPEN")[2]["reason"], "INSUFFICIENT_FUNDS");
    assert!(matches!(
        task(1).finish_with_cause(),
        Err(BacktestFinishError::Execution(Error(code))) if code == "BACKTEST_REPLAY_MEMORY_INCOMPLETE"
    ));
    for fail_on in [1, 2] {
        let mut attempt = task(fail_on);
        attempt.run(|_, _| Ok(())).unwrap();
        let failure = attempt.finish_with_cause().err().expect("quote failed");
        match &failure {
            BacktestFinishError::InvalidBaselineQuote { code, .. } => {
                assert_eq!(fail_on, 1);
                assert_eq!(code, "CONTROLLED_QUOTE");
            }
            BacktestFinishError::Execution(_) => assert_eq!(fail_on, 2),
        }
        assert_eq!(
            failure.into_error(),
            Error("controlled invalid quote".into())
        );
    }
    let mut original = task(1);
    original.run(|_, _| Ok(())).unwrap();
    assert_eq!(
        original.finish().err().unwrap(),
        Error("controlled invalid quote".into())
    );
}

// 受控 UTC 分钟时钟，零延迟整笔成交，每次收取 1.00 模拟费用。
// 只改变读取边界，进入 Runtime 前依旧组装完整连续窗口。
fn crossover_completion(batch: usize, final_close: &str) -> super::VerifiedCallbackCompletion {
    use super::{BoundCallbackBacktest, SingleInstrumentReplay};
    use onlyalpha_broker::Scope;
    use onlyalpha_broker_virtual::NextOpenBroker;
    use onlyalpha_domain::{
        time::OnlyTimestamp,
        value::{OnlyCurrency, OnlyMoney},
    };

    struct Crossover(StrategyDefinition);
    impl CallbackStrategy for Crossover {
        fn definition(&self) -> &StrategyDefinition {
            &self.0
        }
        fn execution_fingerprint(&self) -> &str {
            self.0.fingerprint()
        }
        fn on_bar(&self, ctx: &InstrumentContext<'_>) -> StrategyResult<InstrumentDecision> {
            match (ctx.factors.get("fast")?, ctx.factors.get("slow")?) {
                (Some(a), Some(b)) if a > b => {
                    InstrumentDecision::target_quantity("0.01".parse()?, "enter")
                }
                (Some(a), Some(b)) if a < b => {
                    InstrumentDecision::target_quantity("0".parse()?, "exit")
                }
                _ => InstrumentDecision::hold("hold"),
            }
        }
        fn on_rebalance(&self, _: &PortfolioContext<'_>) -> StrategyResult<PortfolioDecision> {
            unreachable!()
        }
    }

    let prices = [
        "100.00",
        "100.00",
        "103.00",
        "100.00",
        "100.00",
        final_close,
    ];
    let fixture = fixture::parts("100.00", false, &prices);
    let mut bars = Vec::new();
    // 共享的 A.X 样本从 01:30 UTC 开始，向后移动 1,344 分钟到 23:54。
    for chunk in prices.chunks(batch) {
        for price in chunk {
            bars.push(bar_support::bar(1345 + bars.len() as u64, price));
        }
    }
    let start = OnlyTimestamp::from_datetime("2025-01-06T23:54:00Z".parse().unwrap());
    let end = OnlyTimestamp::from_datetime("2025-01-07T00:00:00Z".parse().unwrap());
    let source = Source::new(
        &"c".repeat(64),
        &super::hash(&json!(prices)),
        &"2".repeat(64),
        "controlled",
        0,
        6,
    )
    .unwrap();
    let replay = SingleInstrumentReplay::new_for_window(source, bars, &start, &end).unwrap();
    let calendar = OnlyTradingCalendar::from_record(&json!({
        "schema_version":1,"calendar_id":{"schema_version":1,"value":"controlled"},
        "venue_id":{"schema_version":1,"value":"X"},"timezone":{"schema_version":1,"name":"UTC"},
        "sessions":[{"schema_version":1,"name":"continuous","opens_at":"00:00:00","closes_at":"00:00:00",
            "session_type":"REGULAR","belongs_to_trading_day_offset":0,"allows_orders":true,"allows_market_data":true}],
        "holidays":[],"weekend_days":[],"session_profile_id":null,"special_schedules":[],
        "calendar_version":1,"effective_from":null,"effective_to":null,
    })).unwrap();
    let factors =
        [("fast", "Mean($close, 2)"), ("slow", "Mean($close, 3)")].map(|(name, formula)| {
            FrozenFactor {
                revision: onlyalpha_execution::digest(name.as_bytes()),
                expression: crate::NamedFactorExpr::compile(name, formula).unwrap(),
            }
        });
    let strategy = Crossover(
        StrategyDefinition::new(
            StrategySchedule::InstrumentBarClose,
            "e".repeat(64),
            factors
                .iter()
                .map(|f| {
                    (
                        f.expression.name().to_owned(),
                        FactorBinding {
                            revision: f.revision.clone(),
                            expression_sha256: f.expression_sha256(),
                        },
                    )
                })
                .collect(),
            Default::default(),
            replay.strategy_input(&calendar).unwrap(),
        )
        .unwrap(),
    );
    let mut cfg = fixture.policy.cfg;
    cfg["profiles"]["cluster"]["revision"] = json!(strategy.definition().fingerprint());
    cfg["instruments"][0]["quantity_precision"] = json!(2);
    let scope = Scope::decode(&json!({
        "engine":cfg["engine"], "runtime":cfg["runtime"], "gateway":cfg["gateway"],
        "account":cfg["account"], "generation":cfg["generation"], "runtime_kind":"BACKTEST",
    }))
    .unwrap();
    let cash = OnlyMoney::new(
        "100.00".parse().unwrap(),
        OnlyCurrency::from_record(&cfg["currency"]).unwrap(),
    )
    .unwrap();
    let broker = NextOpenBroker::new(
        scope,
        &fixture.venue.artifact,
        cash,
        "1".parse().unwrap(),
        "1".parse().unwrap(),
    )
    .unwrap();
    let policy = || fixture::Policy {
        cfg: cfg.clone(),
        denied: false,
    };
    let run = BoundCallbackBacktest::new(
        &replay,
        &broker,
        crate::RunConfiguration::from_record(cfg.clone()).unwrap(),
        &calendar,
        &OnlyQuantity::new("0.01".parse().unwrap(), 2).unwrap(),
        &"b".repeat(64),
        &strategy,
        &policy(),
    )
    .unwrap();
    let runtime = OnlyAlphaRuntime::new().unwrap();
    let request = || run.request(&factors).unwrap();
    if batch == 2 {
        // 分别在均线缺值、首次信号、同刻回报、最后成交和最后收盘后中断。
        // 中断对象均不得完成，下次尝试从原输入、原回调和新账户开始。
        for cut in [(2, 0), (3, 0), (3, 1), (5, 4), (6, 4)] {
            let mut attempt = runtime
                .backtest_callback(request(), Box::new(policy()))
                .unwrap();
            let mut seen = (0, 0);
            let stopped = attempt.run(|event, _| {
                match event {
                    crate::TradingEvent::Market(_) => seen.0 += 1,
                    crate::TradingEvent::Venue(_) => seen.1 += 1,
                }
                if seen == cut {
                    return Err(Error("INTERRUPTED".into()));
                }
                Ok(())
            });
            assert_eq!(seen, cut);
            assert!(matches!(stopped, Err(TradingRunError::Consumption { .. })));
            assert!(attempt.finish().is_err());
        }
    }
    let mut task = runtime
        .backtest_callback(request(), Box::new(policy()))
        .unwrap();
    task.run(|_, _| Ok(())).unwrap();
    let bytes = task.finish().unwrap().completion_bytes().unwrap();
    runtime
        .verify_callback_completion(&request(), &policy(), &bytes)
        .unwrap()
}

#[test]
fn crossover_reopens_each_batch_and_finishes_at_the_next_midnight_without_an_extra_bar() {
    let proof = crossover_completion(6, "100.00");
    let restored = crossover_completion(2, "100.00");
    assert_eq!(proof.digest(), restored.digest());
    assert_eq!(proof.execution_facts(), restored.execution_facts());
    assert_eq!(proof.economic_result(), restored.economic_result());
    assert_eq!(proof.close_curve(), restored.close_curve());
    assert_eq!(proof.close_curve().len(), 6);
    assert_eq!(proof.close_curve()[5]["bar_end_ns"], "1736208000000000000");
    let family = |proof: &super::VerifiedCallbackCompletion, name: &str| {
        proof
            .execution_facts()
            .iter()
            .filter(|row| row["family"] == name)
            .map(|row| row["body"].clone())
            .collect::<Vec<_>>()
    };
    let bars = family(&proof, "BAR");
    assert_eq!(bars.len(), 6);
    assert_eq!(bars[0]["policy"]["status"], "HOLD");
    assert_eq!(bars[1]["policy"]["status"], "HOLD");
    for (row, fast, slow) in [(2, "101.5", "101"), (4, "100", "101")] {
        for (factor, expected) in [("fast", fast), ("slow", slow)] {
            let value = bars[row]["raw_signal"]["factors"][factor]["value"]
                .as_str()
                .unwrap()
                .parse::<onlyalpha_domain::numeric::OnlyDecimal>()
                .unwrap();
            assert_eq!(value, expected.parse().unwrap());
        }
    }
    assert_eq!(bars[2]["policy"]["signal"]["quantity"]["value"], "0.01");
    assert_eq!(bars[3]["policy"]["status"], "AT_TARGET");
    assert_eq!(bars[4]["policy"]["signal"]["side"], "SELL");
    let opens = family(&proof, "OPEN");
    assert_eq!(opens.len(), 6);
    for (i, side) in [(3, "BUY"), (5, "SELL")] {
        assert_eq!(opens[i]["status"], "FILLED");
        assert_eq!(opens[i]["signal"]["side"], side);
        assert_eq!(opens[i]["signal"]["source_sequence"], i);
        assert_eq!(
            opens[i]["venue_facts"][1]["ts_event"],
            opens[i]["opening"]["time"]["unix_nanos"]
        );
    }
    assert_eq!(proof.economic_result()["execution"]["trade_count"], 2);
    assert_eq!(proof.economic_result()["final_account"]["cash"], "98.00");
    assert_eq!(proof.economic_result()["final_account"]["fees"], "2.00");
    let changed = crossover_completion(1, "130.00");
    let changed_bars = family(&changed, "BAR");
    for i in 0..5 {
        for field in ["decision", "factors"] {
            assert_eq!(
                bars[i]["raw_signal"][field],
                changed_bars[i]["raw_signal"][field]
            );
        }
    }
    assert_ne!(
        bars[5]["raw_signal"]["decision"],
        changed_bars[5]["raw_signal"]["decision"]
    );
    assert_eq!(
        family(&changed, "END")[0]["signal"]["reason"],
        "INPUT_EXHAUSTED"
    );
}
