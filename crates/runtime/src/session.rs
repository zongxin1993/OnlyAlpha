//! Finite in-memory work; losing it requires deterministic recomputation.
//! None of these observations is a durable receipt or external dispatch permit.
use onlyalpha_broker::Scope;
use onlyalpha_domain::{
    base::OnlyDomainModel,
    execution_history::{
        ECONOMIC_PAGE_ROWS, EconomicPages, economic_page_range, economic_page_rows,
    },
    identifiers::OnlyClusterId,
    instrument::OnlyInstrument,
    time::OnlyTimestamp,
    value::OnlyMoney,
};
use onlyalpha_execution::{CompletedWorkingState, Components, Error, WorkingState, WorkingStep};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::{Arc, OnceLock, RwLock},
};

#[cfg(test)]
#[path = "tests/spot_cumulative.rs"]
mod spot_cumulative_tests;
#[cfg(test)]
#[path = "tests/spot_reconciliation.rs"]
mod spot_reconciliation_tests;
#[path = "trading/spot_replay.rs"]
mod spot_replay;
pub use spot_replay::SpotRecovery;

fn error(code: &str) -> Error {
    Error(code.into())
}
pub(crate) fn fingerprint(v: &Value) -> String {
    onlyalpha_domain::execution_history::record_digest(v)
}
pub(crate) fn sha(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}
#[derive(Clone, Debug)]
pub struct RunConfiguration {
    // 冻结后只读，任务及会话共享已核验的规范正文。
    value: Arc<Value>,
    fingerprint: String,
}
impl RunConfiguration {
    /// 绑定单标的现金现货的初始逐币余额。订单和成交仍经过有限经济会话。
    pub fn spot_cash_backtest(
        scope: &Scope,
        instrument: &OnlyInstrument,
        initial_quote_cash: &OnlyMoney,
        initial_balances: &[OnlyMoney],
        cluster: &OnlyClusterId,
        capital: &OnlyMoney,
        definition: &onlyalpha_strategy::definition::StrategyDefinition,
    ) -> Result<Self, Error> {
        let mut record = Self::cash_backtest(
            scope,
            instrument,
            initial_quote_cash,
            cluster,
            capital,
            definition,
        )?
        .into_record();
        let spec = instrument.specification();
        let base = spec
            .base_currency()
            .as_ref()
            .ok_or_else(|| error("CASH_BACKTEST_BASE_ASSET"))?;
        record["schema_version"] = json!(4);
        record["spot_balances"] = json!(
            initial_balances
                .iter()
                .map(OnlyDomainModel::to_record)
                .collect::<Vec<_>>()
        );
        record["spot_base_currencies"] =
            json!({(spec.instrument_id().to_string()): base.to_record()});
        Self::from_record(record)
    }

    /// 单簇回测以冻结定义的内容指纹作为本地策略修订。
    pub fn cash_backtest(
        scope: &Scope,
        instrument: &OnlyInstrument,
        initial_cash: &OnlyMoney,
        cluster: &OnlyClusterId,
        capital: &OnlyMoney,
        definition: &onlyalpha_strategy::definition::StrategyDefinition,
    ) -> Result<Self, Error> {
        Self::from_record(Self::cash_record(
            scope,
            instrument,
            initial_cash,
            cluster,
            capital,
            definition,
        )?)
    }

    /// Single-instrument finite playback. Only a frozen callback driver with
    /// matching next-open policy, inputs and venue can instantiate this run.
    pub fn next_open_cash_backtest(
        scope: &Scope,
        instrument: &OnlyInstrument,
        initial_cash: &OnlyMoney,
        cluster: &OnlyClusterId,
        capital: &OnlyMoney,
        definition: &onlyalpha_strategy::definition::StrategyDefinition,
    ) -> Result<Self, Error> {
        let mut value = Self::cash_record(
            scope,
            instrument,
            initial_cash,
            cluster,
            capital,
            definition,
        )?;
        if value["runtime_kind"] != "BACKTEST" {
            return Err(error("CASH_BACKTEST_CONFIGURATION"));
        }
        value["schema_version"] = json!(5);
        value["account_checkpoint_version"] = json!(6);
        value["admission_limits"] = json!({"schema_version":1,"kind":"NO_CUMULATIVE_LIMIT"});
        Ok(Self {
            fingerprint: fingerprint(&value),
            value: Arc::new(value),
        })
    }

    fn cash_record(
        scope: &Scope,
        instrument: &OnlyInstrument,
        initial_cash: &OnlyMoney,
        cluster: &OnlyClusterId,
        capital: &OnlyMoney,
        definition: &onlyalpha_strategy::definition::StrategyDefinition,
    ) -> Result<Value, Error> {
        let instrument = instrument.specification();
        if instrument.market_type().as_str() != "CASH"
            || instrument.contract_multiplier().value() != &"1".parse().expect("unit multiplier")
            || instrument.quote_currency() != initial_cash.currency()
            || instrument.settlement_currency() != initial_cash.currency()
            || capital.currency() != initial_cash.currency()
            || capital.amount() != initial_cash.amount()
        {
            return Err(error("CASH_BACKTEST_CONFIGURATION"));
        }
        let fixed_amount = |money: &OnlyMoney| -> Result<String, Error> {
            let precision = i64::from(money.currency().precision());
            let amount = money
                .amount()
                .to_bounded_plain_string(140, precision)
                .filter(|_| !money.amount().is_negative())
                .ok_or_else(|| error("CASH_BACKTEST_AMOUNT"))?;
            let amount: onlyalpha_operators::algebra::Decimal =
                amount.parse().map_err(|_| error("CASH_BACKTEST_AMOUNT"))?;
            Ok(amount.with_scale(precision).to_plain_string())
        };
        let mut record = scope.record();
        record["schema_version"] = json!(2);
        record["account_checkpoint_version"] = json!(5);
        record["currency"] = initial_cash.currency().to_record();
        record["initial_cash"] = json!(fixed_amount(initial_cash)?);
        record["capitals"] = json!({cluster.value(): fixed_amount(capital)?});
        let id = instrument.instrument_id().to_string();
        record["profiles"] = json!({cluster.value():{
            "schema_version":1,"revision":definition.fingerprint(),"instruments":[id],"rules":[],
        }});
        record["instruments"] = json!([{
            "schema_version":1,"id":id,"price_precision":instrument.price_precision(),
            "quantity_precision":instrument.quantity_precision(),"multiplier":"1",
        }]);
        Ok(record)
    }

    pub fn from_record(value: Value) -> Result<Self, Error> {
        let value = Arc::new(value);
        let owners = Components::new(Arc::clone(&value))?;
        Ok(Self {
            fingerprint: owners.configuration_fingerprint()?,
            value,
        })
    }
    pub fn record(&self) -> &Value {
        &self.value
    }
    /// 在复核期间共享同一份不可变配置及其原件页。
    pub fn shared_record(&self) -> Arc<Value> {
        Arc::clone(&self.value)
    }
    /// 消费冻结配置并取回完整原文。仅在其他会话仍共享该原文时复制。
    pub fn into_record(self) -> Value {
        Arc::unwrap_or_clone(self.value)
    }
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }
}
/// Explicit calculation pins. Value construction authenticates no asset,
/// Source permission, product Run, or publication; the backend owns those checks.
#[derive(Clone, Debug)]
pub struct RunBinding {
    value: Value,
    fingerprint: String,
}
impl RunBinding {
    /// Pins the supplied revision, definition and execution for kernel replay.
    /// The caller must verify their association against the original published revision.
    pub fn for_callback(
        configuration: &RunConfiguration,
        kernel_artifact: &str,
        input_pin: &str,
        strategy_revision: &str,
        definition: &str,
        callback_execution: &str,
    ) -> Result<Self, Error> {
        if ![
            kernel_artifact,
            input_pin,
            strategy_revision,
            definition,
            callback_execution,
        ]
        .into_iter()
        .all(sha)
        {
            return Err(error("MEMORY_BINDING_INVALID"));
        }
        let value = json!({
            "schema_version": 2,
            "configuration": configuration.fingerprint(),
            "kernel_artifact": kernel_artifact,
            "input_pin": input_pin,
            "strategy_revision": strategy_revision,
            "strategy_definition": definition,
            "callback_execution": callback_execution,
        });
        Ok(Self {
            fingerprint: fingerprint(&value),
            value,
        })
    }

