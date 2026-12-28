use crate::*;
use onlyalpha_analytics::{
    AttributionCut, AttributionPeriod, AttributionPortfolioScope, CycleEventKey, Metric,
};
use onlyalpha_broker::Scope;
use onlyalpha_broker_virtual::NextOpenBroker;
use onlyalpha_domain::{
    base::OnlyDomainModel,
    calendar::OnlyTradingCalendar,
    fee::{
        OnlyOrderFeeApplicabilityScopeIdentity, OnlyOrderFeeApplicabilityScopeIdentityInput,
        OnlyOrderFeePolicyBinding, OnlyOrderFeePolicyBindingInput,
    },
    identifiers::{OnlyInstrumentId, OnlyOrderId},
    instrument::OnlyInstrument,
    market::OnlyBar,
    numeric::{only_multiply, only_quantize},
    time::OnlyTimestamp,
    value::{OnlyMoney, OnlyPrice, OnlyQuantity},
};
use onlyalpha_runtime::{
    OnlyAlphaRuntime, RunConfiguration,
    trading::backtest::{
        BacktestAttributionSelection, BoundCallbackBacktest, CompletedCallbackBacktest, Error,
        MarketInput, NextOpenPolicy, SingleInstrumentReplay, Source, VerifiedBacktestAttribution,
    },
};
use onlyalpha_strategy::{
    callback::{
        CallbackStrategy, InstrumentContext, InstrumentDecision, PortfolioContext,
        PortfolioDecision, StrategyResult, StrategySchedule,
    },
    definition::StrategyDefinition,
};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicUsize, Ordering};

#[path = "factor_archive_projection.rs"]
mod factor_archive_projection;
#[path = "position_cycle_projection.rs"]
mod position_cycle_projection;

struct TargetStrategy {
    definition: StrategyDefinition,
    opening_signal: OnlyTimestamp,
    increase_signal: OnlyTimestamp,
    calls: AtomicUsize,
}

const CALLBACK_ARTIFACT: &str = "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";

impl CallbackStrategy for TargetStrategy {
    fn definition(&self) -> &StrategyDefinition {
        &self.definition
    }

    fn execution_fingerprint(&self) -> &str {
        CALLBACK_ARTIFACT
    }

    fn on_bar(&self, context: &InstrumentContext<'_>) -> StrategyResult<InstrumentDecision> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        let target = if context.time.as_of == &self.opening_signal {
            "6"
        } else if context.time.as_of == &self.increase_signal {
            "7"
        } else {
            return InstrumentDecision::hold("unchanged allocation");
        };
        InstrumentDecision::target_quantity(target.parse().unwrap(), "test holding")
    }

    fn on_rebalance(&self, _: &PortfolioContext<'_>) -> StrategyResult<PortfolioDecision> {
        unreachable!("instrument callback only")
    }
}

#[derive(Clone)]
struct FixedFeePolicy {
    binding: Value,
    opening_cash: OnlyMoney,
}

impl FixedFeePolicy {
    fn notional(&self, price: &OnlyPrice, quantity: &OnlyQuantity) -> Value {
        let notional = only_multiply(price.value(), quantity.value()).unwrap();
        let rounded = only_quantize(&notional, &"0.01".parse().unwrap()).unwrap();
        OnlyMoney::new(rounded, self.opening_cash.currency().clone())
            .unwrap()
            .to_record()
    }
}

impl NextOpenPolicy for FixedFeePolicy {
    fn binding(&self) -> Value {
        self.binding.clone()
    }

    fn analytical_entry_quote(
        &self,
        price: &OnlyPrice,
        quantity: &OnlyQuantity,
        context: &Value,
    ) -> Result<Value, Error> {
        let currency = self.opening_cash.currency();
        let money = |value| OnlyMoney::new(value, currency.clone()).unwrap().to_record();
        Ok(json!({
            "schema_version": 1,
            "kind": "ANALYTICAL_ESTIMATE",
            "reference_policy": "MODEL_NEXT_OPEN",
            "venue_acceptance_proven": false,
            "policy_fingerprint": onlyalpha_execution::digest(self.binding.to_string().as_bytes()),
            "execution_price": price.to_record(),
            "quantity": quantity.to_record(),
            "context": context,
            "gross_notional": self.notional(price, quantity),
            "charges": money("5.00".parse().unwrap()),
            "rebates": money("0".parse().unwrap()),
        }))
    }

