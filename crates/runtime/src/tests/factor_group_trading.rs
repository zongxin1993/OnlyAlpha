use super::*;
use crate::{
    macd_group_fixture::{NAMES, group},
    trading::callback::{FrozenFactor, InstrumentCallback},
};
use onlyalpha_execution::digest;
use onlyalpha_strategy::{
    callback::{
        CallbackStrategy, DecisionTime, InstrumentContext, InstrumentDecision, MissingFactor,
        PortfolioContext, PortfolioDecision, StrategyFactor, StrategyFactors, StrategyResult,
        StrategySchedule,
    },
    definition::{FactorBinding, StrategyDefinition, StrategyInputBinding},
};
use std::cell::{Cell as Counter, RefCell};

fn history(symbols: &[&str], price_scale: i64) -> Vec<MarketBar> {
    (1..=84)
        .map(|index| {
            MarketBar::new(
                timestamp(index),
                symbols
                    .iter()
                    .zip([41, 45])
                    .map(|(symbol, gap)| {
                        let price = 100 + (index * 7 + gap) % 13 + index % 5;
                        (
                            instrument(symbol),
                            BTreeMap::from([
                                (
                                    "close".into(),
                                    (index != gap).then(|| Decimal::from(price * price_scale)),
                                ),
                                ("volume".into(), Some(Decimal::from(index))),
                            ]),
                        )
                    })
                    .collect(),
            )
            .unwrap()
        })
        .collect()
}

fn market(
    engine: &mut TradingEngine,
    bar: &MarketBar,
    strategy: &impl StrategyPort,
    book: &mut RecordingBook,
) -> Result<BarOutcome> {
    let event = TradingEvent::Market(bar.clone());
    match engine.handle_event(&event, strategy, book)? {
        EventOutcome::Market(outcome) => Ok(outcome),
        EventOutcome::VenueObserved => panic!("expected a market outcome"),
    }
}

#[derive(Default)]
struct CallCounter(Counter<usize>);

impl StrategyPort for CallCounter {
    fn decide(
        &self,
        _: &OnlyInstrumentId,
        _: &[NamedFactor],
        _: &ReadonlyAccountState,
    ) -> Result<Vec<OrderIntent>> {
        self.0.set(self.0.get() + 1);
        Ok(Vec::new())
    }
}