    /// A declared driver pin only. The execution owner must compare its actual
    /// complete driver content; this grants no admission or dispatch capability.
    pub fn with_execution_fingerprint(mut self, execution: &str) -> Result<Self, Error> {
        if !sha(execution) {
            return Err(error("MEMORY_BINDING_INVALID"));
        }
        self.value["execution"] = json!(execution);
        self.fingerprint = fingerprint(&self.value);
        Ok(self)
    }

    /// 冻结逐币现货原生回调、双向限价和静态规则。估值仍按原场所来源核验。
    pub fn for_spot_limits(
        configuration: &RunConfiguration,
        kernel_artifact: &str,
        input_pin: &str,
        strategy: &onlyalpha_strategy::callback::NativeInstrumentStrategy,
        policy: &crate::trading::backtest::SpotLimitPolicy,
        venue_source: &str,
    ) -> Result<Self, Error> {
        use onlyalpha_strategy::callback::CallbackStrategy;
        let binding = Self::for_frozen_spot_limits(
            configuration,
            kernel_artifact,
            input_pin,
            strategy.definition(),
            policy,
            venue_source,
        )?;
        if binding.record()["callback_execution"] != strategy.execution_fingerprint() {
            return Err(error("MEMORY_SPOT_LIMIT_BINDING"));
        }
        Ok(binding)
    }

    /// 冷读只按原定义复核限价绑定，不装载回调。正式执行仍独立验证策略和场所。
    pub fn for_frozen_spot_limits(
        configuration: &RunConfiguration,
        kernel_artifact: &str,
        input_pin: &str,
        strategy: &onlyalpha_strategy::definition::StrategyDefinition,
        policy: &crate::trading::backtest::SpotLimitPolicy,
        venue_source: &str,
    ) -> Result<Self, Error> {
        let definition = strategy.fingerprint();
        let callback =
            onlyalpha_strategy::callback::NativeInstrumentRegistry::execution_fingerprint(
                definition,
            )
            .map_err(|_| error("MEMORY_SPOT_LIMIT_BINDING"))?;
        let config = configuration.record();
        let profile = config["profiles"]
            .as_object()
            .filter(|profiles| profiles.len() == 1)
            .and_then(|profiles| profiles.values().next())
            .ok_or_else(|| error("MEMORY_SPOT_LIMIT_BINDING"))?;
        if config["schema_version"] != 4 || profile["revision"] != definition || !sha(venue_source)
        {
            return Err(error("MEMORY_SPOT_LIMIT_BINDING"));
        }
        let mut binding = Self::for_callback(
            configuration,
            kernel_artifact,
            input_pin,
            definition,
            definition,
            &callback,
        )?;
        binding.value["schema_version"] = json!(3);
        binding.value["spot_limit_policy"] = policy.record();
        binding.with_execution_fingerprint(&crate::trading::spot_owner::spot_execution_fingerprint(
            venue_source,
            &BTreeMap::new(),
        ))
    }
    pub fn record(&self) -> &Value {
        &self.value
    }
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }
}
#[derive(Clone, Debug)]
pub struct TradingInput {
    value: Arc<Value>,
    encoded_bytes: usize,
}
impl TradingInput {
    pub fn from_record(value: Value) -> Result<Self, Error> {
        let encoded_bytes = onlyalpha_json::compact_len(&value);
        if encoded_bytes > 65536
            || value["schema_version"] != 1
            || !matches!(
                value["op"].as_str(),
                Some(
                    "ADMIT"
                        | "SUBMISSION"
                        | "ACCEPT"
                        | "CANCEL"
                        | "FILL"
                        | "VALUATION"
                        | "SPOT_VALUATION"
                        | "SETTLEMENT_MATURITY"
                        | "TERMINAL"
                        | "MARK"
                        | "INDEX"
                        | "FUNDING"
                )
            )
        {
            return Err(error("MEMORY_INPUT_INVALID"));
        }
        Ok(Self {
            value: Arc::new(value),
            encoded_bytes,
        })
    }
    pub fn record(&self) -> &Value {
        &self.value
    }
}
// 只接收会话已成功应用的原件。密集参考事件共享同一份页，索引按实际应用次序。
#[derive(Default)]
struct MinuteInputs {
    building: RwLock<EconomicPages>,
    complete: OnceLock<Value>,
}

impl std::fmt::Debug for MinuteInputs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MinuteInputs").finish_non_exhaustive()
    }
}

impl MinuteInputs {
    fn append(self: &Arc<Self>, events: &mut [Arc<AppliedEvent>]) -> Result<(), Error> {
        let mut pages = self
            .building
            .write()
            .map_err(|_| error("MEMORY_SESSION_FAILED"))?;
        for event in events {
            if !matches!(event.step, AppliedStep::Original(_)) {
                return Err(error("MEMORY_EVENT_SEQUENCE"));
            }
            // 调用方持有 Arc 时仍可按原身份读取，不能替换它持有的步骤。
            if let Some(event) = Arc::get_mut(event)
                && matches!(event.input()["op"].as_str(), Some("MARK" | "INDEX"))
            {
                let archived = AppliedStep::Reference {
                    sequence: event.sequence(),
                    identity: event
                        .input_id()
                        .ok_or_else(|| error("MEMORY_INPUT_INVALID"))?
                        .into(),
                    fingerprint: event.input_fingerprint().into(),
                    pages: Arc::clone(self),
                    input: OnceLock::new(),
                };
                let AppliedStep::Original(step) = std::mem::replace(&mut event.step, archived)
                else {
                    return Err(error("MEMORY_EVENT_SEQUENCE"));
                };
                pages.push(step.into_input());
            } else {
                pages.push(event.input().clone());
            }
        }
        Ok(())
    }

    fn finish(&self) -> Result<&Value, Error> {
        let mut pages = self
            .building
            .write()
            .map_err(|_| error("MEMORY_SESSION_FAILED"))?;
        Ok(self
            .complete
            .get_or_init(|| std::mem::take(&mut *pages).finish()))
    }

    fn read(&self, index: usize) -> Value {
        // 这些页没有导入接口，只有本会话通过领域编码器写入的已验原件。
        let pages = self.building.read().expect("session input pages");
        match self.complete.get() {
            None => pages.get(index).expect("sealed session input"),
            Some(body) => {
                let count = body["count"].as_u64().expect("session input count") as usize;
                economic_page_range(body, count, index..index + 1)
                    .expect("sealed session inputs")
                    .next()
                    .expect("session input index")
                    .expect("sealed session input")
            }
        }
    }
}

#[derive(Clone, Debug)]
enum AppliedStep {
    Original(WorkingStep),
    Reference {
        sequence: u64,
        identity: Box<str>,
        fingerprint: Box<str>,
        pages: Arc<MinuteInputs>,
        input: OnceLock<Box<Value>>,
    },
}

impl AppliedStep {
    fn input_fingerprint(&self) -> &str {
        match self {
            Self::Original(step) => step.input_fingerprint(),
            Self::Reference { fingerprint, .. } => fingerprint,
        }
    }

    fn payload_fingerprint(&self) -> Result<&str, onlyalpha_broker::Error> {
        match self {
            Self::Original(step) => Ok(step.payload_fingerprint()),
            Self::Reference { .. } => Err(broker_error("reference")),
        }
    }
}

