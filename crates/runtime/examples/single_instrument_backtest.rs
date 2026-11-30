use onlyalpha_broker::Scope;
use onlyalpha_broker_virtual::VirtualBroker;
use onlyalpha_domain::{
    base::OnlyDomainModel,
    calendar::OnlyTradingCalendar,
    fee::{
        OnlyOrderFeeApplicabilityScopeIdentity, OnlyOrderFeeApplicabilityScopeIdentityInput,
        OnlyOrderFeePolicyBinding, OnlyOrderFeePolicyBindingInput,
    },
    identifiers::{OnlyInstrumentId, OnlyOrderId},
    market::OnlyBar,
    numeric::{only_multiply, only_quantize},
    time::OnlyTimestamp,
    value::{OnlyCurrency, OnlyMoney, OnlyPrice, OnlyQuantity},
};
use onlyalpha_execution::{Error, digest};
use onlyalpha_runtime::{
    NamedFactorExpr, OnlyAlphaRuntime, ResearchPanel, RunBinding, RunConfiguration,
    trading::{
        backtest::{
            BacktestRequest, ExecutionBinding, FrozenReplay, FrozenVenue, Inputs, MarketInput,
            MemoryRunSpec, NextOpenPolicy, Source, single_instrument_input_binding,
        },
        callback::FrozenFactor,
    },
};
use onlyalpha_strategy::{
    callback::{
        CallbackStrategy, InstrumentContext, InstrumentDecision, PortfolioContext,
        PortfolioDecision, StrategyError, StrategyResult, StrategySchedule,
    },
    definition::{FactorBinding, StrategyDefinition},
};
use serde_json::{Value, json};

struct MovingAverage {
    definition: StrategyDefinition,
    execution: String,
}

impl CallbackStrategy for MovingAverage {
    fn definition(&self) -> &StrategyDefinition {
        &self.definition
    }

    fn execution_fingerprint(&self) -> &str {
        &self.execution
    }

    fn on_bar(&self, ctx: &InstrumentContext<'_>) -> StrategyResult<InstrumentDecision> {
        let (Some(fast), Some(slow)) = (ctx.factors.get("fast")?, ctx.factors.get("slow")?) else {
            return InstrumentDecision::hold("均线尚未就绪");
        };
        if fast > slow {
            InstrumentDecision::target_quantity("4".parse().unwrap(), "快线高于慢线")
        } else if fast < slow {
            InstrumentDecision::target_quantity("0".parse().unwrap(), "快线低于慢线")
        } else {
            InstrumentDecision::hold("均线相等")
        }
    }

    fn on_rebalance(&self, _: &PortfolioContext<'_>) -> StrategyResult<PortfolioDecision> {
        Err(StrategyError::Callback("此示例仅处理单标的收盘".into()))
    }
}

struct FixedFee {
    configuration: String,
    currency: OnlyCurrency,
    settlement: Value,
    contracts: Value,
}

fn boundary(error: impl std::fmt::Display) -> Error {
    Error(error.to_string())
}

impl FixedFee {
    fn money(&self, amount: &str) -> Result<OnlyMoney, Error> {
        OnlyMoney::new(amount.parse().map_err(boundary)?, self.currency.clone()).map_err(boundary)
    }

    fn notional(&self, price: &OnlyPrice, quantity: &OnlyQuantity) -> Result<OnlyMoney, Error> {
        let exact = only_multiply(price.value(), quantity.value()).map_err(boundary)?;
        let amount = only_quantize(&exact, &"0.01".parse().unwrap()).map_err(boundary)?;
        OnlyMoney::new(amount, self.currency.clone()).map_err(boundary)
    }
}

impl NextOpenPolicy for FixedFee {
    fn binding(&self) -> Value {
        json!({"schema_version":1,"kind":"EXAMPLE_FIXED_FEE","configuration":self.configuration,
            "reference_policy":"MODEL_NEXT_OPEN","settlement_policy":self.settlement,
            "fee_contracts":digest(self.contracts.to_string().as_bytes())})
    }