#[test]
fn runtime_restores_the_exact_macd_batch_and_matches_research_after_the_cut() {
    let symbols = ["600000.XSHG", "000001.XSHE"];
    let bars = history(&symbols, 1);
    let other_history = history(&symbols, 3);
    let bound = group(json!({}), "1");
    let runtime = OnlyAlphaRuntime::new().unwrap();
    let plan = ResearchPlan::from_factor_group(
        &bound,
        vec![(
            "next_close".into(),
            TargetExpr::compile("Ref($close, -1)").unwrap(),
        )],
        2,
    )
    .unwrap();
    let report = runtime.run_research(&close_panel(&bars, 0), &plan).unwrap();
    for (series, member) in report.factors().iter().zip(bound.members()) {
        assert_eq!(series.name, member.name());
        assert_eq!(series.fingerprint, member.expr().fingerprint());
    }
    assert_eq!(report.factors().len(), NAMES.len());

    let make_engine = |group: &BoundFactorGroup| {
        runtime
            .trading_engine_for_group(bars[0].instruments().to_vec(), group, Vec::new())
            .unwrap()
    };
    let mut source = make_engine(&bound);
    let mut different_history = make_engine(&bound);
    assert_eq!(source.factor_names(), NAMES);
    let mut book = RecordingBook::new("memory", false);
    let cut = 39;
    for (bar, altered) in bars[..cut].iter().zip(&other_history) {
        market(&mut source, bar, &Quiet, &mut book).unwrap();
        market(&mut different_history, altered, &Quiet, &mut book).unwrap();
    }
    let position = source.checkpoint_position();
    assert_eq!(position, different_history.checkpoint_position());
    assert_eq!(position.events, cut as u64);
    let (checkpoint, digest) = source.group_checkpoint().unwrap();
    let different = different_history.checkpoint();
    assert_ne!(
        checkpoint["factors"][0]["state"],
        different["factors"][0]["state"],
    );
    let record: Value = serde_json::from_str(&checkpoint.to_string()).unwrap();
    let mut mixed = record.clone();
    mixed["factors"][0]["state"] = different["factors"][0]["state"].clone();
    let mut stripped = record.clone();
    stripped.as_object_mut().unwrap().remove("factor_group");

    let mut resumed = make_engine(&bound);
    let counter = CallCounter::default();
    market(&mut resumed, &bars[0], &counter, &mut book).unwrap();
    let before = resumed.checkpoint();
    let before_position = resumed.checkpoint_position();
    for raw in [&record, &stripped] {
        assert_eq!(
            resumed.restore_checkpoint(raw).unwrap_err(),
            error("TRADING_CHECKPOINT_GROUP_EVIDENCE_REQUIRED"),
        );
    }
    for (candidate, trusted) in [(&mixed, &*digest), (&different, &*digest), (&record, "")] {
        assert_eq!(
            resumed
                .restore_group_checkpoint(candidate, &bound, &position, trusted)
                .unwrap_err(),
            error("TRADING_CHECKPOINT_GROUP_DIGEST"),
        );
        assert_eq!(resumed.checkpoint(), before);
    }
    for different_group in [
        group(json!({"fast_period": 8, "slow_period": 21}), "1"),
        group(json!({}), "2"),
    ] {
        assert_ne!(different_group.fingerprint(), bound.fingerprint());
        assert_eq!(
            resumed
                .restore_group_checkpoint(&record, &different_group, &position, &digest)
                .unwrap_err(),
            error("TRADING_CHECKPOINT_GROUP_BINDING"),
        );
        let mut wrong_destination = make_engine(&different_group);
        assert_eq!(
            wrong_destination
                .restore_group_checkpoint(&record, &bound, &position, &digest)
                .unwrap_err(),
            error("TRADING_CHECKPOINT_GROUP_BINDING"),
        );
        assert_eq!(wrong_destination.events(), 0);
    }
    for wrong_position in [
        TradingCheckpointPosition {
            events: position.events + 1,
            timestamp: position.timestamp.clone(),
        },
        TradingCheckpointPosition {
            events: position.events,
            timestamp: Some(timestamp(100)),
        },
        TradingCheckpointPosition {
            events: position.events,
            timestamp: None,
        },
    ] {
        assert_eq!(
            resumed
                .restore_group_checkpoint(&record, &bound, &wrong_position, &digest)
                .unwrap_err(),
            error("TRADING_CHECKPOINT_POSITION"),
        );
        assert_eq!(resumed.checkpoint(), before);
    }
    assert_eq!(resumed.checkpoint_position(), before_position);
    assert_eq!(counter.0.get(), symbols.len());
    assert!(book.submissions.is_empty());

    resumed
        .restore_group_checkpoint(&record, &bound, &position, &digest)
        .unwrap();
    assert_eq!(resumed.checkpoint(), checkpoint);
    for (index, bar) in bars.iter().enumerate().skip(cut) {
        let expected = market(&mut source, bar, &Quiet, &mut book).unwrap();
        let actual = market(&mut resumed, bar, &counter, &mut book).unwrap();
        assert_eq!(actual.values(), expected.values());
        for (instrument, row) in actual.values().iter().enumerate() {
            for (series, result) in report.factors().iter().zip(row) {
                assert_eq!(&series.values[instrument][index], result);
            }
        }
    }
    assert_eq!(resumed.checkpoint(), source.checkpoint());
}

