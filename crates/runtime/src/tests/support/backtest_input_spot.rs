use onlyalpha_broker::{Scope, digest};
use onlyalpha_broker_virtual::VirtualBroker;
use onlyalpha_domain::{
    base::OnlyDomainModel,
    enums::{OnlyCurrencyType, OnlyOffset, OnlyTimeInForce},
    execution::{OnlyOrderRequest, OnlyOrderRequestInput},
    identifiers::{OnlyAccountId, OnlyInstrumentId},
    market::OnlyBar,
    numeric::OnlyDecimal,
    strategy::{NamedFactor, OrderIntent, ReadonlyAccountState},
    time::OnlyTimestamp,
    value::{OnlyCurrency, OnlyMoney},
};
use onlyalpha_execution::digest as original_sha256;
use onlyalpha_runtime::{
    CompletedSession, Error, EventOutcome, NamedFactorExpr, OnlyAlphaRuntime, RunBinding,
    RunConfiguration, Session, StrategyPort, TradingEvent, TradingRunError, TradingRunState,
    trading::{
        backtest::{
            FrozenReplay, MemoryBacktestVenue, SingleInstrumentReplay, Source, VenueFingerprints,
        },
        execution::VirtualExecution,
        spot_owner::{SpotSessionOwner, spot_execution_fingerprint},
    },
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, env, fs, sync::OnceLock};

const DATA_VERSION: &str = "controlled-spot-minute-v1";
const QUOTE_PRECISION: u8 = 2;
const BASE_PRECISION: u8 = 3;

struct BuyOnFirstClose {
    first_close: OnlyTimestamp,
    budget: OnlyMoney,
}

impl StrategyPort for BuyOnFirstClose {
    fn decide(
        &self,
        instrument: &OnlyInstrumentId,
        factors: &[NamedFactor],
        account: &ReadonlyAccountState,
    ) -> Result<Vec<OrderIntent>, Error> {
        if account.timestamp() != &self.first_close
            || factors.first().and_then(NamedFactor::value) != Some(&"100".parse().unwrap())
        {
            return Ok(Vec::new());
        }
        let buy = OrderIntent::quote_market_buy(
            instrument.clone(),
            self.budget.clone(),
            OnlyTimeInForce::Day,
            "buy-on-first-close",
        )
        .map_err(|err| Error(err.to_string()))?;
        Ok(vec![buy])
    }
}

pub(super) struct SpotResult {
    pub(super) configuration: RunConfiguration,
    pub(super) binding: RunBinding,
    pub(super) broker_binding: Value,
    pub(super) broker_source: String,
    pub(super) completed: CompletedSession,
    pub(super) checkpoint: Value,
    pub(super) checkpoint_digest: String,
    pub(super) source_bytes: Vec<u8>,
    pub(super) source_digest: String,
}

pub(super) fn run_spot(
    bars: Vec<OnlyBar>,
    initial_quote_cash: &str,
    buy_budget: &str,
    fee_ceiling: Option<&str>,
    fill_quantities: &[&str],
    observe: impl FnMut(&TradingEvent, EventOutcome),
) -> SpotResult {
    drive_spot(
        controlled_replay(bars),
        initial_quote_cash,
        buy_budget,
        fee_ceiling,
        fill_quantities,
        false,
        observe,
    )
    .unwrap()
}

pub(super) fn check_spot_before_venue_drain() {
    let bars = spot_bars(&[("110.00", "110.00", "110.00", "110.00")]);
    drive_spot_to(
        controlled_replay(bars),
        "1000.00",
        "200.00",
        None,
        &["2.000"],
        ReplayEnd::BeforeDrain,
        |_, _| {},
    );
}

fn controlled_replay(bars: Vec<OnlyBar>) -> SingleInstrumentReplay {
    let start = OnlyTimestamp::from_datetime(*bars[0].bar_start());
    let terminal = terminal_time(bars.last().unwrap());
    let records: Vec<_> = bars.iter().map(OnlyDomainModel::to_record).collect();
    let snapshot = digest(&json!(records));
    let feed = Source::new(
        &digest(&json!([DATA_VERSION, bars[0].instrument_id().to_string()])),
        &snapshot,
        &digest(&json!([
            DATA_VERSION,
            snapshot,
            start.to_record(),
            terminal
        ])),
        DATA_VERSION,
        1,
        bars.len().try_into().unwrap(),
    )
    .unwrap();
    SingleInstrumentReplay::new(feed, bars, &start).unwrap()
}