/// Actual advancement observation; no decoder or public constructor.
#[derive(Clone, Debug)]
pub struct AppliedEvent {
    step: AppliedStep,
}
impl AppliedEvent {
    pub fn sequence(&self) -> u64 {
        match &self.step {
            AppliedStep::Original(step) => step.sequence(),
            AppliedStep::Reference { sequence, .. } => *sequence,
        }
    }
    pub fn input(&self) -> &Value {
        match &self.step {
            AppliedStep::Original(step) => step.input(),
            AppliedStep::Reference {
                sequence,
                pages,
                input,
                ..
            } => input.get_or_init(|| Box::new(pages.read(*sequence as usize - 1))),
        }
    }
    pub(crate) fn input_id(&self) -> Option<&str> {
        match &self.step {
            AppliedStep::Original(step) => step.input()["input_id"].as_str(),
            AppliedStep::Reference { identity, .. } => Some(identity),
        }
    }
    pub(crate) fn is_cancel(&self, request: &str) -> bool {
        matches!(&self.step, AppliedStep::Original(step)
            if step.input()["op"] == "CANCEL" && step.input()["payload"]["request_id"] == request)
    }
    pub(crate) fn input_fingerprint(&self) -> &str {
        self.step.input_fingerprint()
    }
    pub fn record(&self) -> Value {
        let mut record = json!({"schema_version":1,"sequence":self.sequence(),"transaction":format!("ETX-{}",self.step.input_fingerprint())});
        record["input"] = self.input().clone();
        record
    }
}
pub struct Session {
    configuration: RunConfiguration,
    binding: RunBinding,
    state: WorkingState,
    facts: Vec<Arc<AppliedEvent>>,
    minute_inputs: Option<Arc<MinuteInputs>>,
    identities: HashMap<String, usize>,
    broker_facts: BTreeMap<String, usize>,
    reconciling_venue_facts: BTreeSet<String>,
    spot_originals: spot_replay::Originals,
    spot_market: Option<Arc<crate::trading::spot_owner::SpotMarketCut>>,
    spot_market_count: usize,
    economic_through: Option<OnlyTimestamp>,
    acknowledged: usize,
    encoded_bytes: usize,
    execution_page_start: usize,
    preflight_peak: (usize, usize),
    healthy: bool,
}

fn charged_execution_bytes(
    used: usize,
    facts: usize,
    input: &TradingInput,
    next_open: bool,
) -> Result<usize, Error> {
    let next = used
        .checked_add(input.encoded_bytes)
        .ok_or_else(|| error("MEMORY_EXECUTION_OVERFLOW"))?;
    let count = facts
        .checked_add(1)
        .ok_or_else(|| error("MEMORY_EXECUTION_OVERFLOW"))?;
    if !next_open {
        if next > 128 << 20 {
            return Err(error("MEMORY_EXECUTION_BYTES_EXCEEDED"));
        }
        if count > 1_000_000 {
            return Err(error("MEMORY_EXECUTION_FACTS_EXCEEDED"));
        }
    }
    Ok(next)
}

