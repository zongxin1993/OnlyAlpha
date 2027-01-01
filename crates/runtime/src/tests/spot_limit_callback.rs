use super::*;
use crate::trading::bar_support as bars;
use crate::{
    ExecutionPort, NamedFactorExpr, Submission, TradingEventPort, trading::backtest::Source,
};
use onlyalpha_domain::{market_rules::OnlyStaticLimitRulesInput, strategy::ReadonlyPosition};
use onlyalpha_strategy::{
    callback::{
        InstrumentContext, InstrumentDecision, MissingFactor, PortfolioContext, PortfolioDecision,
        StrategyResult, StrategySchedule,
    },
    definition::{FactorBinding, StrategyDefinition, StrategyInputBinding},
};

fn rules() -> OnlyStaticLimitRules {
    OnlyStaticLimitRules::new(OnlyStaticLimitRulesInput {
        instrument_id: "A.X".parse().unwrap(),
        binding: "1".repeat(64),
        policy: "2".repeat(64),
        tradable: true,
        effective_from: "2025-01-01T00:00:00Z".parse().unwrap(),
        effective_to: Some("2025-01-07T00:00:00Z".parse().unwrap()),
        price_tick: "0.05".parse().unwrap(),
        quantity_step: "0.01".parse().unwrap(),
        minimum_price: Some("1".parse().unwrap()),
        maximum_price: Some("100".parse().unwrap()),
        minimum_quantity: None,
        maximum_quantity: None,
        minimum_notional: Some("5".parse().unwrap()),
        maximum_notional: None,
        multiplier: "1".parse().unwrap(),
    })
    .unwrap()
}

#[test]
fn frozen_prices_must_match_spot_precision_tick_and_bounds() {
    let rules = rules();
    let price = |value: &str| OnlyPrice::new(value.parse().unwrap(), 2).unwrap();
    let policy = SpotLimitPolicy::new(rules.clone(), price("1"), price("100")).unwrap();
    let close = "52.03".parse().unwrap();
    assert_eq!(
        policy.price(OnlyOrderSide::Buy, &close).unwrap(),
        price("1")
    );
    assert_eq!(
        policy.price(OnlyOrderSide::Sell, &close).unwrap(),
        price("100")
    );
    let relative =
        SpotLimitPolicy::relative(rules.clone(), 2, CloseOffsets::new(0, 0).unwrap()).unwrap();
    assert_eq!(
        relative.price(OnlyOrderSide::Buy, &close).unwrap(),
        price("52")
    );
    assert_eq!(
        relative.price(OnlyOrderSide::Sell, &close).unwrap(),
        price("52.05")
    );
    let mut params = BTreeMap::from([
        ("target_quantity".into(), StrategyParameter::EquityBps(2000)),
        (
            "buy_limit".into(),
            StrategyParameter::Decimal("1".parse().unwrap()),
        ),
        (
            "sell_limit".into(),
            StrategyParameter::Decimal("100".parse().unwrap()),
        ),
    ]);
    policy.check_sizing(&params).unwrap();
    assert!(relative.check_sizing(&params).is_err());
    let mut partial = params.clone();
    partial.insert(
        "target_quantity".into(),
        StrategyParameter::Decimal("0.1".parse().unwrap()),
    );
    // 原计划是固定量，缩量后的最小名义金额仍依赖实际买价。
    let mut sized = partial.clone();
    sized.insert("signal_size_bps".into(), StrategyParameter::Integer(5000));
    policy.check_sizing(&sized).unwrap();
    assert!(relative.check_sizing(&sized).is_err());
    sized.insert(
        "buy_limit".into(),
        StrategyParameter::Decimal("2".parse().unwrap()),
    );
    assert!(policy.check_sizing(&sized).is_err());
    sized.remove("buy_limit");
    assert!(policy.check_sizing(&sized).is_err());
    // 固定量、无减仓档位时，ATR 距离也必须按实际买入限价验证。
    let mut atr = partial.clone();
    atr.insert("stop_atr_milli".into(), StrategyParameter::Integer(1000));
    atr.insert(
        "take_profit_r_milli".into(),
        StrategyParameter::Integer(1500),
    );
    policy.check_sizing(&atr).unwrap();
    assert!(relative.check_sizing(&atr).is_err());
    atr.insert(
        "buy_limit".into(),
        StrategyParameter::Decimal("2".parse().unwrap()),
    );
    assert!(policy.check_sizing(&atr).is_err());
    partial.insert(
        "partial_take_profit_bps".into(),
        StrategyParameter::Integer(50),
    );
    partial.insert("partial_close_bps".into(), StrategyParameter::Integer(6000));
    policy.check_sizing(&partial).unwrap();
    let mut risk = partial.clone();
    risk.remove("partial_take_profit_bps");
    risk.insert("stop_loss_bps".into(), StrategyParameter::Integer(50));
    risk.insert(
        "partial_take_profit_r_milli".into(),
        StrategyParameter::Integer(1000),
    );
    policy.check_sizing(&risk).unwrap();
    // 0.04 余仓在错误的 150 报价下名义额为 6，在实际限价 100 下只有 4。
    partial.insert(
        "sell_limit".into(),
        StrategyParameter::Decimal("150".parse().unwrap()),
    );
    assert!(policy.check_sizing(&partial).is_err());
    risk.insert("sell_limit".into(), partial["sell_limit"].clone());
    assert!(policy.check_sizing(&risk).is_err());
    partial.remove("buy_limit");
    partial.remove("sell_limit");
    partial.insert("buy_offset_bps".into(), StrategyParameter::Integer(0));
    partial.insert("sell_offset_bps".into(), StrategyParameter::Integer(0));
    relative.check_sizing(&partial).unwrap();
    assert!(policy.check_sizing(&partial).is_err());
    partial.insert("sell_offset_bps".into(), StrategyParameter::Integer(1));
    assert!(relative.check_sizing(&partial).is_err());
    params.insert(
        "buy_limit".into(),
        StrategyParameter::Decimal("2".parse().unwrap()),
    );
    assert!(policy.check_sizing(&params).is_err());
    assert_eq!(policy.record()["rules"], rules.to_record());
    let expires = OnlyTimestamp::from_datetime(rules.effective_to().unwrap());
    let quantity = OnlyQuantity::new("5".parse().unwrap(), 2).unwrap();
    assert!(matches!(policy.permits(&price("1"), &quantity, &expires),
        Err(Error(code)) if code == "BACKTEST_REPLAY_SPOT_LIMIT_RULES"));
    for invalid in ["0.95", "1.01", "100.05"] {
        assert!(SpotLimitPolicy::new(rules.clone(), price(invalid), price("2")).is_err());
        assert!(SpotLimitPolicy::new(rules.clone(), price("1"), price(invalid)).is_err());
    }
    let wrong_scale = OnlyPrice::new("2".parse().unwrap(), 3).unwrap();
    assert!(SpotLimitPolicy::new(rules, price("1"), wrong_scale).is_err());
}