    fn admission(&self, order: &Value, price: &OnlyPrice, context: &Value) -> Result<Value, Error> {
        let fixture: Value = serde_json::from_str(include_str!(
            "../../../../test-data/execution/domain-inputs.json"
        ))
        .unwrap();
        let mut contract = match order["side"].as_str().unwrap() {
            "BUY" => fixture["fee_contract"].clone(),
            "SELL" => fixture["second_fee_contract"].clone(),
            _ => unreachable!("cash callback order side"),
        };
        let original = OnlyOrderFeePolicyBinding::from_record(&contract["binding"]).unwrap();
        let scope = original.applicability_scope();
        let instrument_id = OnlyInstrumentId::from_record(&order["instrument_id"]).unwrap();
        let applicability = OnlyOrderFeeApplicabilityScopeIdentity::create(
            OnlyOrderFeeApplicabilityScopeIdentityInput {
                market_product_id: scope.market_product_id().clone(),
                market: scope.market().clone(),
                venue: scope.venue().clone(),
                instrument_class: scope.instrument_class().clone(),
                broker_id: scope.broker_id().clone(),
                account_id: scope.account_id().clone(),
                instrument_id: instrument_id.clone(),
                charge_currency: scope.charge_currency().clone(),
                fingerprint: String::new(),
            },
        )
        .unwrap();
        let binding = OnlyOrderFeePolicyBinding::create(OnlyOrderFeePolicyBindingInput {
            runtime_id: original.runtime_id().clone(),
            account_id: original.account_id().clone(),
            cluster_id: original.cluster_id().clone(),
            order_id: OnlyOrderId::from_record(&order["order_id"]).unwrap(),
            instrument_id,
            market_product_id: original.market_product_id().clone(),
            market_product_version: original.market_product_version().clone(),
            market_fee_pack: original.market_fee_pack().clone(),
            broker_fee_contract: original.broker_fee_contract().clone(),
            applicability_scope: applicability,
            order_fixed_schedules: original.order_fixed_schedules().clone(),
            fill_effective_families: original.fill_effective_families().clone(),
            charge_currency: original.charge_currency().clone(),
            bound_at: OnlyTimestamp::from_record(
                &json!({"schema_version":1,"unix_nanos":context["time"]}),
            )
            .unwrap(),
            fingerprint: String::new(),
        })
        .unwrap();
        contract["binding"] = binding.to_record();
        for kind in ["expected", "maximum"] {
            contract["estimate"][kind]["binding"] = binding.to_record();
            contract["estimate"][kind]["subject"]["order_id"] = order["order_id"].clone();
            contract["estimate"][kind]["subject"]["instrument_id"] = order["instrument_id"].clone();
        }
        let funding = &mut contract["funding"];
        funding["binding_fingerprint"] = json!(binding.fingerprint());
        funding["order_id"] = order["order_id"].clone();
        let notional = self.notional(
            price,
            &OnlyQuantity::from_record(&order["quantity"]).unwrap(),
        );
        if order["side"] == "BUY" {
            funding["principal_reservation"]["amount"] = notional["amount"].clone();
            funding["total_reservation"]["amount"] = notional["amount"].clone();
        }
        Ok(json!({
            "schema_version":1,"accepted":true,"contract":contract,"fee_budget":"5.00","notional":notional,
            "settlement_policy":self.binding["settlement_policy"],
            "market_provenance":{"kind":"MODEL_RULE_DECISION","verdict":"MODEL_ACCEPT",
                                 "reference_policy":"MODEL_NEXT_OPEN","venue_acceptance_proven":false},
        }))
    }

    fn fill(
        &self,
        _: &Value,
        price: &OnlyPrice,
        quantity: &OnlyQuantity,
        _: &Value,
    ) -> Result<Value, Error> {
        Ok(json!({
            "schema_version":1,"charge_target":"5.00","rebate_target":"0.00",
            "gross_notional":self.notional(price, quantity),"settlement_policy":self.binding["settlement_policy"],
        }))
    }
}

#[derive(Clone, Copy)]
enum ReplayCuts {
    Intraday,
    CommonDaily,
}