fn terminal_time(bar: &OnlyBar) -> i64 {
    i64::try_from(OnlyTimestamp::from_datetime(*bar.ts_init()).unix_nanos()).unwrap() + 1
}

pub(super) fn drive_spot(
    replay: SingleInstrumentReplay,
    initial_quote_cash: &str,
    buy_budget: &str,
    fee_ceiling: Option<&str>,
    fill_quantities: &[&str],
    truncated: bool,
    observe: impl FnMut(&TradingEvent, EventOutcome),
) -> Option<SpotResult> {
    let end = if truncated {
        ReplayEnd::UnfilledOrder
    } else {
        ReplayEnd::Drained
    };
    drive_spot_to(
        replay,
        initial_quote_cash,
        buy_budget,
        fee_ceiling,
        fill_quantities,
        end,
        observe,
    )
}

#[derive(PartialEq, Eq)]
enum ReplayEnd {
    BeforeDrain,
    UnfilledOrder,
    Drained,
}

fn drive_spot_to(
    replay: SingleInstrumentReplay,
    initial_quote_cash: &str,
    buy_budget: &str,
    fee_ceiling: Option<&str>,
    fill_quantities: &[&str],
    end: ReplayEnd,
    mut observe: impl FnMut(&TradingEvent, EventOutcome),
) -> Option<SpotResult> {
    static ARTIFACT: OnceLock<String> = OnceLock::new();
    let artifact =
        ARTIFACT.get_or_init(|| original_sha256(&fs::read(env::current_exe().unwrap()).unwrap()));
    let account: OnlyAccountId = "spot-input".parse().unwrap();
    let scope = Scope::backtest(
        &"backtest-input".parse().unwrap(),
        &"spot".parse().unwrap(),
        &"virtual".parse().unwrap(),
        &account,
        artifact,
    )
    .unwrap();
    let inputs = replay.inputs();
    let first = inputs.records()[0].bar();
    let instrument = first.instrument_id().to_string();
    let first_close = OnlyTimestamp::from_datetime(*first.ts_init());
    let last_bar = inputs.records().last().unwrap().bar();
    let last_close = OnlyTimestamp::from_datetime(*last_bar.ts_init());
    let terminal = terminal_time(last_bar);
    let panel = replay.panel();
    let input_pin = MemoryBacktestVenue::input_fingerprint(panel, inputs, terminal);

    let quote = OnlyCurrency::new("USDT", QUOTE_PRECISION, OnlyCurrencyType::Crypto).unwrap();
    let base = OnlyCurrency::new("BTC", BASE_PRECISION, OnlyCurrencyType::Crypto).unwrap();
    let money = |amount: &str| OnlyMoney::new(amount.parse().unwrap(), quote.clone()).unwrap();
    let cash = money(initial_quote_cash);
    let budget = money(buy_budget);
    let fees = fee_ceiling
        .map(|amount| vec![json!({"maximum":money(amount).to_record(),"from_credit":false})])
        .unwrap_or_default();
    let strategy_pin = digest(&json!([
        artifact,
        first_close.to_record(),
        "$close == 100",
        budget.to_record(),
        fees
    ]));
    let mut config = scope.record();
    config["schema_version"] = json!(4);
    config["account_checkpoint_version"] = json!(5);
    config["currency"] = quote.to_record();
    config["initial_cash"] = json!(initial_quote_cash);
    config["capitals"] = json!({"spot":initial_quote_cash});
    config["profiles"] = json!({"spot":{"schema_version":1,"revision":strategy_pin,"instruments":[instrument],"rules":[]}});
    config["instruments"] = json!([{
        "schema_version":1,"id":instrument,"price_precision":QUOTE_PRECISION,
        "quantity_precision":BASE_PRECISION,"multiplier":"1"
    }]);
    config["spot_balances"] = json!([
        cash.to_record(),
        OnlyMoney::new("0.000".parse().unwrap(), base.clone())
            .unwrap()
            .to_record()
    ]);
    config["spot_base_currencies"] = json!({(instrument):base.to_record()});
    let configuration = RunConfiguration::from_record(config).unwrap();

    let steps: Vec<_> = fill_quantities
        .iter()
        .enumerate()
        .map(|(index, qty)| json!({"bar_offset":index + 1,"quantity":qty}))
        .collect();
    let matching = json!({
        "matching":{"type":"NEXT_BAR_CASH_SPOT","partial_fill":{"mode":"SCHEDULE","steps":steps}},
        "latency":{"fill_ns":1},
    });
    let broker = VirtualBroker::new(scope.clone(), artifact, cash, &matching).unwrap();
    let broker_binding = broker.source_binding().clone();
    let broker_source = digest(&broker_binding);
    let rates = BTreeMap::new();
    let binding = RunBinding::for_callback(
        &configuration,
        artifact,
        &input_pin,
        &strategy_pin,
        &strategy_pin,
        artifact,
    )
    .unwrap()
    .with_execution_fingerprint(&spot_execution_fingerprint(&broker_source, &rates))
    .unwrap();
    let venue = MemoryBacktestVenue::new(
        &configuration,
        panel,
        artifact,
        &matching,
        inputs,
        terminal,
        VenueFingerprints {
            source: &broker_source,
            inputs: &input_pin,
        },
    )
    .unwrap();
    let owner = SpotSessionOwner::new(
        Session::new(&configuration, &binding).unwrap(),
        scope,
        &broker_source,
        rates,
        move |intent: &OrderIntent, _: &OnlyTimestamp, _: &OnlyDecimal| {
            quote_admission(intent, &account, &fees)
        },
    )
    .unwrap();
    let restore = |checkpoint: &Value, checkpoint_digest: &str| {
        Session::restore_spot_prefix(
            &configuration,
            &binding,
            &broker_binding,
            &broker_source,
            65_536,
            checkpoint,
            checkpoint_digest,
        )
    };
    if end == ReplayEnd::BeforeDrain {
        let (mut checkpoint, checkpoint_digest) =
            venue.spot_replay_checkpoint(owner.session()).unwrap();
        let (restored, _) = restore(&checkpoint, &checkpoint_digest).unwrap();
        assert_eq!(restored.sequence(), 0);
        assert!(matches!(
            restored.finish_between(0, terminal),
            Err(Error(code)) if code == "MEMORY_SPOT_VENUE_COMPLETION_REQUIRED"
        ));

        assert!(
            checkpoint
                .as_object_mut()
                .unwrap()
                .remove("market")
                .is_some()
        );
        let (restored, _) = restore(&checkpoint, &digest(&checkpoint)).unwrap();
        assert!(matches!(
            restored.finish(),
            Err(Error(code)) if code == "MEMORY_SPOT_VENUE_COMPLETION_REQUIRED"
        ));
    }
    let mut task = OnlyAlphaRuntime::new()
        .unwrap()
        .backtest_with_ports(
            FrozenReplay::new(panel, panel.snapshot(), panel.content_digest()).unwrap(),
            &configuration,
            vec![NamedFactorExpr::compile("close", "$close").unwrap()],
            BuyOnFirstClose {
                first_close,
                budget,
            },
            VirtualExecution::new(owner, venue).unwrap(),
        )
        .unwrap();
    let state = task.run(|event, outcome| {
        if end == ReplayEnd::BeforeDrain
            && matches!(&outcome, EventOutcome::Market(bar) if bar.timestamp() == &last_close)
        {
            return Err(Error("TEST_STOP_AFTER_LAST_CLOSE".into()));
        }
        observe(event, outcome);
        Ok(())
    });
    if end == ReplayEnd::BeforeDrain {
        assert!(
            matches!(state, Err(TradingRunError::Consumption { error, .. }) if error.0 == "TEST_STOP_AFTER_LAST_CLOSE")
        );
    } else {
        assert!(matches!(state.unwrap(), TradingRunState::Drained));
    }
    let (_, _, _, execution) = task.into_parts();
    let (owner, venue) = execution.into_parts();
    if end == ReplayEnd::BeforeDrain {
        let (checkpoint, checkpoint_digest) =
            venue.spot_replay_checkpoint(owner.session()).unwrap();
        assert!(
            matches!(venue.finish(), Err(Error(code)) if code == "BACKTEST_REPLAY_VENUE_INPUT_OPEN")
        );
        let (mut restored, _) = restore(&checkpoint, &checkpoint_digest).unwrap();
        assert_eq!(restored.retained_facts().len(), inputs.records().len());
        let last = restored.retained_facts().last().unwrap().input();
        assert_eq!(last["op"], "SPOT_VALUATION");
        assert_eq!(last["time"], terminal - 1);
        for sequence in 1..=restored.sequence() {
            restored.acknowledge(sequence).unwrap();
        }
        let result = restored.finish().err();
        assert_eq!(
            result.map(|error| error.0).as_deref(),
            Some("MEMORY_SPOT_VENUE_COMPLETION_REQUIRED"),
            "末根已完成估值但场所尚未终止，恢复前缀不能产生完成结果"
        );
        return None;
    }
    if end == ReplayEnd::UnfilledOrder {
        assert!(
            owner
                .session()
                .retained_facts()
                .iter()
                .all(|fact| fact.input()["op"] != "FILL")
        );
        assert!(
            matches!(venue.finish(), Err(Error(code)) if code == "BACKTEST_REPLAY_VIRTUAL_MEMORY_NOT_DRAINED")
        );
        return None;
    }
    let (checkpoint, checkpoint_digest) = venue.spot_replay_checkpoint(owner.session()).unwrap();
    let venue = venue.finish().unwrap();
    let (source_bytes, source_digest) = venue.spot_source_trace().unwrap();
    let completed = owner.finish_with_venue(&venue).unwrap();
    Some(SpotResult {
        configuration,
        binding,
        broker_binding,
        broker_source,
        completed,
        checkpoint,
        checkpoint_digest,
        source_bytes,
        source_digest,
    })
}