/// Complete unpublished economic work. It does not establish market exhaustion
/// or child join; the Backtest and backend execution owners add those barriers.
/// ```compile_fail
/// let forged = onlyalpha_runtime::CompletedSession { facts: vec![] };
/// ```
pub struct CompletedSession {
    binding: RunBinding,
    state: CompletedWorkingState,
    facts: Vec<Arc<AppliedEvent>>,
    minute_inputs: Option<Arc<MinuteInputs>>,
}
impl CompletedSession {
    /// 分钟结果保留原经济事实页，移交时不再额外展开整窗执行输入。
    pub fn into_minute_parts(self) -> (Value, Value, Vec<Value>) {
        self.state.into_result_parts()
    }
    /// 仅读取结算过的资金费，不展开整份经济状态。
    pub fn funding(&self) -> &Value {
        self.state.funding()
    }
    /// 消费已完成会话，依次移交经济结果、账户检查点、权益点和按原顺序应用的输入。
    pub fn into_result_parts(self) -> (Value, Value, Vec<Value>, Vec<Value>) {
        let (result, checkpoint, points) = self.state.into_result_parts();
        let inputs = if let Some(pages) = self.minute_inputs {
            let count = self.facts.len();
            drop(self.facts);
            economic_page_rows(pages.complete.get().expect("completed inputs"), count)
                .expect("completed input pages")
                .map(|row| row.expect("completed input"))
                .collect()
        } else {
            self.facts
                .into_iter()
                .map(|event| match Arc::unwrap_or_clone(event).step {
                    AppliedStep::Original(step) => step.into_input(),
                    AppliedStep::Reference { .. } => {
                        unreachable!("paged session carries its inputs")
                    }
                })
                .collect()
        };
        (result, checkpoint, points, inputs)
    }
    pub fn binding(&self) -> &RunBinding {
        &self.binding
    }
    pub fn state(&self) -> &Value {
        self.state.state()
    }
    pub fn economic_result(&self) -> &Value {
        self.state.result()
    }
    pub fn account_checkpoint(&self) -> &Value {
        self.state.account_checkpoint()
    }
    pub fn equity_points(&self) -> &[Value] {
        self.state.equity_points()
    }
    pub fn facts(&self) -> &[Arc<AppliedEvent>] {
        &self.facts
    }
}
impl Session {
    pub fn new(configuration: &RunConfiguration, binding: &RunBinding) -> Result<Self, Error> {
        if binding.record()["configuration"] != configuration.fingerprint()
            || configuration
                .record()
                .get("minute_input_pin")
                .is_some_and(|pin| *pin != binding.record()["input_pin"])
        {
            return Err(error("MEMORY_BINDING_MISMATCH"));
        }
        let state = WorkingState::for_run(Arc::clone(&configuration.value), binding.fingerprint())?;
        Ok(Self::from_working(configuration, binding, state))
    }
    pub(crate) fn perpetual_source_cut(
        &self,
    ) -> Result<Arc<onlyalpha_execution::MarketSourceCut>, Error> {
        self.ready()?;
        self.state.perpetual_source_cut()
    }
    pub(crate) fn for_next_open(
        configuration: &RunConfiguration,
        binding: &RunBinding,
        frozen: &Value,
        input_pin: &str,
        policy: &Value,
    ) -> Result<Self, Error> {
        let state = WorkingState::for_next_open(
            configuration.record().clone(),
            binding.record(),
            frozen,
            input_pin,
            policy,
        )?;
        Ok(Self::from_working(configuration, binding, state))
    }
    fn from_working(
        configuration: &RunConfiguration,
        binding: &RunBinding,
        state: WorkingState,
    ) -> Self {
        Self {
            configuration: configuration.clone(),
            binding: binding.clone(),
            state,
            facts: Vec::new(),
            minute_inputs: (configuration.record()["schema_version"] == 3
                && configuration.record().get("minute_input_pin").is_some())
            .then(Arc::default),
            identities: HashMap::new(),
            broker_facts: BTreeMap::new(),
            reconciling_venue_facts: BTreeSet::new(),
            spot_originals: spot_replay::Originals::default(),
            spot_market: None,
            spot_market_count: 0,
            economic_through: None,
            acknowledged: 0,
            encoded_bytes: 0,
            execution_page_start: 0,
            preflight_peak: (0, 0),
            healthy: true,
        }
    }
    fn ready(&self) -> Result<(), Error> {
        if self.healthy {
            Ok(())
        } else {
            Err(error("MEMORY_SESSION_FAILED"))
        }
    }
    pub fn configuration(&self) -> &RunConfiguration {
        &self.configuration
    }
    pub fn binding(&self) -> &RunBinding {
        &self.binding
    }
    pub fn sequence(&self) -> u64 {
        self.state.sequence()
    }
    fn check_venue_reconciliation(&self, input: &TradingInput) -> Result<(), Error> {
        let record = input.record();
        if record["op"] == "ADMIT"
            && !self.reconciling_venue_facts.is_empty()
            && record["payload"]["request"]["execution_intent"]["position_effect"] != "CLOSE"
        {
            return Err(error("MEMORY_VENUE_RECONCILIATION_REQUIRED"));
        }
        Ok(())
    }
    pub fn apply(&mut self, input: &TradingInput) -> Result<Arc<AppliedEvent>, Error> {
        self.check_venue_reconciliation(input)?;
        if input.record()["op"] == "ADMIT"
            && let Some(policy) = self.binding.record().get("spot_limit_policy")
        {
            let at = input.record()["time"]
                .as_u64()
                .map(|time| OnlyTimestamp::from_unix_nanos(time.into()))
                .filter(|at| self.has_frozen_spot_valuation_at(at))
                .ok_or_else(|| error("MEMORY_SPOT_LIMIT_TIME"))?;
            crate::trading::backtest::SpotLimitPolicy::check_admission(
                policy,
                &input.record()["payload"]["request"],
                &at,
                self.spot_market
                    .as_ref()
                    .ok_or_else(|| error("MEMORY_SPOT_LIMIT_TIME"))?
                    .inputs
                    .records()[self.spot_market_count - 1]
                    .bar()
                    .close()
                    .value(),
            )?;
        }
        if input.record().get("broker_record").is_some() {
            return Err(error("MEMORY_ORIGINAL_VENUE_REQUIRED"));
        }
        let contract = &input.record()["payload"]["settlement_fill_contract"];
        if contract["kind"] == "BACKTEST_FILL_QUANTUM"
            && self.binding.record()["execution"] != contract["model_fingerprint"]
        {
            return Err(error("MEMORY_EXECUTION_MODEL_MISMATCH"));
        }
        let operation = if input.record()["op"] == "ADMIT" {
            "memory.admission"
        } else {
            "memory.apply"
        };
        onlyalpha_observability::measure_counted(
            "runtime",
            operation,
            onlyalpha_observability::Correlation::default(),
            1,
            0,
            || self.apply_inner(input, None),
        )
    }
    /// Apply a cash order fact read from the owning finite Broker journal.
    pub fn apply_cash_venue(
        &mut self,
        input: &TradingInput,
        observed: &onlyalpha_broker::ObservedFact,
    ) -> Result<Arc<AppliedEvent>, Error> {
        let fact = observed.fact();
        self.finite_scope(&fact.scope())
            .map_err(|e| Error(e.to_string()))?;
        let original = fact.record();
        let value = input.record();
        if matches!(
            self.configuration.record()["schema_version"].as_u64(),
            Some(3 | 4)
        ) || value.get("broker_record") != Some(&original)
            || value["payload"]["order"] != original["payload"]["order"]
            || value["time"] != original["ts_event"]
            || !matches!(
                (value["op"].as_str(), original["kind"].as_str()),
                (Some("ACCEPT"), Some("ACCEPTED"))
                    | (Some("FILL"), Some("TRADE"))
                    | (Some("TERMINAL"), Some("CANCELLED" | "REJECTED" | "EXPIRED"))
            )
        {
            return Err(error("MEMORY_ORIGINAL_VENUE_MISMATCH"));
        }
        if let Some(&index) = self.broker_facts.get(fact.identity()) {
            let prior = &self.facts[index];
            if prior.input() != value {
                return Err(error("MEMORY_INPUT_CONFLICT"));
            }
            return Ok(Arc::clone(prior));
        }
        let evidence = self.state.check_cash_observation(value, observed)?;
        let applied = self.apply_inner(input, Some(evidence))?;
        self.broker_facts
            .insert(fact.identity().into(), applied.sequence() as usize - 1);
        Ok(applied)
    }
    /// Apply an original cash-spot observation with the Broker's fills and fee evidence.
    /// An unclosed original remains in the Broker journal and may be submitted again
    /// after the remaining facts arrive.
    pub fn apply_spot_venue(
        &mut self,
        input: &TradingInput,
        broker: &onlyalpha_broker::MemoryBroker,
    ) -> Result<Arc<AppliedEvent>, Error> {
        self.ready()?;
        if self.configuration.record()["schema_version"] != 4 {
            return Err(error("MEMORY_SPOT_CONFIGURATION"));
        }
        self.spot_originals.check_source(broker)?;
        let value = input.record();
        let raw = &value["broker_record"];
        let fact = onlyalpha_broker::Fact::decode(raw).map_err(|e| Error(e.to_string()))?;
        self.finite_scope(&fact.scope())
            .map_err(|e| Error(e.to_string()))?;
        let original = broker.original();
        let observed = match original.observed(fact.identity()) {
            Err(err) if err.to_string() == "BROKER_FACT_CONFLICT" => {
                self.spot_originals
                    .reserve(input.encoded_bytes, self.spot_market_count)?;
                self.reconciling_venue_facts.insert(fact.identity().into());
                self.spot_originals
                    .record(broker, self.sequence(), input, false);
                return Err(error("EXECUTION_SPOT_RECONCILING"));
            }
            result => result.map_err(|err| Error(err.to_string()))?,
        };
        let reported = observed.fact().record();
        if &reported != raw
            || value["payload"]["order"] != reported["payload"]["order"]
            || value["time"]
                .as_u64()
                .zip(reported["ts_init"].as_u64())
                .is_none_or(|(now, visible)| now < visible)
            || !matches!(
                (value["op"].as_str(), reported["kind"].as_str()),
                (Some("ACCEPT"), Some("ACCEPTED"))
                    | (Some("FILL"), Some("TRADE"))
                    | (
                        Some("TERMINAL"),
                        Some("FILLED" | "CANCELLED" | "REJECTED" | "EXPIRED")
                    )
            )
        {
            return Err(error("MEMORY_ORIGINAL_VENUE_MISMATCH"));
        }
        if let Some(&index) = self.broker_facts.get(fact.identity()) {
            let prior = &self.facts[index];
            if prior.input() != value {
                return Err(error("MEMORY_INPUT_CONFLICT"));
            }
            return Ok(Arc::clone(prior));
        }
        self.spot_originals
            .reserve(input.encoded_bytes, self.spot_market_count)?;
        let before = self.sequence();
        let evidence = match self
            .state
            .check_spot_observation(value, &observed, original)
        {
            Ok(evidence) => evidence,
            Err(e) if e.0 == "EXECUTION_SPOT_RECONCILING" => {
                self.reconciling_venue_facts.insert(fact.identity().into());
                self.spot_originals.record(broker, before, input, false);
                return Err(e);
            }
            Err(e) => return Err(e),
        };
        let applied = match self.apply_inner(input, Some(evidence)) {
            Err(e) if e.0 == "EXECUTION_SPOT_RECONCILING" => {
                self.reconciling_venue_facts.insert(fact.identity().into());
                self.spot_originals.record(broker, before, input, false);
                return Err(e);
            }
            result => result?,
        };
        self.broker_facts
            .insert(fact.identity().into(), applied.sequence() as usize - 1);
        self.reconciling_venue_facts.remove(fact.identity());
        self.spot_originals.record(broker, before, input, true);
        Ok(applied)
    }
    /// Observed Broker identities whose economic effect is still unresolved.
    pub fn reconciling_venue_facts(&self) -> impl Iterator<Item = &str> {
        self.reconciling_venue_facts.iter().map(String::as_str)
    }