    fn analytical_entry_quote(
        &self,
        price: &OnlyPrice,
        qty: &OnlyQuantity,
        context: &Value,
    ) -> Result<Value, Error> {
        Ok(
            json!({"schema_version":1,"kind":"ANALYTICAL_ESTIMATE","reference_policy":"MODEL_NEXT_OPEN",
            "venue_acceptance_proven":false,"policy_fingerprint":digest(self.binding().to_string().as_bytes()),
            "execution_price":price.to_record(),"quantity":qty.to_record(),"context":context,
            "gross_notional":self.notional(price, qty)?.to_record(),"charges":self.money("1.00")?.to_record(),
            "rebates":self.money("0.00")?.to_record()}),
        )
    }

    fn admission(&self, order: &Value, price: &OnlyPrice, context: &Value) -> Result<Value, Error> {
        let buy = order["side"] == "BUY";
        let mut contract = self.contracts[if buy {
            "fee_contract"
        } else {
            "second_fee_contract"
        }]
        .clone();
        let original =
            OnlyOrderFeePolicyBinding::from_record(&contract["binding"]).map_err(boundary)?;
        let scope = original.applicability_scope();
        let instrument_id =
            OnlyInstrumentId::from_record(&order["instrument_id"]).map_err(boundary)?;
        let applicability_scope = OnlyOrderFeeApplicabilityScopeIdentity::create(
            OnlyOrderFeeApplicabilityScopeIdentityInput {
                market_product_id: scope.market_product_id().clone(),
                market: scope.market().clone(),
                venue: scope.venue().clone(),
                instrument_class: scope.instrument_class().clone(),
                broker_id: scope.broker_id().clone(),
                account_id: scope.account_id().clone(),
                instrument_id: instrument_id.clone(),
                charge_currency: self.currency.clone(),
                fingerprint: String::new(),
            },
        )
        .map_err(boundary)?;
        let binding = OnlyOrderFeePolicyBinding::create(OnlyOrderFeePolicyBindingInput {
            runtime_id: original.runtime_id().clone(),
            account_id: original.account_id().clone(),
            cluster_id: original.cluster_id().clone(),
            order_id: OnlyOrderId::from_record(&order["order_id"]).map_err(boundary)?,
            instrument_id,
            market_product_id: original.market_product_id().clone(),
            market_product_version: original.market_product_version().clone(),
            market_fee_pack: original.market_fee_pack().clone(),
            broker_fee_contract: original.broker_fee_contract().clone(),
            applicability_scope,
            order_fixed_schedules: original.order_fixed_schedules().clone(),
            fill_effective_families: original.fill_effective_families().clone(),
            charge_currency: self.currency.clone(),
            bound_at: OnlyTimestamp::from_record(
                &json!({"schema_version":1,"unix_nanos":context["time"]}),
            )
            .map_err(boundary)?,
            fingerprint: String::new(),
        })
        .map_err(boundary)?;
        contract["binding"] = binding.to_record();
        for kind in ["expected", "maximum"] {
            contract["estimate"][kind]["binding"] = binding.to_record();
            contract["estimate"][kind]["subject"]["order_id"] = order["order_id"].clone();
            contract["estimate"][kind]["subject"]["instrument_id"] = order["instrument_id"].clone();
        }
        let quantity = OnlyQuantity::from_record(&order["quantity"]).map_err(boundary)?;
        let notional = self.notional(price, &quantity)?.to_record();
        contract["funding"]["binding_fingerprint"] = json!(binding.fingerprint());
        contract["funding"]["order_id"] = order["order_id"].clone();
        if buy {
            contract["funding"]["principal_reservation"] = notional.clone();
            contract["funding"]["total_reservation"] = notional.clone();
        }
        Ok(
            json!({"schema_version":1,"accepted":true,"contract":contract,"fee_budget":"1.00","notional":notional,
            "settlement_policy":self.settlement,"market_provenance":{"kind":"MODEL_RULE_DECISION",
            "verdict":"MODEL_ACCEPT","reference_policy":"MODEL_NEXT_OPEN","venue_acceptance_proven":false}}),
        )
    }