#[test]
fn a_late_factor_failure_rolls_back_the_macd_batch_before_the_strategy_runs() {
    let bars = history(&["000001.XSHE"], 1);
    let bound = group(json!({}), "1");
    let runtime = OnlyAlphaRuntime::new().unwrap();
    let mut engine = runtime
        .trading_engine_for_group(
            bars[0].instruments().to_vec(),
            &bound,
            vec![NamedFactorExpr::compile("late_volume", "Mean($volume, 2)").unwrap()],
        )
        .unwrap();
    assert_eq!(engine.factor_names()[..5], NAMES);
    assert_eq!(engine.factor_names()[5], "late_volume");
    let strategy = CallCounter::default();
    let mut book = RecordingBook::new("memory", false);
    let cut = 38;
    for bar in &bars[..cut] {
        market(&mut engine, bar, &strategy, &mut book).unwrap();
    }
    let before = engine.group_checkpoint().unwrap();
    let position = engine.checkpoint_position();
    let mut uninterrupted = engine.clone();
    let invalid = MarketBar::new(
        bars[cut].timestamp().clone(),
        vec![(
            bars[cut].instruments()[0].clone(),
            BTreeMap::from([("close".into(), bars[cut].cohort()[0]["close"].clone())]),
        )],
    )
    .unwrap();
    assert_eq!(
        market(&mut engine, &invalid, &strategy, &mut book).unwrap_err(),
        error("FACTOR_EXPR_MISSING_INPUT"),
    );
    assert_eq!(engine.group_checkpoint().unwrap(), before);
    assert_eq!(engine.checkpoint_position(), position);
    assert_eq!(strategy.0.get(), cut);
    assert!(book.submissions.is_empty());

    let expected = market(&mut uninterrupted, &bars[cut], &Quiet, &mut book).unwrap();
    let actual = market(&mut engine, &bars[cut], &strategy, &mut book).unwrap();
    assert_eq!(actual.values(), expected.values());
    assert_eq!(
        engine.group_checkpoint().unwrap(),
        uninterrupted.group_checkpoint().unwrap(),
    );
    assert_eq!(strategy.0.get(), cut + 1);
}

#[test]
fn trading_assembly_rejects_partial_groups_and_members_from_a_different_binding() {
    let bound = group(json!({}), "1");
    let differently_bound = group(json!({"fast_period": 8}), "1");
    let runtime = OnlyAlphaRuntime::new().unwrap();
    let factors = NamedFactorExpr::from_group(&bound).unwrap();
    let mut mixed = factors.clone();
    mixed[1] = NamedFactorExpr::from_group(&differently_bound).unwrap()[1].clone();
    let mut ordinary_replacement = factors.clone();
    ordinary_replacement[0] = NamedFactorExpr::compile(NAMES[0], "$close").unwrap();
    for invalid in [factors[..4].to_vec(), mixed, ordinary_replacement] {
        assert_eq!(
            runtime
                .trading_engine(vec![instrument("000001.XSHE")], invalid)
                .unwrap_err(),
            error("TRADING_FACTOR_GROUP_MEMBERS"),
        );
    }
}

#[test]
fn research_charges_long_macd_windows_by_vector_work() {
    let group = group(
        json!({"fast_period": 2, "slow_period": 10_000, "signal_period": 1}),
        "1",
    );
    let rows = 10_001;
    let closes = (1..=rows)
        .map(|index| Some(Decimal::from(10 + (index % 11) as i64)))
        .collect();
    let panel = ResearchPanel::new(
        &"a".repeat(64),
        vec![(
            instrument("000001.XSHE"),
            (1..=rows).map(|index| timestamp(index as i64)).collect(),
            BTreeMap::from([("close".into(), closes)]),
        )],
        rows - 2,
    )
    .unwrap();
    let plan = ResearchPlan::from_factor_group(
        &group,
        vec![("close".into(), TargetExpr::compile("$close").unwrap())],
        2,
    )
    .unwrap();
    let report = OnlyAlphaRuntime::new()
        .unwrap()
        .run_research(&panel, &plan)
        .unwrap();
    assert_eq!(report.factors().len(), 5);
    for (index, series) in report.factors().iter().enumerate() {
        let first = if index < 3 { 9_999 } else { 10_000 };
        assert!(series.values[0][..first].iter().all(Option::is_none));
        assert!(series.values[0][first..].iter().all(Option::is_some));
    }
}

struct StrategyObservations {
    definition: StrategyDefinition,
    observations: RefCell<Vec<StrategyFactors>>,
}

impl CallbackStrategy for StrategyObservations {
    fn definition(&self) -> &StrategyDefinition {
        &self.definition
    }

    fn execution_fingerprint(&self) -> &str {
        self.definition.artifact_sha256()
    }

    fn on_bar(&self, ctx: &InstrumentContext<'_>) -> StrategyResult<InstrumentDecision> {
        self.observations.borrow_mut().push((*ctx.factors).clone());
        InstrumentDecision::hold("observe factors")
    }