    /// Resolve a supplemental observation once the Broker has confirmed the
    /// original fill's economic receipt. This only changes reconciliation.
    pub(crate) fn observe_spot_fee(
        &mut self,
        fact: &onlyalpha_broker::Fact,
        broker: &onlyalpha_broker::MemoryBroker,
    ) -> Result<(), Error> {
        use onlyalpha_broker::FiniteRuntimeReader;
        self.ready()?;
        self.finite_scope(&fact.scope())
            .map_err(|err| Error(err.to_string()))?;
        self.spot_originals.check_source(broker)?;
        let raw = fact.record();
        if self.configuration.record()["schema_version"] != 4 || raw["kind"] != "SPOT_FEE" {
            return Err(error("MEMORY_SPOT_OBSERVATION_KIND"));
        }
        let original = broker.original();
        if !broker.pending().iter().any(|entry| entry == fact)
            && !original
                .has_observed(fact)
                .map_err(|err| Error(err.to_string()))?
        {
            return Err(error("MEMORY_ORIGINAL_VENUE_MISMATCH"));
        }
        let resolved = self.simulation_receipt(fact).is_ok_and(|receipt| {
            receipt
                .is_some_and(|receipt| original.check_spot_fee_application(fact, &receipt).is_ok())
        });
        let was_pending = self.reconciling_venue_facts.contains(fact.identity());
        if was_pending == resolved {
            self.spot_originals
                .reserve(onlyalpha_json::compact_len(&raw), self.spot_market_count)?;
            self.spot_originals.record_fee(broker, self.sequence(), raw);
            if resolved {
                self.reconciling_venue_facts.remove(fact.identity());
            } else {
                self.reconciling_venue_facts.insert(fact.identity().into());
            }
        }
        if resolved {
            Ok(())
        } else {
            Err(error("EXECUTION_SPOT_RECONCILING"))
        }
    }
    pub fn apply_original(
        &mut self,
        input: &TradingInput,
        cut: &onlyalpha_execution::MarketSourceCut,
        broker: &onlyalpha_broker::MemoryBroker,
        source: Option<&onlyalpha_broker::source::SourceHistory>,
    ) -> Result<Arc<AppliedEvent>, Error> {
        self.ready()?;
        if self.configuration.record()["schema_version"] == 5 {
            return Err(error("EXECUTION_MEMORY_ORIGINAL_BINDING"));
        }
        self.check_venue_reconciliation(input)?;
        let identity = input.record()["payload"]["broker"]["id"].as_str();
        if let Some(&index) = identity.and_then(|id| self.broker_facts.get(id)) {
            let prior = &self.facts[index];
            if prior.input() != input.record() {
                return Err(error("MEMORY_INPUT_CONFLICT"));
            }
            return Ok(Arc::clone(prior));
        }
        self.healthy = false;
        let verified = self
            .state
            .check_shared_original_input(&input.value, cut, broker, source);
        if matches!(
            input.record()["op"].as_str(),
            Some("MARK" | "INDEX" | "FUNDING")
        ) {
            // Evidence lookup does not mutate the economic owners. A missing
            // watermark or mismatched source must leave the safety path open.
            self.healthy = true;
        }
        let evidence = match verified {
            Err(e)
                if identity.is_some()
                    && matches!(
                        e.0.as_str(),
                        "BROKER_TERMINAL_PREFIX_UNPROVEN"
                            | "BROKER_TERMINAL_PREFIX_MISMATCH"
                            | "EXECUTION_PERPETUAL_FILL_EXCEEDS_ORDER"
                            | "EXECUTION_PERPETUAL_RECONCILING"
                            | "BROKER_FACT_CONFLICT"
                    ) =>
            {
                self.healthy = true;
                self.reconciling_venue_facts
                    .insert(identity.expect("present Broker identity").into());
                return Err(e);
            }
            result => result?,
        };
        self.healthy = true;
        let event = match self.apply_inner(input, Some(evidence)) {
            Err(e) if e.0 == "EXECUTION_PERPETUAL_RECONCILING" && identity.is_some() => {
                self.reconciling_venue_facts
                    .insert(identity.expect("present Broker identity").into());
                return Err(e);
            }
            result => result?,
        };
        if let Some(identity) = identity {
            self.broker_facts
                .insert(identity.into(), event.sequence() as usize - 1);
            self.reconciling_venue_facts.remove(identity);
        }
        Ok(event)
    }
    fn apply_inner(
        &mut self,
        input: &TradingInput,
        evidence: Option<onlyalpha_execution::OriginalEvidence>,
    ) -> Result<Arc<AppliedEvent>, Error> {
        self.ready()?;
        if evidence.is_none()
            && let Err(error) = self.state.check_plain_input(input.record())
        {
            if self.configuration.record()["schema_version"] != 5 {
                self.healthy = false;
            }
            return Err(error);
        }
        self.healthy = false;
        let id = input.record()["input_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| error("MEMORY_INPUT_INVALID"))?;
        if let Some(&index) = self.identities.get(id) {
            let original = &self.facts[index];
            if original.input() != input.record() {
                return Err(error("MEMORY_INPUT_CONFLICT"));
            }
            self.healthy = true;
            return Ok(Arc::clone(original));
        }
        // 交易会话贯穿整个冻结区间。只切换计量窗口，累计字节仍用于预检与复核。
        let cfg = self.configuration.record();
        let segmented = cfg.get("minute_input_pin").is_some();
        let count = if segmented {
            self.facts.len() % 1440
        } else {
            self.facts.len()
        };
        let base = if segmented && count == 0 {
            self.encoded_bytes
        } else {
            self.execution_page_start
        };
        let overflow = || error("MEMORY_EXECUTION_OVERFLOW");
        let page = charged_execution_bytes(
            self.encoded_bytes.checked_sub(base).ok_or_else(overflow)?,
            count,
            input,
            cfg["schema_version"] == 5,
        )?;
        let next = base.checked_add(page).ok_or_else(overflow)?;
        // 当前输入可能随后被业务拒绝，预检峰值不能由留存历史倒推。
        self.preflight_peak.0 = self.preflight_peak.0.max(self.facts.len() + 1);
        self.preflight_peak.1 = self.preflight_peak.1.max(next);
        self.facts
            .try_reserve(1)
            .map_err(|_| error("MEMORY_EXECUTION_ALLOCATION"))?;
        let time = OnlyTimestamp::from_record(
            &json!({"schema_version":1,"unix_nanos":input.record()["time"]}),
        )
        .map_err(|e| Error(e.to_string()))?;
        let applied = if let Some(evidence) = evidence {
            self.state.apply_verified_shared(&input.value, evidence)
        } else {
            self.state.apply(input.record())
        };
        let step = match applied {
            Ok(step) => step,
            Err(e)
                if matches!(
                    e.0.as_str(),
                    "EXECUTION_SPOT_RECONCILING" | "EXECUTION_PERPETUAL_RECONCILING"
                ) || (input.record()["op"] == "ADMIT" && e.is_admission_rejection()) =>
            {
                self.healthy = true;
                return Err(e);
            }
            Err(e) => return Err(e),
        };
        // 下一步已成功，上一页无需再作为热输入常驻。业务拒绝和重复输入不推进页号。
        let count = self.facts.len();
        if let Some(pages) = &self.minute_inputs
            && count != 0
            && count.is_multiple_of(ECONOMIC_PAGE_ROWS)
        {
            pages.append(&mut self.facts[count - ECONOMIC_PAGE_ROWS..])?;
        }
        let event = Arc::new(AppliedEvent {
            step: AppliedStep::Original(step),
        });
        self.identities.insert(id.into(), self.facts.len());
        if let Some(fact) = input.record()["payload"]["broker"]["id"].as_str() {
            self.broker_facts
                .entry(fact.into())
                .or_insert(self.facts.len());
        }
        self.facts.push(Arc::clone(&event));
        if self
            .economic_through
            .as_ref()
            .is_none_or(|current| current < &time)
        {
            self.economic_through = Some(time);
        }
        self.execution_page_start = base;
        self.encoded_bytes = next;
        self.healthy = true;
        Ok(event)
    }
    pub fn state(&self) -> Result<Value, Error> {
        self.ready()?;
        self.state.state()
    }
    pub fn account_snapshot(&self) -> Result<Value, Error> {
        self.ready()?;
        self.state.account_snapshot()
    }
    pub fn position_order_view(&self) -> Result<Value, Error> {
        self.position_order_book().cloned()
    }
    pub(crate) fn position_order_book(&self) -> Result<&Value, Error> {
        self.ready()?;
        self.state.position_order_book()
    }
    pub(crate) fn current_exposure_book(&self) -> Result<&Value, Error> {
        self.ready()?;
        self.state.current_exposure_book()
    }
    pub(crate) fn position_checkpoint_fingerprint(&self) -> Result<String, Error> {
        self.ready()?;
        self.state.position_checkpoint_fingerprint()
    }
    fn portfolio_context(
        &self,
        at: &onlyalpha_domain::time::OnlyTimestamp,
    ) -> Result<(&str, &Value), Error> {
        if self.economic_through.as_ref().is_some_and(|last| last > at) {
            return Err(error("TRADING_PORTFOLIO_BOOK_FUTURE_FACT"));
        }

        let profiles = self.configuration.record()["profiles"]
            .as_object()
            .filter(|profiles| profiles.len() == 1)
            .ok_or_else(|| error("TRADING_PORTFOLIO_CONFIG"))?;
        let (cluster, _) = profiles.iter().next().expect("one profile");
        let book = self.position_order_book()?;
        Ok((cluster, book))
    }

    // 策略刚读取了同一时点的账户。空委托集无需再次构造账户和组合。
    pub(crate) fn no_active_orders_at(
        &self,
        at: &onlyalpha_domain::time::OnlyTimestamp,
    ) -> Result<bool, Error> {
        let (_, book) = self.portfolio_context(at)?;
        Ok(book["active_order_ids"]
            .as_array()
            .is_some_and(Vec::is_empty))
    }
    /// Read current portfolio positions and all unfinished orders from the economic owners.
    /// `eligible` comes from the caller's reference-data cut for the same event time.
    pub fn portfolio_book(
        &self,
        at: &onlyalpha_domain::time::OnlyTimestamp,
        eligible: Vec<onlyalpha_domain::identifiers::OnlyInstrumentId>,
    ) -> Result<crate::trading::portfolio::PortfolioBook, Error> {
        use onlyalpha_domain::execution::OnlyOrderSnapshot;
        use onlyalpha_strategy::callback::{OpenOrder, OpenOrderStatus};

        let (cluster, book) = self.portfolio_context(at)?;
        let account =
            crate::trading::finite_owner::account_at(cluster, at, &self.account_snapshot()?, book)?;
        let orders = book["active_order_ids"]
            .as_array()
            .ok_or_else(|| error("TRADING_PORTFOLIO_OPEN_ORDER"))?
            .iter()
            .map(|id| {
                let id = id
                    .as_str()
                    .ok_or_else(|| error("TRADING_PORTFOLIO_OPEN_ORDER"))?;
                let order = OnlyOrderSnapshot::from_record(&self.order(cluster, id)?)
                    .map_err(|e| Error(e.to_string()))?;
                let unknown = matches!(
                    self.state.order_submission(cluster, id)?.as_str(),
                    "UNKNOWN" | "RECONCILING"
                );
                Ok(OpenOrder {
                    request_id: order.request_id().clone(),
                    instrument: order.instrument_id().clone(),
                    side: *order.side(),
                    reduces_exposure: order
                        .execution_intent()
                        .as_ref()
                        .ok_or_else(|| error("TRADING_PORTFOLIO_OPEN_ORDER"))?
                        .reduces_exposure(),
                    status: if unknown {
                        OpenOrderStatus::Unknown
                    } else {
                        OpenOrderStatus::Known(*order.status())
                    },
                    filled_quantity: order.filled_quantity().value().clone(),
                    remaining_quantity: (!unknown)
                        .then(|| order.remaining_quantity().as_ref())
                        .flatten()
                        .map(|quantity| quantity.value().clone()),
                })
            })
            .collect::<Result<Vec<_>, Error>>()?;
        crate::trading::portfolio::PortfolioBook::new(account, orders, eligible)
    }
    pub(crate) fn strategy_cancel_request(
        &self,
        open: &onlyalpha_strategy::callback::OpenOrder,
        reason: &str,
        at: &OnlyTimestamp,
    ) -> Result<onlyalpha_domain::execution::OnlyCancelOrderRequest, Error> {
        use onlyalpha_domain::{
            enums::OnlyOrderStatus,
            execution::{OnlyCancelOrderRequest, OnlyOrderSnapshot},
        };
        let (cluster, book) = self.portfolio_context(at)?;
        let Some([id]) = book["active_order_ids"].as_array().map(Vec::as_slice) else {
            return Err(error("TRADING_CANCEL_OPEN_ORDER"));
        };
        let id = id
            .as_str()
            .ok_or_else(|| error("TRADING_CANCEL_OPEN_ORDER"))?;
        let order = OnlyOrderSnapshot::from_record(&self.order(cluster, id)?)
            .map_err(|e| Error(e.to_string()))?;
        if order.request_id() != &open.request_id
            || order.instrument_id() != &open.instrument
            || !matches!(
                order.status(),
                OnlyOrderStatus::Accepted | OnlyOrderStatus::PartiallyFilled
            )
            || matches!(
                self.state.order_submission(cluster, id)?.as_str(),
                "UNKNOWN" | "RECONCILING"
            )
        {
            return Err(error("TRADING_CANCEL_OPEN_ORDER"));
        }
        let digest = fingerprint(&json!([
            open.request_id.value(),
            reason,
            at.unix_nanos().to_string()
        ]));
        OnlyCancelOrderRequest::from_record(&json!({
            "schema_version":1,"order_id":order.order_id().to_record(),
            "request_id":{"schema_version":1,"value":format!("CANCEL-{digest}")},
            "reason":reason,"metadata":{}
        }))
        .map_err(|e| Error(e.to_string()))
    }

    pub fn order(&self, cluster: &str, order: &str) -> Result<Value, Error> {
        self.ready()?;
        self.state.order(cluster, order)
    }
    pub fn fee_order_preview(
        &self,
        cluster: &str,
        request: &Value,
        at: u64,
    ) -> Result<Value, Error> {
        self.ready()?;
        self.state.fee_order_preview(cluster, request, at)
    }
    pub fn retained_facts(&self) -> &[Arc<AppliedEvent>] {
        &self.facts
    }
    /// 已通过容量预检的候选前缀，分别取事实数和输入字节峰值。
    pub fn execution_preflight_peak(&self) -> (usize, usize) {
        self.preflight_peak
    }
    /// 在当前已提交的前缀上按原序查看 Order 命令，排除预览和回滚的候选。
    pub fn recorded_order_commands(&self) -> Result<impl Iterator<Item = &Value>, Error> {
        self.ready()?;
        self.state
            .recorded_order_commands()
            .map_err(|e| Error(e.to_string()))
    }
    pub fn pending_events(&self) -> Result<&[Arc<AppliedEvent>], Error> {
        self.ready()?;
        Ok(&self.facts[self.acknowledged..])
    }
    pub fn acknowledge(&mut self, sequence: u64) -> Result<(), Error> {
        self.ready()?;
        let sequence = usize::try_from(sequence).map_err(|_| error("MEMORY_EVENT_SEQUENCE"))?;
        if sequence == 0 || sequence > self.facts.len() || sequence > self.acknowledged + 1 {
            return Err(error("MEMORY_EVENT_SEQUENCE"));
        }
        self.acknowledged = self.acknowledged.max(sequence);
        Ok(())
    }
    pub fn finish(self) -> Result<CompletedSession, Error> {
        self.finish_with_broker_source(None, None, None)
    }

    fn requires_spot_venue_completion(&self) -> bool {
        self.spot_market.is_some()
            || (self.configuration.record()["schema_version"] == 4
                && self.binding.record()["execution"].is_string())
    }

    pub(crate) fn finish_with_broker_source(
        self,
        broker_head: Option<&str>,
        initial_at: Option<i64>,
        terminal_at: Option<i64>,
    ) -> Result<CompletedSession, Error> {
        if self.requires_spot_venue_completion() {
            return Err(error("MEMORY_SPOT_VENUE_COMPLETION_REQUIRED"));
        }
        let final_ns = terminal_at
            .or_else(|| {
                self.facts
                    .last()
                    .map_or(Some(0), |f| f.input()["time"].as_i64())
            })
            .ok_or_else(|| error("RESULT_INPUT_TIME"))?;
        self.finish_between_with_broker_source(initial_at.unwrap_or(0), final_ns, broker_head)
    }
    pub fn finish_between(self, initial_ns: i64, final_ns: i64) -> Result<CompletedSession, Error> {
        if self.requires_spot_venue_completion() {
            return Err(error("MEMORY_SPOT_VENUE_COMPLETION_REQUIRED"));
        }
        self.finish_between_with_broker_source(initial_ns, final_ns, None)
    }
    fn finish_between_with_broker_source(
        self,
        initial_ns: i64,
        final_ns: i64,
        broker_head: Option<&str>,
    ) -> Result<CompletedSession, Error> {
        let minute_inputs = self.minute_inputs.clone();
        let (state, binding, mut facts) = self.into_completion(initial_ns, final_ns)?;
        let state = if let Some(pages) = &minute_inputs {
            let start = facts.len().saturating_sub(1) / ECONOMIC_PAGE_ROWS * ECONOMIC_PAGE_ROWS;
            pages.append(&mut facts[start..])?;
            state.finish_with_input_pages(
                pages.finish()?,
                binding.record(),
                initial_ns,
                final_ns,
                broker_head,
            )?
        } else {
            let inputs = facts.iter().map(|f| f.input()).collect::<Vec<_>>();
            state.finish_with_input_refs(
                &inputs,
                binding.record(),
                initial_ns,
                final_ns,
                broker_head,
            )?
        };
        Ok(CompletedSession {
            binding,
            state,
            facts,
            minute_inputs,
        })
    }

    fn into_completion(
        self,
        initial_ns: i64,
        final_ns: i64,
    ) -> Result<(WorkingState, RunBinding, Vec<Arc<AppliedEvent>>), Error> {
        self.ready()?;
        if let Some(cut) = &self.spot_market
            && (cut.performance_window()? != (initial_ns, final_ns)
                || self.spot_market_count != cut.inputs.records().len())
        {
            return Err(error("MEMORY_SPOT_MARKET_CUT_INCOMPLETE"));
        }
        if !self.reconciling_venue_facts.is_empty() {
            return Err(error("MEMORY_VENUE_RECONCILIATION_REQUIRED"));
        }
        if self.acknowledged != self.facts.len() {
            return Err(error("MEMORY_EVENTS_NOT_DRAINED"));
        }
        // 仅移交收尾所需的所有者和应用事实，先释放索引和场所材料。
        Ok((self.state, self.binding, self.facts))
    }
}

fn broker_error(_: impl std::fmt::Display) -> onlyalpha_broker::Error {
    onlyalpha_broker::Error::new("FINITE_ORIGINAL_EVIDENCE_UNAVAILABLE")
}
impl Session {
    fn finite_scope(&self, scope: &onlyalpha_broker::Scope) -> Result<(), onlyalpha_broker::Error> {
        self.ready().map_err(broker_error)?;
        let cfg = self.configuration.record();
        let raw = scope.record();
        if cfg["runtime_kind"] != "BACKTEST"
            || [
                "engine",
                "runtime",
                "account",
                "gateway",
                "generation",
                "runtime_kind",
            ]
            .iter()
            .any(|k| raw[*k] != cfg[*k])
        {
            return Err(broker_error("scope"));
        }
        Ok(())
    }
    fn finite_order(
        &self,
        command: &onlyalpha_broker::BrokerCommand,
    ) -> Result<(Arc<onlyalpha_execution::MemoryAdmission>, Value), onlyalpha_broker::Error> {
        self.finite_scope(command.scope())?;
        let admission = self
            .state
            .admission(command.order())
            .map_err(broker_error)?;
        let input = admission.input();
        let cluster = input["cluster"]
            .as_str()
            .ok_or_else(|| broker_error("cluster"))?;
        let order = self
            .state
            .order(cluster, command.order())
            .map_err(broker_error)?;
        if order["client_order_id"]["value"] != command.client()
            || (command.operation() == onlyalpha_broker::Operation::Submit
                && input["payload"]["request"] != command.record()["request"])
        {
            return Err(broker_error("order"));
        }
        if let Some(request) = command.cancel_request() {
            let (original, _) =
                self.finite_cancel(command.scope(), request.request_id().value())?;
            if original != *command {
                return Err(broker_error("cancel"));
            }
        }
        Ok((admission, order))
    }

