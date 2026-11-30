use super::{
    BacktestRequest, CompletedCallbackBacktest, ExecutionBinding, FrozenReplay, Inputs,
    MarketInput, NextOpenPolicy, Source,
    finite_playback::{fixture, signal_support},
    single_instrument_input_binding,
};
use crate::{OnlyAlphaRuntime, RunBinding, TradingRunError, trading::callback::FrozenFactor};
use onlyalpha_domain::{base::OnlyDomainModel, calendar::OnlyTradingCalendar, market::OnlyBar};
use onlyalpha_execution::Error;
use onlyalpha_strategy::{
    callback::{
        CallbackStrategy, InstrumentContext, InstrumentDecision, PortfolioContext,
        PortfolioDecision, StrategyError, StrategyResult, StrategySchedule,
    },
    definition::{FactorBinding, StrategyDefinition},
};
use serde_json::{Value, json};

struct Strategy {
    definition: StrategyDefinition,
    execution: String,
    fail: bool,
}

impl CallbackStrategy for Strategy {
    fn definition(&self) -> &StrategyDefinition {
        &self.definition
    }
    fn execution_fingerprint(&self) -> &str {
        &self.execution
    }

    fn on_bar(&self, ctx: &InstrumentContext<'_>) -> StrategyResult<InstrumentDecision> {
        if self.fail {
            return Err(StrategyError::Callback("test callback failure".into()));
        }
        let Some(price) = ctx.factors.get("close")? else {
            return InstrumentDecision::hold("close unavailable");
        };
        let Some((_, quantity)) = [("2", "2"), ("3", "5"), ("4", "1"), ("5", "0")]
            .into_iter()
            .find(|(close, _)| *price == close.parse().unwrap())
        else {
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
}

impl Case {
    fn new(prices: &[&str], cash: &str, late: bool) -> Self {
        let mut fixture = fixture::parts(cash, false, prices, signal_support::executor());
        let source = fixture.inputs.records()[0].source().to_owned();
        let rows = fixture
            .inputs
            .records()
            .iter()
            .map(|input| {
                let mut bar = input.bar().to_record();
                if !late {
                    bar["ts_init"] = bar["ts_event"].clone();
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
        let execution = ExecutionBinding::new(
            &spec.configuration,
            &spec.policy_settings,
            spec.initial_ns,
            &spec.cluster,
            &fixture.policy.binding(),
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
        Box::new(fixture::Policy {
            cfg: self.fixture.policy.cfg.clone(),
            denied: false,
        })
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
    };
    changed.strategy = &strategy;
    assert!(run.verify(&changed, &*case.policy()).is_err());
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