fn bars(instrument: &OnlyInstrument, cuts: ReplayCuts) -> Vec<OnlyBar> {
    let sessions = match cuts {
        ReplayCuts::Intraday => [
            ("2025-01-06", "01:30", "01:31"),
            ("2025-01-06", "01:31", "01:32"),
            ("2025-01-06", "01:32", "01:33"),
            ("2025-01-06", "01:33", "01:34"),
            ("2025-01-06", "01:34", "01:35"),
        ],
        ReplayCuts::CommonDaily => [
            ("2025-01-06", "06:56", "06:57"),
            ("2025-01-06", "06:57", "06:58"),
            ("2025-01-06", "06:59", "07:00"),
            ("2025-01-07", "06:59", "07:00"),
            ("2025-01-08", "06:59", "07:00"),
        ],
    };
    sessions
        .into_iter()
        .zip([
            ("98.00", "98.00"),
            ("99.00", "99.00"),
            ("100.00", "100.00"),
            ("100.00", "110.00"),
            ("120.00", "120.00"),
        ])
        .map(|((day, start, end), (open, close))| {
            minute_bar(instrument, day, start, end, [open, close, open, close])
        })
        .collect()
}

fn minute_bar(
    instrument: &OnlyInstrument,
    day: &str,
    start: &str,
    end: &str,
    [open, high, low, close]: [&str; 4],
) -> OnlyBar {
    let start = format!("{day}T{start}:00Z");
    let end = format!("{day}T{end}:00Z");
    let price = |value| json!({"schema_version":1,"value":value,"precision":2});
    OnlyBar::from_record(&json!({
        "schema_version":1,
        "bar_type":{
            "schema_version":2,
            "instrument_id":instrument.specification().instrument_id().to_record(),
            "semantic":{
                "schema_version":3,
                "formation":{"schema_version":1,"kind":"FIXED_DURATION","window_minutes":1,
                             "stride_minutes":1,"alignment":"SESSION_START"},
                "price_type":"LAST","adjustment_policy":"RAW",
            },
        },
        "open":price(open),"high":price(high),"low":price(low),"close":price(close),
        "volume":{"schema_version":1,"value":"100","precision":0},
        "quote_volume":null,"turnover":null,"trade_count":10,"open_interest":null,
        "bar_start":start,"bar_end":end,"ts_event":end,"ts_init":end,
        "is_closed":true,"revision":0,"adjustment_type":"RAW",
        "trading_day":day,"session_type":"REGULAR",
    }))
    .unwrap()
}

struct FrozenFixtureReader([SourceSnapshot; 2]);

impl AttributionSourceReader for FrozenFixtureReader {
    fn read(
        &self,
        pin: &SourcePin,
        _: &SourceContext,
    ) -> Result<Option<SourceSnapshot>, SourceReadError> {
        Ok(self
            .0
            .iter()
            .find(|snapshot| snapshot.binding.kind == pin.kind)
            .cloned())
    }
}

struct PublicReplay<'a> {
    instrument: &'a OnlyInstrument,
    calendar: &'a OnlyTradingCalendar,
    strategy: &'a TargetStrategy,
    complete: &'a dyn Fn() -> (CompletedCallbackBacktest, [MarketInput; 2]),
}

fn replay_instrument(cuts: ReplayCuts) -> OnlyInstrument {
    let mut instrument_row: Value = serde_json::from_str(
        include_str!("../../../../test-data/domain/instrument-records-v2.jsonl")
            .lines()
            .next()
            .unwrap(),
    )
    .unwrap();
    let cny = json!({"schema_version":1,"code":"CNY","precision":2,"currency_type":"FIAT"});
    instrument_row["record"]["quote_currency"] = cny.clone();
    instrument_row["record"]["settlement_currency"] = cny;
    if matches!(cuts, ReplayCuts::CommonDaily) {
        instrument_row["record"]["instrument_id"]["symbol"]["value"] = json!("600000");
        instrument_row["record"]["instrument_id"]["venue"]["value"] = json!("XSHG");
        instrument_row["record"]["raw_symbol"]["value"] = json!("600000");
        instrument_row["record"]["timezone"] = json!("Asia/Shanghai");
    }
    OnlyInstrument::from_record(&instrument_row["record"]).unwrap()
}

fn settlement_fixture() -> Value {
    serde_json::from_str(include_str!(
        "../../../../test-data/settlement/common-v1.json"
    ))
    .unwrap()
}