    /// 从已应用的撤单请求生成有限场所使用的规范命令。
    pub fn cash_cancel_command(
        &self,
        scope: &Scope,
        request_id: &onlyalpha_domain::identifiers::OnlyOrderRequestId,
    ) -> Result<onlyalpha_broker::BrokerCommand, onlyalpha_broker::Error> {
        self.finite_cancel(scope, request_id.value())
            .map(|(command, _)| command)
    }

    fn finite_cancel(
        &self,
        scope: &Scope,
        request: &str,
    ) -> Result<(onlyalpha_broker::BrokerCommand, &AppliedEvent), onlyalpha_broker::Error> {
        self.finite_scope(scope)?;
        self.ready().map_err(broker_error)?;
        let event = self
            .facts
            .iter()
            .rev()
            .find(|entry| entry.is_cancel(request))
            .ok_or_else(|| broker_error("cancel"))?;
        let input = event.input();
        let cluster = input["cluster"]
            .as_str()
            .ok_or_else(|| broker_error("cluster"))?;
        let order = input["payload"]["order"]
            .as_str()
            .ok_or_else(|| broker_error("order"))?;
        let snapshot = self.state.order(cluster, order).map_err(broker_error)?;
        let id = fingerprint(input);
        let command = onlyalpha_broker::BrokerCommand::decode(&json!({
            "schema_version":1,"operation":"CANCEL","scope":scope.record(),
            "command_id":format!("CANCEL-{id}"),"order":order,"client":snapshot["client_order_id"]["value"],
            "request":{"schema_version":1,"request_id":{"schema_version":1,"value":request},
                "order_id":snapshot["order_id"],"reason":input["payload"]["reason"],"metadata":{}},
        }))?;
        Ok((command, event))
    }
}
impl onlyalpha_broker::FiniteRuntimeReader for Session {
    fn simulation_replay_intent(
        &self,
        command: &onlyalpha_broker::BrokerCommand,
    ) -> Result<onlyalpha_broker::SimulationIntent, onlyalpha_broker::Error> {
        let (admission, _) = self.finite_order(command)?;
        if let Some(request) = command.cancel_request() {
            let (_, event) = self.finite_cancel(command.scope(), request.request_id().value())?;
            return onlyalpha_broker::SimulationIntent::new(
                command.clone(),
                format!("ETX-{}", fingerprint(event.input())),
                event.step.payload_fingerprint()?.into(),
                &event.input()["time"],
            );
        }
        onlyalpha_broker::SimulationIntent::new(
            command.clone(),
            admission.transaction().into(),
            admission.payload_fingerprint().into(),
            &admission.input()["time"],
        )
    }