// 故意忽略因子缺失，验证 Runtime 独立拦截增险意图。
struct UnconditionalTarget(StrategyDefinition);

impl CallbackStrategy for UnconditionalTarget {
    fn definition(&self) -> &StrategyDefinition {
        &self.0
    }
    fn execution_fingerprint(&self) -> &str {
        self.0.artifact_sha256()
    }
    fn on_bar(&self, _: &InstrumentContext<'_>) -> StrategyResult<InstrumentDecision> {
        InstrumentDecision::target_quantity("1".parse()?, "fixed target")
    }
    fn on_rebalance(&self, _: &PortfolioContext<'_>) -> StrategyResult<PortfolioDecision> {
        unreachable!()
    }
}

// 仅观察本次决策是否交给执行端口，不模拟成交。
struct View(Vec<ReadonlyPosition>);

impl ExecutionPort for View {
    fn account(&self, at: &OnlyTimestamp) -> Result<ReadonlyAccountState, Error> {
        boundary(ReadonlyAccountState::new(
            at.clone(),
            "100".parse().unwrap(),
            "100".parse().unwrap(),
            self.0.clone(),
        ))
    }
    fn instrument_open_orders(
        &self,
        _: &OnlyTimestamp,
        _: &OnlyInstrumentId,
    ) -> Result<Vec<OpenOrder>, Error> {
        Ok(Vec::new())
    }
    fn submit(&mut self, _: &OrderIntent, _: &OnlyTimestamp) -> Result<Submission, Error> {
        Ok(Submission::Completed(Vec::new()))
    }
    fn observe_venue(&mut self, _: &onlyalpha_broker::Fact) -> Result<(), Error> {
        unreachable!()
    }
}

