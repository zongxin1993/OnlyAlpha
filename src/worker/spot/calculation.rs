//! 装配已核验的现货输入，执行和复核各自创建 Runtime。无签发、认领或落库权限。
use super::{
    Error, MOVING_AVERAGE_ENTRY,
    failure::{ComputationFailure, Stage},
    registry_for_executable,
};
use onlyalpha_broker::Scope;
use onlyalpha_broker_virtual::NextOpenBroker;
use onlyalpha_domain::{
    calendar::OnlyTradingCalendar,
    value::{OnlyMoney, OnlyQuantity},
};
use onlyalpha_json::Value;
use onlyalpha_runtime::{
    OnlyAlphaRuntime, RunConfiguration,
    trading::{
        NamedFactorExpr,
        backtest::{
            BoundCallbackBacktest, CompletedCallbackBacktest, SingleInstrumentReplay,
            VerifiedCallbackCompletion,
        },
        callback::FrozenFactor,
    },
};
use onlyalpha_strategy::{
    callback::{CallbackStrategy, NativeInstrumentStrategy, StrategyParameter},
    definition::StrategyDefinition,
};
use onlyalpha_wasm_host::{
    is_valid_sha256_hex,
    spot_market::{SpotMarket, SpotPolicy},
};
pub(super) type Result<T> = std::result::Result<T, Error>;
pub(super) type Computation<T> = std::result::Result<T, ComputationFailure>;

pub(super) fn text<'a>(record: &'a Value, key: &str) -> Result<&'a str> {
    record[key].as_str().ok_or(Error::Invalid)
}

pub(super) fn checked<T, E>(result: std::result::Result<T, E>) -> Result<T> {
    result.map_err(|_| Error::Invalid)
}

pub(super) fn factors(record: &Value) -> Result<[FrozenFactor; 2]> {
    // 两个别名、每项的两个字符串均须实际存在，额外字段也拒绝。
    if record.as_object().is_none_or(|map| map.len() != 2) {
        return Err(Error::Invalid);
    }
    let compile = |alias: &str| -> Result<FrozenFactor> {
        let entry = &record[alias];
        if entry.as_object().is_none_or(|map| map.len() != 2) {
            return Err(Error::Invalid);
        }
        let revision = text(entry, "revision")?;
        let source = text(entry, "expression")?;
        if !is_valid_sha256_hex(revision) || source.len() > 64 * 1024 {
            return Err(Error::Invalid);
        }
        Ok(FrozenFactor {
            revision: revision.into(),
            expression: checked(NamedFactorExpr::compile(alias, source))?,
        })
    };
    Ok([compile("fast")?, compile("slow")?])
}

pub(super) struct Run {
    pub(super) replay: SingleInstrumentReplay,
    pub(super) broker: NextOpenBroker,
    pub(super) configuration: RunConfiguration,
    calendar: OnlyTradingCalendar,
    pub(super) quantity: OnlyQuantity,
    executable: String,
    pub(super) strategy: NativeInstrumentStrategy,
    pub(super) factors: [FrozenFactor; 2],
}

impl Run {
    pub(super) fn assemble(
        input: &Value,
        market: SpotMarket,
        replay: SingleInstrumentReplay,
        simulation: &Value,
        executable: &str,
    ) -> Result<(Self, SpotPolicy)> {
        let definition = checked(StrategyDefinition::from_record(&input["definition"]))?;
        let factors = factors(&input["factors"])?;
        let Some(StrategyParameter::Decimal(target)) = definition.params().get("target_quantity")
        else {
            return Err(Error::Invalid);
        };
        if definition.params().len() != 1
            || target.is_negative()
            || target.is_zero()
            || definition.to_record() != input["definition"]
            || definition.input() != &checked(replay.strategy_input(market.calendar()))?
        {
            return Err(Error::Invalid);
        }
        let instrument = market.instrument();
        let spec = instrument.specification();
        let quantity = checked(OnlyQuantity::new(
            target.clone(),
            *spec.quantity_precision(),
        ))?;
        let registry = checked(registry_for_executable(executable))?;
        let strategy = checked(registry.load(MOVING_AVERAGE_ENTRY, definition))?;
        checked(
            onlyalpha_runtime::trading::callback::InstrumentCallback::new(&strategy, &factors),
        )?;
        let scope = checked(Scope::backtest(
            &checked("onlyalpha-backtest".parse())?,
            &checked(text(input, "runtime_work_id")?.parse())?,
            &checked("virtual".parse())?,
            &checked("spot-cash".parse())?,
            text(input, "generation")?,
        ))?;
        let cash = checked(OnlyMoney::new(
            checked(text(simulation, "initial_cash")?.parse())?,
            spec.settlement_currency().clone(),
        ))?;
        if simulation["currency"] != cash.currency().code()
            || simulation["fee_currency"] != simulation["currency"]
        {
            return Err(Error::Invalid);
        }
        let broker = checked(NextOpenBroker::new(
            scope,
            executable,
            cash,
            checked(text(simulation, "buy_multiplier")?.parse())?,
            checked(text(simulation, "sell_multiplier")?.parse())?,
        ))?;
        let configuration = checked(RunConfiguration::next_open_cash_backtest(
            broker.scope(),
            instrument,
            broker.initial_cash(),
            &checked("moving-average".parse())?,
            broker.initial_cash(),
            strategy.definition(),
        ))?;
        let calendar = market.calendar().clone();
        let policy = checked(market.bind(
            &configuration,
            &checked(text(simulation, "fee_rate")?.parse())?,
        ))?;
        Ok((
            Self {
                replay,
                broker,
                configuration,
                calendar,
                quantity,
                executable: executable.into(),
                strategy,
                factors,
            },
            policy,
        ))
    }

    pub(super) fn bound(&self, policy: &SpotPolicy) -> Result<BoundCallbackBacktest<'_>> {
        checked(BoundCallbackBacktest::new(
            &self.replay,
            &self.broker,
            self.configuration.clone(),
            &self.calendar,
            &self.quantity,
            &self.executable,
            &self.strategy,
            policy,
        ))
    }

    pub(super) fn complete(&self, policy: SpotPolicy) -> Computation<CompletedCallbackBacktest> {
        let bound = self.bound(&policy)?;
        let runtime = OnlyAlphaRuntime::new().map_err(ComputationFailure::Unavailable)?;
        let request = bound
            .request(&self.factors)
            .map_err(ComputationFailure::Binding)?;
        let mut task = runtime
            .backtest_callback(request, Box::new(policy))
            .map_err(|error| ComputationFailure::execution(Stage::Create, error))?;
        task.run(|_, _| Ok(())).map_err(ComputationFailure::run)?;
        task.finish_with_cause().map_err(ComputationFailure::finish)
    }

    pub(super) fn compute(&self, policy: SpotPolicy) -> Computation<Vec<u8>> {
        self.complete(policy)?
            .completion_bytes()
            .map_err(ComputationFailure::encode)
    }

    pub(super) fn verify(
        &self,
        policy: &SpotPolicy,
        bytes: &[u8],
    ) -> Computation<VerifiedCallbackCompletion> {
        let bound = self.bound(policy)?;
        let request = bound
            .request(&self.factors)
            .map_err(ComputationFailure::Binding)?;
        OnlyAlphaRuntime::new()
            .map_err(ComputationFailure::Unavailable)?
            .verify_callback_completion(&request, policy, bytes)
            .map_err(ComputationFailure::Verification)
    }
}