fn with_public_replay(cuts: ReplayCuts, test: impl FnOnce(PublicReplay<'_>)) {
    let instrument = replay_instrument(cuts);
    let fixture = settlement_fixture();
    let mut calendar = fixture["calendar"].clone();
    calendar["calendar_id"]["value"] = json!("attribution-test-calendar");
    match cuts {
        ReplayCuts::Intraday => calendar["venue_id"]["value"] = json!("X"),
        ReplayCuts::CommonDaily => {
            calendar["timezone"]["name"] = json!("Asia/Shanghai");
            calendar["sessions"][0]["opens_at"] = json!("09:30:00");
            calendar["sessions"][0]["closes_at"] = json!("15:00:00");
        }
    }
    calendar["effective_from"] = json!("2025-01-01");
    calendar["effective_to"] = json!("2026-01-01");
    calendar["holidays"] = json!([]);
    let calendar = OnlyTradingCalendar::from_record(&calendar).unwrap();
    let bars = bars(&instrument, cuts);
    let sample_start = OnlyTimestamp::from_datetime(*bars[1].bar_start());
    let opening_signal = OnlyTimestamp::from_datetime(*bars[1].bar_end());
    let increase_signal = OnlyTimestamp::from_datetime(*bars[2].bar_end());
    let replay = frozen_replay(bars, &sample_start);
    let strategy = TargetStrategy {
        definition: StrategyDefinition::new(
            StrategySchedule::InstrumentBarClose,
            "e".repeat(64),
            Default::default(),
            Default::default(),
            replay.strategy_input(&calendar).unwrap(),
        )
        .unwrap(),
        opening_signal,
        increase_signal,
        calls: AtomicUsize::new(0),
    };
    let (broker, configuration, cash, quantity) =
        callback_configuration(&instrument, &strategy.definition);
    let generation = "a".repeat(64);
    let policy = FixedFeePolicy {
        binding: json!({
            "schema_version":1, "kind":"CONTROLLED_FIXED_FEE",
            "configuration":configuration.fingerprint(), "reference_policy":"MODEL_NEXT_OPEN",
            "settlement_policy":fixture["policy"], "charge":"5.00",
        }),
        opening_cash: cash,
    };
    let bound = BoundCallbackBacktest::new(
        &replay,
        &broker,
        configuration,
        &calendar,
        &quantity,
        &generation,
        &strategy,
        &policy,
    )
    .unwrap();
    let complete = || {
        let request = bound.request(&[]).unwrap();
        let inputs = request.inputs.records();
        let selection =
            BacktestAttributionSelection::new(inputs[2].identity(), inputs[3].identity()).unwrap();
        let closing_inputs = [inputs[2].clone(), inputs[3].clone()];
        let mut task = OnlyAlphaRuntime::new()
            .unwrap()
            .backtest_callback(request, Box::new(policy.clone()))
            .unwrap();
        task.run(|_, _| Ok(())).unwrap();
        (
            task.finish_with_attribution(selection).unwrap(),
            closing_inputs,
        )
    };
    test(PublicReplay {
        instrument: &instrument,
        calendar: &calendar,
        strategy: &strategy,
        complete: &complete,
    });
}

fn frozen_replay(bars: Vec<OnlyBar>, sample_start: &OnlyTimestamp) -> SingleInstrumentReplay {
    let source = Source::new(
        &"c".repeat(64),
        &"1".repeat(64),
        &"2".repeat(64),
        "recorded",
        0,
        bars.len() as u64,
    )
    .unwrap();
    SingleInstrumentReplay::new(source, bars, sample_start).unwrap()
}

fn callback_configuration(
    instrument: &OnlyInstrument,
    definition: &StrategyDefinition,
) -> (NextOpenBroker, RunConfiguration, OnlyMoney, OnlyQuantity) {
    let generation = "a".repeat(64);
    let scope = Scope::backtest(
        &"engine".parse().unwrap(),
        &"runtime".parse().unwrap(),
        &"gateway".parse().unwrap(),
        &"account".parse().unwrap(),
        &generation,
    )
    .unwrap();
    let specification = instrument.specification();
    let cash = OnlyMoney::new(
        "1005".parse().unwrap(),
        specification.quote_currency().clone(),
    )
    .unwrap();
    let quantity =
        OnlyQuantity::new("1".parse().unwrap(), *specification.quantity_precision()).unwrap();
    let broker = NextOpenBroker::new(
        scope,
        &"f".repeat(64),
        cash.clone(),
        "1".parse().unwrap(),
        "1".parse().unwrap(),
    )
    .unwrap();
    let configuration = RunConfiguration::cash_backtest(
        broker.scope(),
        instrument,
        &cash,
        &"cluster".parse().unwrap(),
        &cash,
        definition,
    )
    .unwrap();
    (broker, configuration, cash, quantity)
}

fn source_context(verified: &VerifiedBacktestAttribution) -> SourceContext {
    let cut = |row: &onlyalpha_runtime::trading::backtest::VerifiedBacktestAttributionCut| {
        AttributionCut {
            key: CycleEventKey {
                unix_nanos: row.time_nanos(),
                sequence: row.event_ordinal(),
            },
            identity: row.identity().into(),
        }
    };
    SourceContext {
        run: verified.run_fingerprint().into(),
        portfolio: AttributionPortfolioScope {
            portfolio_id: verified.account_id().into(),
            source_ref: verified.run_fingerprint().into(),
        },
        period: AttributionPeriod {
            start: cut(verified.start()),
            end: cut(verified.end()),
            currency: verified.currency().clone(),
        },
    }
}

fn fixture_pin(snapshot: &SourceSnapshot) -> SourcePin {
    SourcePin {
        kind: snapshot.binding.kind,
        source_id: snapshot.binding.source_id.clone(),
        revision: snapshot.binding.revision.clone(),
        snapshot: snapshot.binding.snapshot.clone(),
        content_sha256: snapshot.content_sha256(),
        cutoff: snapshot.binding.cutoff.clone(),
    }
}

#[test]
fn public_entry_reconciles_the_paid_window_and_reads_without_rerunning_strategy() {
    with_public_replay(ReplayCuts::Intraday, reconcile_paid_window);
}

fn reconcile_paid_window(replay: PublicReplay<'_>) {
    let (completed, _) = (replay.complete)();
    let verified = completed.attribution_window().unwrap();
    let context = source_context(verified);
    let cutoff = SourceCutoff {
        unix_nanos: verified.end().time_nanos() + 3,
        identity: "report-cutoff".into(),
        closing: None,
    };
    let moment = |offset| SourceMoment {
        unix_nanos: verified.end().time_nanos() + offset,
        opening: None,
        closing: None,
        cutoff: None,
    };
    let snapshot = |kind, source: &str, facts| SourceSnapshot {
        binding: SourceBinding {
            kind,
            source_id: source.into(),
            revision: "revision-1".into(),
            snapshot: format!("{source}-frozen"),
            cutoff: cutoff.clone(),
            context: context.clone(),
        },
        facts,
    };
    let cash_return = snapshot(
        SourceKind::CashReturn,
        "cash-source",
        SourceFacts::CashReturn(Box::new(CashReturnFact {
            source_ref: "cash-interest-proof".into(),
            value: "0".parse().unwrap(),
            known_at: moment(1),
            acquired_at: Some(moment(2)),
        })),
    );
    let asset_return = snapshot(
        SourceKind::AssetReturns,
        "total-return-source",
        SourceFacts::AssetReturns(vec![AssetReturnFact {
            instrument: replay.instrument.specification().instrument_id().clone(),
            source_ref: "verified-total-return".into(),
            value: "0.1".parse().unwrap(),
            known_at: moment(1),
            acquired_at: Some(moment(2)),
            basis: AssetReturnBasis::TotalReturnExcludingAccountFees,
        }]),
    );
    let request = BacktestAttributionRequest {
        cutoff: cutoff.clone(),
        sources: BacktestAttributionSources {
            cash_return: Some(fixture_pin(&cash_return)),
            asset_returns: Some(fixture_pin(&asset_return)),
            ..Default::default()
        },
        strategy_requires_formal_reconciliation: false,
    };
    let reader = FrozenFixtureReader([cash_return, asset_return]);
    let calls = replay.strategy.calls.load(Ordering::Relaxed);
    let report = analyze_backtest_attribution(verified, &request, &reader).unwrap();
    let asset = &report.absolute_holdings.report;
    let value = |decimal: &str| Metric::Value(decimal.parse().unwrap());
    assert_eq!(asset.portfolio.cash_weight, value("0.4"));
    assert_eq!(asset.actual.actual_return, value("0.065"));
    assert_eq!(asset.portfolio.holdings_return, value("0.06"));
    assert_eq!(asset.actual.fee_contribution, value("-0.005"));
    assert_eq!(asset.actual.remaining_difference, value("0.01"));
    assert_eq!(report.fees.len(), 1);
    assert_eq!(
        report.fees[0].event.unix_nanos,
        report.period.start.key.unix_nanos
    );
    assert!(report.fees[0].event.sequence > report.period.start.key.sequence);
    assert!(matches!(
        report.relative_holdings,
        AttributionView::SourceIssue(SourceIssue::Unselected)
    ));
    assert_eq!(replay.strategy.calls.load(Ordering::Relaxed), calls);

    let (rebuilt, _) = (replay.complete)();
    let replay_report =
        analyze_backtest_attribution(rebuilt.attribution_window().unwrap(), &request, &reader)
            .unwrap();
    assert_eq!(report, replay_report);
}