// 测试场所事先给出准入结论和费用上限，Runtime 校验委托关联并交 Fee 处理预留。
fn quote_admission(
    intent: &OrderIntent,
    account: &OnlyAccountId,
    fees: &[Value],
) -> Result<Value, Error> {
    let invalid = |err: onlyalpha_domain::errors::OnlyDomainError| Error(err.to_string());
    let principal = intent.quote_budget().cloned().expect("报价币买入预算");
    let request = OnlyOrderRequest::new(OnlyOrderRequestInput {
        request_id: intent.reason_code().parse().map_err(invalid)?,
        instrument_id: intent.instrument().clone(),
        side: intent.side(),
        order_type: intent.order_type(),
        quantity: None,
        quote_budget: Some(principal.clone()),
        base_quantity_precision: Some(BASE_PRECISION),
        time_in_force: intent.time_in_force(),
        account_id: Some(account.clone()),
        offset: OnlyOffset::None,
        price: None,
        stop_price: None,
        expire_time: None,
        tags: Vec::new(),
        metadata: BTreeMap::new(),
        execution_intent: None,
    })
    .map_err(invalid)?
    .to_record();
    Ok(json!({
        "schema_version":1,"request":request,"principal":principal.to_record(),"fee_budget":fees,
        "market":{"schema_version":1,"verdict":"ACCEPT","source_ref":"controlled-spot-admission-v1",
            "request_digest":digest(&request)},
    }))
}