#[test]
fn spot_missing_factor_blocks_increase_but_allows_reduction_and_recovers_on_ready_bar() {
    let bars = vec![bars::bar(1, "10.00"), bars::bar(2, "11.00")];
    let start = OnlyTimestamp::from_datetime(*bars[0].bar_start());
    let source = Source::new(
        &"a".repeat(64),
        &"b".repeat(64),
        &"c".repeat(64),
        "recorded",
        1,
        2,
    )
    .unwrap();
    let replay = SingleInstrumentReplay::new(source, bars, &start).unwrap();
    let panel = replay.panel();
    let symbol = &panel.instrument_ids()[0];
    let price = OnlyPrice::new("10".parse().unwrap(), 2).unwrap();
    let policy = SpotLimitPolicy::new(rules(), price.clone(), price).unwrap();
    let mean = FrozenFactor {
        revision: "f".repeat(64),
        expression: NamedFactorExpr::compile("mean", "Mean($close, 2)").unwrap(),
    };
    for factors in [&[][..], std::slice::from_ref(&mean)] {
        let bindings = factors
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
            .collect();
        let target = UnconditionalTarget(
            StrategyDefinition::new(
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
        );
        let strategy = SpotStrategy {
            callback: InstrumentCallback::new(&target, factors).unwrap(),
            replay: &replay,
            policy: &policy,
            precision: 2,
            run: target.definition().fingerprint(),
            pending: Rc::default(),
        };
        let mut events =
            FrozenReplay::new(panel, panel.snapshot(), panel.content_digest()).unwrap();
        let first = events.next_event().unwrap().unwrap();
        let mut engine = strategy
            .callback
            .engine(panel.instrument_ids().to_vec())
            .unwrap();
        let mut empty = View(Vec::new());
        let EventOutcome::Market(blocked) =
            engine.handle_event(&first, &strategy, &mut empty).unwrap()
        else {
            unreachable!()
        };
        assert_eq!(
            blocked.decision_block(),
            Some("CALLBACK_FACTOR_UNAVAILABLE")
        );
        assert!(blocked.intents().is_empty());
        let row = strategy.pending.take().unwrap();
        assert_eq!(row.decision.reason(), "fixed target");
        assert_eq!(row.decision.quantity(), Some(&"1".parse().unwrap()));
        assert_eq!(row.decision_block, blocked.decision_block());
        assert_eq!(row.input_identity, replay.inputs().records()[0].identity());
        assert_eq!(&row.at, blocked.timestamp());
        assert!(row.intent.is_none());
        let mut long = View(vec![
            ReadonlyPosition::new(symbol.clone(), "2".parse().unwrap(), None).unwrap(),
        ]);
        let mut reduction = strategy
            .callback
            .engine(panel.instrument_ids().to_vec())
            .unwrap();
        let EventOutcome::Market(sell) = reduction
            .handle_event(&first, &strategy, &mut long)
            .unwrap()
        else {
            unreachable!()
        };
        assert_eq!(sell.decision_block(), None);
        assert_eq!(sell.intents()[0].intent().side(), OnlyOrderSide::Sell);
        let row = strategy.pending.take().unwrap();
        assert_eq!(row.intent.as_ref(), Some(sell.intents()[0].intent()));
        assert_eq!(
            row.decision_identity,
            sell.intents()[0].intent().reason_code()
        );
        for (held, reason) in [("1", None), ("1.10", Some("SPOT_LIMIT_RULES"))] {
            let mut held = View(vec![
                ReadonlyPosition::new(symbol.clone(), held.parse().unwrap(), None).unwrap(),
            ]);
            let mut same = strategy
                .callback
                .engine(panel.instrument_ids().to_vec())
                .unwrap();
            let EventOutcome::Market(outcome) =
                same.handle_event(&first, &strategy, &mut held).unwrap()
            else {
                unreachable!()
            };
            let at_target = strategy.pending.take().unwrap();
            assert_eq!(at_target.decision.quantity(), Some(&"1".parse().unwrap()));
            assert_eq!(at_target.decision_block, reason);
            assert_eq!(outcome.decision_block(), reason);
            assert!(outcome.intents().is_empty() && at_target.intent.is_none());
        }
        if !factors.is_empty() {
            assert_eq!(blocked.values()[0], [None]);
            let missing = [NamedFactor::new("mean", None).unwrap()];
            for (n, reason) in [
                (1, MissingFactor::Warmup),
                (2, MissingFactor::MissingObservation),
            ] {
                let view = strategy.callback.factor_values(&missing, n).unwrap();
                assert_eq!(
                    view.iter().next().unwrap().1,
                    &StrategyFactor::Missing(reason)
                );
            }
            let second = events.next_event().unwrap().unwrap();
            let account = empty.account(&panel.timestamps()[1]).unwrap();
            assert!(matches!(
                strategy
                    .propose(symbol, &missing, &account, &|| Ok(Vec::new()))
                    .unwrap(),
                InstrumentProposal::Blocked("CALLBACK_FACTOR_UNAVAILABLE")
            ));
            let row = strategy.pending.take().unwrap();
            assert_eq!(row.factors.get("mean").unwrap(), None);
            let EventOutcome::Market(buy) =
                engine.handle_event(&second, &strategy, &mut empty).unwrap()
            else {
                unreachable!()
            };
            assert_eq!(buy.decision_block(), None);
            assert_eq!(buy.intents()[0].intent().side(), OnlyOrderSide::Buy);
            let row = strategy.pending.take().unwrap();
            assert_eq!(
                row.factors.get("mean").unwrap(),
                Some(&"10.5".parse().unwrap())
            );
            assert_eq!(row.intent.as_ref(), Some(buy.intents()[0].intent()));
        }
    }
}