    fn on_rebalance(&self, _: &PortfolioContext<'_>) -> StrategyResult<PortfolioDecision> {
        unreachable!()
    }
}

struct CallbackPort<'a>(InstrumentCallback<'a>);

impl StrategyPort for CallbackPort<'_> {
    fn decide(
        &self,
        instrument: &OnlyInstrumentId,
        inputs: &[NamedFactor],
        account: &ReadonlyAccountState,
    ) -> Result<Vec<OrderIntent>> {
        let at = account.timestamp();
        let observations = at.unix_nanos().to_string().parse().unwrap();
        let factors = self.0.factor_values(inputs, observations)?;
        let time = DecisionTime {
            as_of: at,
            visible_until: at,
            calendar_version: &self.0.definition().input().calendar_version,
        };
        self.0.on_bar(time, instrument, &factors, account, &[])?;
        Ok(Vec::new())
    }
}

#[test]
fn the_original_instrument_callback_distinguishes_macd_warmup_from_a_later_gap() {
    let bars = history(&["000001.XSHE"], 1);
    let bound = group(json!({}), "1");
    let factors: Vec<_> = NamedFactorExpr::from_group(&bound)
        .unwrap()
        .into_iter()
        .map(|expression| FrozenFactor {
            revision: digest(expression.name().as_bytes()),
            expression,
        })
        .collect();
    let bindings = factors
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
        .collect();
    let strategy = StrategyObservations {
        definition: StrategyDefinition::new(
            StrategySchedule::InstrumentBarClose,
            "a".repeat(64),
            bindings,
            BTreeMap::new(),
            StrategyInputBinding {
                universe_sha256: "b".repeat(64),
                bar_semantic_sha256: "c".repeat(64),
                calendar_version: "d".repeat(64),
                visibility_policy_sha256: "e".repeat(64),
            },
        )
        .unwrap(),
        observations: RefCell::new(Vec::new()),
    };
    let other_version = group(json!({}), "2");
    let wrong_binding = factors
        .iter()
        .zip(NamedFactorExpr::from_group(&other_version).unwrap())
        .map(|(original, expression)| FrozenFactor {
            revision: original.revision.clone(),
            expression,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        InstrumentCallback::new(&strategy, &wrong_binding)
            .err()
            .unwrap(),
        error("CALLBACK_FACTOR_BINDING"),
    );
    let callback = CallbackPort(InstrumentCallback::new(&strategy, &factors).unwrap());
    let mut engine = callback.0.engine(bars[0].instruments().to_vec()).unwrap();
    assert_eq!(engine.factor_names(), NAMES);
    let (checkpoint, _) = engine.group_checkpoint().unwrap();
    assert_eq!(checkpoint["factor_group"], bound.fingerprint());
    assert_eq!(
        engine.restore_checkpoint(&checkpoint).unwrap_err(),
        error("TRADING_CHECKPOINT_GROUP_EVIDENCE_REQUIRED"),
    );
    let mut book = RecordingBook::new("memory", false);
    for bar in &bars {
        market(&mut engine, bar, &callback, &mut book).unwrap();
    }
    let observations = strategy.observations.borrow();
    let values = |bar: usize| {
        NAMES.map(|name| {
            observations[bar - 1]
                .iter()
                .find(|(alias, _)| *alias == name)
                .unwrap()
                .1
                .clone()
        })
    };
    let warmup = StrategyFactor::Missing(MissingFactor::Warmup);
    let missing = StrategyFactor::Missing(MissingFactor::MissingObservation);
    let is_value = |value: &StrategyFactor| matches!(value, StrategyFactor::Value(_));
    assert_eq!(values(33), std::array::from_fn(|_| warmup.clone()));
    let first_values = values(34);
    assert!(first_values[..3].iter().all(is_value));
    assert_eq!(first_values[3..], [warmup.clone(), warmup]);
    assert!(values(35).iter().all(is_value));
    for bar in [41, 42, 74] {
        assert_eq!(values(bar), std::array::from_fn(|_| missing.clone()));
    }
    let first_after_gap = values(75);
    assert!(first_after_gap[..3].iter().all(is_value));
    assert_eq!(first_after_gap[3..], [missing.clone(), missing]);
    assert!(values(76).iter().all(is_value));
    assert!(book.submissions.is_empty());
}
