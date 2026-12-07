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
    numeric::{OnlyDecimal, only_multiply},
    time::OnlyTimestamp,
    value::{OnlyCurrency, OnlyMoney, OnlyPrice, OnlyQuantity},
};
use onlyalpha_runtime::{
    OnlyAlphaRuntime, RunConfiguration,
    trading::backtest::{
        BacktestAttributionSelection, BoundCallbackBacktest, CompletedCallbackBacktest, Error,
        MarketInput, NextOpenPolicy, SingleInstrumentReplay, Source,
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

struct BuyOnce {
    definition: StrategyDefinition,
    signal: OnlyTimestamp,
    quantity: OnlyDecimal,
}

impl CallbackStrategy for BuyOnce {
    fn definition(&self) -> &StrategyDefinition {
        &self.definition
    }

    fn execution_fingerprint(&self) -> &str {
        "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd"
    }

    fn on_bar(&self, context: &InstrumentContext<'_>) -> StrategyResult<InstrumentDecision> {
        if context.time.as_of == &self.signal {
            InstrumentDecision::target_quantity(self.quantity.clone(), "controlled opening holding")
        } else {
            InstrumentDecision::hold("hold")
        }
    }

    fn on_rebalance(&self, _: &PortfolioContext<'_>) -> StrategyResult<PortfolioDecision> {
        unreachable!("instrument bar close strategy")
    }
}

#[derive(Clone)]
struct FixedFeePolicy {
    binding: Value,
    currency: OnlyCurrency,
}

impl FixedFeePolicy {
    fn money(&self, amount: &str) -> Value {
        OnlyMoney::new(amount.parse().unwrap(), self.currency.clone())
            .unwrap()
            .to_record()
    }

    fn notional(&self, price: &OnlyPrice, quantity: &OnlyQuantity) -> Value {
        let value = only_multiply(price.value(), quantity.value()).unwrap();
        OnlyMoney::new(value, self.currency.clone())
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
        let fingerprint =
            crate::industry_archive::industry_raw_sha256(self.binding.to_string().as_bytes());
        Ok(json!({
            "schema_version":1,"kind":"ANALYTICAL_ESTIMATE",
            "reference_policy":"MODEL_NEXT_OPEN","venue_acceptance_proven":false,
            "policy_fingerprint":fingerprint,"execution_price":price.to_record(),
            "quantity":quantity.to_record(),"context":context,"gross_notional":self.notional(price, quantity),
            "charges":self.money("5.00"),"rebates":self.money("0"),
        }))
    }

    fn admission(&self, order: &Value, price: &OnlyPrice, context: &Value) -> Result<Value, Error> {
        assert_eq!(order["side"], "BUY");
        let fixture: Value = serde_json::from_str(include_str!(
            "../../../../../test-data/execution/domain-inputs.json"
        ))
        .unwrap();
        let mut contract = fixture["fee_contract"].clone();
        let original = OnlyOrderFeePolicyBinding::from_record(&contract["binding"]).unwrap();
        let scope = original.applicability_scope();
        let instrument_id = OnlyInstrumentId::from_record(&order["instrument_id"]).unwrap();
        let applicability = OnlyOrderFeeApplicabilityScopeIdentity::create(
            OnlyOrderFeeApplicabilityScopeIdentityInput {
                market_product_id: scope.market_product_id().clone(),
                market: scope.market().clone(),
                venue: instrument_id.venue().to_string(),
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
        funding["principal_reservation"]["amount"] = notional["amount"].clone();
        funding["total_reservation"]["amount"] = notional["amount"].clone();
        Ok(json!({
            "schema_version":1,"accepted":true,"contract":contract,"fee_budget":"5.00",
            "notional":notional,"settlement_policy":self.binding["settlement_policy"],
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

pub(super) fn run() -> (
    CompletedCallbackBacktest,
    OnlyTradingCalendar,
    OnlyInstrument,
) {
    let (completed, calendar, instrument, _) = run_with_closes("6", "110.00");
    (completed, calendar, instrument)
}

pub(super) fn shenzhen_calendar(shanghai: &OnlyTradingCalendar) -> OnlyTradingCalendar {
    let mut record = shanghai.to_record();
    record["venue_id"]["value"] = json!("XSHE");
    record["calendar_id"]["value"] = json!("controlled-shenzhen-equities");
    OnlyTradingCalendar::from_record(&record).unwrap()
}

pub(super) fn run_with_closes(
    target: &str,
    final_close: &str,
) -> (
    CompletedCallbackBacktest,
    OnlyTradingCalendar,
    OnlyInstrument,
    [MarketInput; 2],
) {
    let mut instrument: Value = serde_json::from_str(
        include_str!("../../../../../test-data/domain/instrument-records-v2.jsonl")
            .lines()
            .next()
            .unwrap(),
    )
    .unwrap();
    let instrument = &mut instrument["record"];
    instrument["instrument_id"]["symbol"]["value"] = json!("600000");
    instrument["instrument_id"]["venue"]["value"] = json!("XSHG");
    instrument["raw_symbol"]["value"] = json!("600000");
    instrument["timezone"] = json!("Asia/Shanghai");
    let cny = json!({"schema_version":1,"code":"CNY","precision":2,"currency_type":"FIAT"});
    instrument["quote_currency"] = cny.clone();
    instrument["settlement_currency"] = cny;
    let instrument = OnlyInstrument::from_record(instrument).unwrap();
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../../../test-data/settlement/common-v1.json"
    ))
    .unwrap();
    let mut calendar = fixture["calendar"].clone();
    calendar["timezone"]["name"] = json!("Asia/Shanghai");
    calendar["sessions"][0]["opens_at"] = json!("09:30:00");
    calendar["sessions"][0]["closes_at"] = json!("15:00:00");
    calendar["effective_from"] = json!("2025-01-01");
    calendar["effective_to"] = json!("2026-01-01");
    calendar["holidays"] = json!([]);
    let calendar = OnlyTradingCalendar::from_record(&calendar).unwrap();
    let spec = instrument.specification();
    let bars: Vec<_> = [
        ("2025-01-06", "06:56", "06:57", "100.00"),
        ("2025-01-06", "06:57", "06:58", "100.00"),
        ("2025-01-06", "06:59", "07:00", "100.00"),
        ("2025-01-07", "06:59", "07:00", final_close),
    ].into_iter().map(|(day, start, end, value)| {
        let price = json!({"schema_version":1,"value":value,"precision":2});
        let end = format!("{day}T{end}:00Z");
        OnlyBar::from_record(&json!({
            "schema_version":1,"bar_type":{"schema_version":2,"instrument_id":spec.instrument_id().to_record(),
                "semantic":{"schema_version":3,"formation":{"schema_version":1,"kind":"FIXED_DURATION",
                    "window_minutes":1,"stride_minutes":1,"alignment":"SESSION_START"},
                    "price_type":"LAST","adjustment_policy":"RAW"}},
            "open":price,"high":price,"low":price,"close":price,
            "volume":{"schema_version":1,"value":"100","precision":0},"quote_volume":null,
            "turnover":null,"trade_count":10,"open_interest":null,"is_closed":true,"revision":0,
            "adjustment_type":"RAW","trading_day":day,"session_type":"REGULAR",
            "bar_start":format!("{day}T{start}:00Z"),"bar_end":end,"ts_event":end,"ts_init":end,
        })).unwrap()
    }).collect();
    let sample = OnlyTimestamp::from_datetime(*bars[1].bar_start());
    let signal = OnlyTimestamp::from_datetime(*bars[1].bar_end());
    let source = Source::new(
        &"c".repeat(64),
        &"1".repeat(64),
        &"2".repeat(64),
        "recorded",
        0,
        bars.len() as u64,
    )
    .unwrap();
    let replay = SingleInstrumentReplay::new(source, bars, &sample).unwrap();
    let strategy = BuyOnce {
        definition: StrategyDefinition::new(
            StrategySchedule::InstrumentBarClose,
            "e".repeat(64),
            Default::default(),
            Default::default(),
            replay.strategy_input(&calendar).unwrap(),
        )
        .unwrap(),
        signal,
        quantity: target.parse().unwrap(),
    };
    let generation = "a".repeat(64);
    let scope = Scope::backtest(
        &"engine".parse().unwrap(),
        &"runtime".parse().unwrap(),
        &"gateway".parse().unwrap(),
        &"account".parse().unwrap(),
        &generation,
    )
    .unwrap();
    let cash = OnlyMoney::new("1005".parse().unwrap(), spec.quote_currency().clone()).unwrap();
    let quantity = OnlyQuantity::new("1".parse().unwrap(), *spec.quantity_precision()).unwrap();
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
        &instrument,
        &cash,
        &"cluster".parse().unwrap(),
        &cash,
        &strategy.definition,
    )
    .unwrap();
    let policy = FixedFeePolicy {
        binding: json!({"schema_version":1,"kind":"CONTROLLED_FIXED_FEE",
            "configuration":configuration.fingerprint(),"reference_policy":"MODEL_NEXT_OPEN",
            "settlement_policy":fixture["policy"],"charge":"5.00"}),
        currency: spec.quote_currency().clone(),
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
    let request = bound.request(&[]).unwrap();
    let inputs = request.inputs.records();
    let selection =
        BacktestAttributionSelection::new(inputs[2].identity(), inputs[3].identity()).unwrap();
    let closing_inputs = [inputs[2].clone(), inputs[3].clone()];
    let mut task = OnlyAlphaRuntime::new()
        .unwrap()
        .backtest_callback(request, Box::new(policy))
        .unwrap();
    task.run(|_, _| Ok(())).unwrap();
    (
        task.finish_with_attribution(selection).unwrap(),
        calendar,
        instrument,
        closing_inputs,
    )
}