    fn fill(
        &self,
        _: &Value,
        price: &OnlyPrice,
        qty: &OnlyQuantity,
        _: &Value,
    ) -> Result<Value, Error> {
        Ok(
            json!({"schema_version":1,"charge_target":"1.00","rebate_target":"0.00",
            "gross_notional":self.notional(price, qty)?.to_record(),"settlement_policy":self.settlement}),
        )
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let bar_fixture = include_str!("../../../test-data/strategy/decisions-v2.jsonl");
    let sample: Value = serde_json::from_str(bar_fixture.lines().next().unwrap())?;
    let prices = ["1.00", "2.00", "3.00", "1.00", "2.00"];
    let source_id = digest(b"single_instrument_backtest");
    let mut rows = Vec::new();
    for (index, price) in prices.iter().enumerate() {
        let mut record = sample["record"].clone();
        for field in ["open", "high", "low", "close"] {
            record[field]["value"] = json!(price);
        }
        for field in ["bar_start", "bar_end", "ts_event"] {
            let time = OnlyTimestamp::from_datetime(record[field].as_str().unwrap().parse()?);
            let time =
                OnlyTimestamp::from_unix_nanos(time.unix_nanos() + index as i64 * 60_000_000_000);
            record[field] = json!(time.to_datetime_exact()?.to_string());
        }
        record["ts_init"] = record["ts_event"].clone();
        rows.push(MarketInput::new(
            &source_id,
            index as u64 + 1,
            "example",
            OnlyBar::from_record(&record)?,
        )?);
    }
    let instrument = rows[0].bar().instrument_id().clone();
    let records = rows
        .iter()
        .map(|row| row.bar().to_record())
        .collect::<Vec<_>>();
    let snapshot = digest(json!(records).to_string().as_bytes());
    let source = Source::new(
        &source_id,
        &snapshot,
        &snapshot,
        "example",
        0,
        rows.len() as u64,
    )?;
    let inputs = Inputs::new(vec![source], rows)?;
    let bars = inputs.records();
    let closes = prices
        .iter()
        .map(|price| Some(price.parse().unwrap()))
        .collect();
    let times = bars
        .iter()
        .map(|row| OnlyTimestamp::from_unix_nanos(row.event_ns()))
        .collect();
    let panel = ResearchPanel::new(
        &snapshot,
        vec![(instrument.clone(), times, [("close".into(), closes)].into())],
        1,
    )?;
    let replay = FrozenReplay::new(&panel, &snapshot, panel.content_digest())?;

    let settlement: Value =
        serde_json::from_str(include_str!("../../../test-data/settlement/common-v1.json"))?;
    let mut calendar = settlement["calendar"].clone();
    calendar["calendar_id"]["value"] = json!("offline-example");
    calendar["venue_id"]["value"] = json!(instrument.venue().value());
    calendar["effective_from"] = json!("2025-01-01");
    calendar["effective_to"] = json!("2026-01-01");
    calendar["holidays"] = json!([]);
    let input_binding = single_instrument_input_binding(
        &instrument,
        bars[0].bar().bar_type().semantic(),
        &OnlyTradingCalendar::from_record(&calendar)?,
    )?;
    let factors = [("fast", "Mean($close, 1)"), ("slow", "Mean($close, 2)")]
        .into_iter()
        .map(|(alias, source)| {
            let expression = NamedFactorExpr::compile(alias, source)?;
            Ok(FrozenFactor {
                revision: digest(expression.expr().canonical().as_bytes()),
                expression,
            })
        })
        .collect::<Result<Vec<_>, Error>>()?;
    let factor_bindings = factors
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
    let artifact = digest(&std::fs::read(std::env::current_exe()?)?);
    let definition = StrategyDefinition::new(
        StrategySchedule::InstrumentBarClose,
        artifact.clone(),
        factor_bindings,
        Default::default(),
        input_binding,
    )?;
    let execution = digest(
        json!({"kind":"NATIVE_EXAMPLE","definition":definition.fingerprint()})
            .to_string()
            .as_bytes(),
    );
    let strategy = MovingAverage {
        definition,
        execution,
    };
    let revision = strategy.definition.fingerprint();

    let config = json!({"schema_version":2,"account_checkpoint_version":5,"engine":"engine","runtime":"runtime",
        "account":"account","gateway":"gateway","generation":artifact,"runtime_kind":"BACKTEST",
        "currency":{"schema_version":1,"code":"CNY","precision":2,"currency_type":"FIAT"},"initial_cash":"100.00",
        "capitals":{"cluster":"100.00"},"profiles":{"cluster":{"schema_version":1,"revision":revision,"instruments":[instrument.to_string()],"rules":[]}},
        "instruments":[{"schema_version":1,"id":instrument.to_string(),"price_precision":2,"quantity_precision":0,"multiplier":"1"}]});
    let configuration = RunConfiguration::from_record(config.clone())?;
    let initial_ns = bars[0].opening().event_ns().to_string().parse()?;
    let settings = json!({"schema_version":2,"execution":config,"instrument":null,"calendar":calendar,
        "policy":{"schema_version":1,"kind":"NEXT_OPEN_LONG_ONLY_V1","quantity":{"schema_version":1,"value":"4","precision":0},
        "buy_multiplier":"1","sell_multiplier":"1","start_ns":bars[1].opening().event_ns().to_string(),
        "end_ns":bars.last().unwrap().event_ns().to_string()}});
    let scope = Scope::decode(
        &json!({"engine":config["engine"],"runtime":config["runtime"],"account":config["account"],
        "gateway":config["gateway"],"generation":config["generation"],"runtime_kind":config["runtime_kind"]}),
    )?;
    let policy = FixedFee {
        configuration: configuration.fingerprint().to_owned(),
        currency: OnlyCurrency::from_record(&config["currency"])?,
        settlement: settlement["policy"].clone(),
        contracts: serde_json::from_str(include_str!(
            "../../../test-data/execution/domain-inputs.json"
        ))?,
    };
    let matching = json!({"matching":{"type":"NEXT_OPEN_LONG_ONLY_V1","buy_multiplier":"1","sell_multiplier":"1"}});
    let broker = VirtualBroker::new(scope, &artifact, policy.money("100.00")?, &matching)?;
    let venue = FrozenVenue {
        artifact: artifact.clone(),
        settings: matching,
        source: onlyalpha_broker::digest(broker.source_binding()),
    };
    let binding = ExecutionBinding::new(
        &configuration,
        &settings,
        initial_ns,
        "cluster",
        &policy.binding(),
        &venue,
        &panel,
    )?;
    let run = RunBinding::for_callback(
        &configuration,
        &artifact,
        &inputs.fingerprint(),
        revision,
        strategy.definition.fingerprint(),
        &strategy.execution,
    )?
    .with_execution_fingerprint(binding.fingerprint())?;
    let spec = MemoryRunSpec {
        configuration,
        binding: run,
        policy_settings: settings,
        initial_ns,
        cluster: "cluster".into(),
    };

    let request = BacktestRequest {
        replay,
        spec: &spec,
        inputs: &inputs,
        factors: &factors,
        strategy: &strategy,
        venue: &venue,
    };
    let mut task = OnlyAlphaRuntime::new()?.backtest_callback(request, Box::new(policy))?;
    task.run(|_, _| Ok(()))?;
    let result = task.finish()?;
    let economic = result.session().economic_result();
    println!(
        "成交笔数 {}，期末现金 {}",
        economic["execution"]["trade_count"],
        economic["final_account"]["cash"].as_str().unwrap()
    );
    println!("回测执行绑定 {}", result.binding().fingerprint());
    Ok(())
}