    fn simulation_intent(
        &self,
        command: &onlyalpha_broker::BrokerCommand,
    ) -> Result<onlyalpha_broker::SimulationIntent, onlyalpha_broker::Error> {
        let (admission, order) = self.finite_order(command)?;
        if command.cancel_request().is_some() {
            if order["status"] != "PENDING_CANCEL" {
                return Err(broker_error("cancel"));
            }
            return self.simulation_replay_intent(command);
        }
        let cluster = admission.input()["cluster"]
            .as_str()
            .ok_or_else(|| broker_error("cluster"))?;
        if command.operation() != onlyalpha_broker::Operation::Submit
            || order["status"] != "SUBMITTED"
            || self
                .state
                .order_submission(cluster, command.order())
                .map_err(broker_error)?
                != "DISPATCHING"
        {
            return Err(broker_error("submission"));
        }
        onlyalpha_broker::SimulationIntent::new(
            command.clone(),
            admission.transaction().into(),
            admission.payload_fingerprint().into(),
            &admission.input()["time"],
        )
    }
    fn simulation_receipt(
        &self,
        fact: &onlyalpha_broker::Fact,
    ) -> Result<Option<onlyalpha_broker::ApplicationReceipt>, onlyalpha_broker::Error> {
        self.finite_scope(&fact.scope())?;
        let record = fact.record();
        let fee_identity = (record["kind"] == "SPOT_FEE")
            .then(|| record["payload"]["fill_identity"].as_str())
            .flatten();
        if fee_identity.is_some() && record["quality"] != json!([]) {
            return Err(broker_error("spot fee observation quality"));
        }
        let identity = fee_identity.unwrap_or_else(|| fact.identity());
        let Some(index) = self.broker_facts.get(identity) else {
            return Ok(None);
        };
        let event = &self.facts[*index];
        let input = event.input();
        let matches = if fee_identity.is_some() {
            let fill = &input["broker_record"];
            let proof = &record["payload"];
            fill["kind"] == "TRADE"
                && fill["payload"]["order"] == proof["order"]
                && fill["payload"]["fill"]["venue_order_id"]["value"] == proof["venue"]
                && self
                    .state
                    .applied_spot_fees(identity)
                    .map_err(broker_error)?
                    == Some(&proof["spot_fees"])
        } else if let Some(original) = input.get("broker_record") {
            original == &record
        } else {
            let original = &input["payload"]["broker"];
            original["record"] == record && original["fingerprint"] == fact.fingerprint()
        };
        if !matches {
            return Err(broker_error("original"));
        }
        onlyalpha_broker::ApplicationReceipt::new(
            fact,
            format!("ETX-{}", fingerprint(event.input())),
            event.step.payload_fingerprint()?.into(),
            onlyalpha_broker::ApplicationStatus::Applied,
        )
        .map(Some)
    }
    fn simulation_order(
        &self,
        command: &onlyalpha_broker::BrokerCommand,
    ) -> Result<Option<onlyalpha_broker::OrderView>, onlyalpha_broker::Error> {
        let (admission, order) = self.finite_order(command)?;
        if order["venue_order_id"].is_null() {
            return Ok(None);
        }
        onlyalpha_broker::OrderView::decode(&json!({"scope":command.scope().record(),"order":order["order_id"]["value"],"client":order["client_order_id"]["value"],"venue":order["venue_order_id"]["value"],"request":admission.input()["payload"]["request"],"filled":order["filled_quantity"]["value"],"status":order["status"]})).map(Some)
    }
}

#[cfg(test)]
mod execution_budget_tests {
    use super::*;
    use crate::{support, trading::backtest::PlaybackLimit};