pub(super) fn spot_bars(prices: &[(&str, &str, &str, &str)]) -> Vec<OnlyBar> {
    // 复用共享领域记录的结构，标的、价格和时间由受控现货样本给出。
    let fixture: Vec<Value> = serde_json::from_str(include_str!(
        "../../../../../test-data/crypto-backtest/usdm-contract-bars-v1.json"
    ))
    .unwrap();
    let mut template = fixture[0].clone();
    let instrument: OnlyInstrumentId = "BTCUSDT.BINANCE".parse().unwrap();
    template["bar_type"]["instrument_id"] = instrument.to_record();
    template["trading_day"] = json!("2026-12-01");
    template["volume"] = json!({"schema_version":1,"value":"1.000","precision":BASE_PRECISION});
    for field in ["quote_volume", "turnover", "trade_count", "open_interest"] {
        template[field] = Value::Null;
    }
    let time = |index: usize| {
        OnlyTimestamp::from_unix_millis((super::DAY_START_MS + index as i64 * 60_000).into())
            .to_datetime_exact()
            .unwrap()
            .to_string()
    };
    prices
        .iter()
        .enumerate()
        .map(|(index, &(open, high, low, close))| {
            let mut bar = template.clone();
            for (field, amount) in [
                ("open", open),
                ("high", high),
                ("low", low),
                ("close", close),
            ] {
                bar[field]["value"] = json!(amount);
            }
            bar["bar_start"] = json!(time(index));
            bar["bar_end"] = json!(time(index + 1));
            bar["ts_event"] = bar["bar_end"].clone();
            bar["ts_init"] = bar["bar_end"].clone();
            OnlyBar::from_record(&bar).unwrap()
        })
        .collect()
}