    #[test]
    fn sealed_minute_references_materialize_only_requested_inputs() {
        // 仅验证原件页和只读观察的映射，不将模拟引用作为已执行的交易证据。
        let pages = Arc::new(MinuteInputs::default());
        let input = |index: usize| {
            json!({
                "input_id":format!("perpetual-{}", index+1),
                "op":if index.is_multiple_of(2) {"MARK"} else {"INDEX"},
                "time":index,
            })
        };
        let event = |index: usize| AppliedEvent {
            step: AppliedStep::Reference {
                sequence: index as u64 + 1,
                identity: input(index)["input_id"].as_str().unwrap().into(),
                fingerprint: fingerprint(&input(index)).into(),
                pages: Arc::clone(&pages),
                input: OnceLock::new(),
            },
        };
        let mut building = pages.building.write().unwrap();
        for row in 0..=ECONOMIC_PAGE_ROWS {
            building.push(input(row));
        }
        drop(building);
        let first = event(0);
        let last = event(ECONOMIC_PAGE_ROWS);
        assert_eq!(first.input_id(), Some("perpetual-1"));
        assert!(!first.is_cancel("missing"));
        assert!(matches!(&first.step, AppliedStep::Reference {input, ..} if input.get().is_none()));
        assert_eq!(first.input(), &input(0));
        assert!(matches!(&last.step, AppliedStep::Reference {input, ..} if input.get().is_none()));
        let body = pages.finish().unwrap();
        assert_eq!(body["pages"].as_array().unwrap().len(), 2);
        assert_eq!(last.record()["input"], input(ECONOMIC_PAGE_ROWS));
        assert_eq!(
            event(ECONOMIC_PAGE_ROWS - 1).input(),
            &input(ECONOMIC_PAGE_ROWS - 1)
        );
        assert_eq!(first.input(), &input(0));
    }

    #[test]
    fn frozen_configuration_moves_only_when_the_last_reader_releases_it() {
        let config = RunConfiguration::from_record(support::config()).unwrap();
        let original = config.record()["generation"].as_str().unwrap().as_ptr();
        let mut copy = config.clone().into_record();
        assert_eq!(&copy, config.record());
        copy["generation"] = Value::Null;
        assert_eq!(config.fingerprint(), fingerprint(config.record()));
        let record = config.into_record();
        assert_eq!(record["generation"].as_str().unwrap().as_ptr(), original);
    }

    #[test]
    fn next_open_counts_history_without_changing_other_execution_limits() {
        const INPUT_BYTES: usize = 65_536;
        let input = TradingInput::from_record(support::stage(2, 1, "UNKNOWN")).unwrap();
        let size = serde_json::to_vec(input.record()).unwrap().len();
        let bytes = 128 << 20;
        let facts = 1_000_000;
        // 只测 TradingInput 封装和去重后的计量，不把重复的受控记录当成已入账的经济事实。
        let sized = |length: usize| {
            let mut record = input.record().clone();
            record["source_ref"] = json!("");
            let overhead = serde_json::to_vec(&record).unwrap().len();
            record["source_ref"] = Value::String("x".repeat(length - overhead));
            assert_eq!(serde_json::to_vec(&record).unwrap().len(), length);
            TradingInput::from_record(record)
        };
        sized(INPUT_BYTES).unwrap();
        sized(INPUT_BYTES - 1).unwrap();
        let error = sized(INPUT_BYTES + 1).unwrap_err();
        assert_eq!(error.0, "MEMORY_INPUT_INVALID");
        assert_eq!(PlaybackLimit::from_execution(&error), None);

        for total in [bytes - 1, bytes, bytes + 1] {
            for count in [facts - 1, facts, facts + 1] {
                assert_eq!(
                    charged_execution_bytes(total - size, count, &input, true).unwrap(),
                    total
                );
                let other = charged_execution_bytes(total - size, count, &input, false);
                assert_eq!(other.is_ok(), total <= bytes && count < facts);
            }
        }
        for (used, count) in [(usize::MAX - size + 1, 0), (0, usize::MAX)] {
            let overflow = charged_execution_bytes(used, count, &input, true).unwrap_err();
            assert_eq!(overflow.0, "MEMORY_EXECUTION_OVERFLOW");
            assert_eq!(PlaybackLimit::from_execution(&overflow), None);
            assert!(!overflow.is_admission_rejection());
        }
    }

    #[test]
    fn redelivery_is_free_and_byte_refusal_preserves_the_applied_prefix() {
        let config = RunConfiguration::from_record(support::config()).unwrap();
        let binding = RunBinding::for_callback(
            &config,
            &"b".repeat(64),
            &"c".repeat(64),
            &"d".repeat(64),
            &"e".repeat(64),
            &"f".repeat(64),
        )
        .unwrap();
        let mut session = Session::new(&config, &binding).unwrap();
        let first = TradingInput::from_record(support::open(1, "BUY")).unwrap();
        let second = TradingInput::from_record(support::stage(2, 1, "UNKNOWN")).unwrap();
        let applied = session.apply(&first).unwrap();
        session.acknowledge(applied.sequence()).unwrap();
        let before = session.state().unwrap();
        let first_size = serde_json::to_vec(first.record()).unwrap().len();
        let second_size = serde_json::to_vec(second.record()).unwrap().len();
        assert_eq!(session.encoded_bytes, first_size);
        // 只给拒绝路径设置剩余容量，第二条差一字节。重交首条必须直接找回已确认的原件。
        let used = (128 << 20) - second_size + 1;
        session.encoded_bytes = used;
        assert!(Arc::ptr_eq(&session.apply(&first).unwrap(), &applied));
        assert!(session.pending_events().unwrap().is_empty());
        assert_eq!(session.encoded_bytes, used);
        let error = session.apply(&second).unwrap_err();
        assert_eq!(error.0, "MEMORY_EXECUTION_BYTES_EXCEEDED");
        assert!(!error.is_admission_rejection());
        assert_eq!(session.encoded_bytes, used);
        assert_eq!(session.sequence(), 1);
        assert_eq!(session.acknowledged, 1);
        assert_eq!(session.identities.len(), 1);
        assert_eq!(session.retained_facts().len(), 1);
        assert!(Arc::ptr_eq(&session.retained_facts()[0], &applied));
        assert_eq!(session.state.state().unwrap(), before);
        assert!(matches!(session.finish(), Err(error) if error.0 == "MEMORY_SESSION_FAILED"));
    }
}
