//! Exclusive, unpublished economic work. It has no Store or dispatch receipt.
use crate::{Components, Error, model::*};
use onlyalpha_domain::execution_history::{
    ECONOMIC_PAGE_ROWS, page_reference, record_array_digest,
};
use onlyalpha_domain::{base::OnlyDomainModel, numeric::OnlyDecimal, time::OnlyTimestamp};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    sync::{Arc, OnceLock},
};

/// 分钟因果原件 V2 的规范页宽。与执行切段位置无关。
pub const MINUTE_EVIDENCE_PAGE_ROWS: usize = 128;

/// 行号从冻结窗口首行起算，按独立解出的规范行情核对摘要。
pub fn minute_bar_reference(row: usize, bar: &onlyalpha_domain::market::OnlyBar) -> Value {
    json!({"schema_version":2,"page":row/MINUTE_EVIDENCE_PAGE_ROWS,"row":row,
        "bar_sha256":onlyalpha_domain::execution_history::record_digest(&bar.to_record())})
}

const PERPETUAL_RECONCILING: &str = "EXECUTION_PERPETUAL_RECONCILING";
const MINUTE_HISTORY: [&str; 4] = ["inputs", "sources", "transactions", "valuation_sources"];
const MINUTE_FACTS: [&str; 3] = ["funding", "boundaries", "broker_facts"];

pub(crate) fn finite_input_fingerprint(
    binding: Option<&str>,
    configuration: &str,
    sequence: u64,
    input: &str,
) -> String {
    hash(
        &json!({"schema_version":1,"kind":"FINITE_MEMORY_INPUT","binding":binding,
        "configuration":configuration,"sequence":sequence,"input":input}),
    )
}

/// Bind the original finite matching source and the frozen model conversion prices.
pub fn spot_execution_fingerprint(
    venue_source: &str,
    rates: &BTreeMap<String, OnlyDecimal>,
) -> String {
    hash(&json!({
        "kind":"SPOT_FINITE_EXECUTION",
        "venue_source":venue_source,
        "rates":rates.iter()
            .map(|(currency, rate)| (currency, rate.to_string()))
            .collect::<BTreeMap<_,_>>()
    }))
}

#[path = "attribution.rs"]
mod attribution;
pub use attribution::{
    AttributionOwnerCut, AttributionOwnerFee, AttributionOwnerLedger, AttributionOwnerPosition,
    AttributionOwnerWindow,
};
#[path = "cash_position_fills.rs"]
mod cash_position_fills;
pub use cash_position_fills::{
    CashAllocationBook, CashFillBefore, CashFillObservation, VerifiedCashPositionFill,
};

/// Actual in-process advancement; a passive observation grants no durable authority.
#[derive(Clone, Debug)]
pub struct WorkingStep {
    seal: Arc<()>,
    sequence: u64,
    input: Arc<Value>,
    input_fingerprint: String,
    payload_fingerprint: String,
}
impl WorkingStep {
    /// 取回已成功应用的原始输入。仍有其他持有者时才复制。
    pub fn into_input(self) -> Value {
        Arc::unwrap_or_clone(self.input)
    }
    pub fn sequence(&self) -> u64 {
        self.sequence
    }
    pub fn input(&self) -> &Value {
        &self.input
    }
    /// 本次成功应用的完整输入摘要，仅描述这一步，不证明其他前缀或外部原件。
    pub fn input_fingerprint(&self) -> &str {
        &self.input_fingerprint
    }
    pub fn payload_fingerprint(&self) -> &str {
        &self.payload_fingerprint
    }
}
/// Current typed owners only. Unexpected errors poison this unpublished work;
/// rebuilding a new finite job is distinct from durable recovery.
pub struct WorkingState {
    configuration_fingerprint: String,
    seal: Arc<()>,
    evidence_binding: Option<String>,
    admissions: BTreeMap<String, Arc<MemoryAdmission>>,
    admission_orders: BTreeMap<String, String>,
    owners: Components,
    valuation_snapshot: Option<Value>,
    position_order_book: OnceLock<Result<Value, Error>>,
    current_book: OnceLock<Result<Value, Error>>,
    healthy: bool,
}
/// Produced only by the final economic barrier, never by deserializing a result.
/// ```compile_fail
/// let forged = onlyalpha_execution::CompletedWorkingState { state: serde_json::json!({}) };
/// ```
pub struct CompletedWorkingState {
    state: Value,
    expanded_state: OnceLock<Value>,
    result: Value,
    account_checkpoint: Arc<Value>,
    equity_points: Vec<Value>,
}
struct FinishedWorkingReplay {
    completed: CompletedWorkingState,
    attribution: Option<AttributionOwnerWindow>,
    cash_position_fills: Vec<VerifiedCashPositionFill>,
}

/// 独立复演待比对的原始结果。跨进程核验必须提供原账户检查点。
pub struct ReplayCheck<'a> {
    pub result: &'a Value,
    pub points: &'a [Value],
    pub checkpoint: Option<&'a Value>,
}

#[derive(Default)]
struct FinishEvidence<'a> {
    input_pages: Option<&'a Value>,
    cuts: Option<(AttributionOwnerCut, AttributionOwnerCut)>,
    observations: Option<Vec<CashFillObservation>>,
    broker_head: Option<&'a str>,
}

enum FinishOutput {
    Complete(Box<FinishedWorkingReplay>),
    Compared(bool),
}

impl ReplayCheck<'_> {
    fn matches_rows(
        &self,
        header: &Value,
        inputs: &[&Value],
        transactions: &[(String, bool)],
    ) -> bool {
        let (Some(fields), Some(actual), Some(facts), Some(trades)) = (
            header.as_object(),
            self.result.as_object(),
            self.result["facts"].as_array(),
            self.result["trades"].as_array(),
        ) else {
            return false;
        };
        if actual.len() != fields.len() + 3
            || actual.get("account_equity_timeline")
                != Some(&header["runtime_performance"]["timeline"])
            || fields
                .iter()
                .any(|(key, value)| actual.get(key) != Some(value))
            || facts.len() != inputs.len()
            || transactions.len() != inputs.len()
        {
            return false;
        }
        let mut trades = trades.iter();
        for (index, ((transaction, is_trade), fact)) in transactions.iter().zip(facts).enumerate() {
            if fact.as_object().map(|r| r.len()) != Some(3)
                || fact.get("sequence") != Some(&Value::from(index as u64 + 1))
                || fact.get("transaction").and_then(Value::as_str) != Some(transaction.as_str())
                || fact.get("input") != Some(inputs[index])
                || (*is_trade && trades.next() != Some(fact))
            {
                return false;
            }
        }
        trades.next().is_none()
    }
}
impl CompletedWorkingState {
    /// 消费已复核的完成态，移交经济结果、账户检查点和完整权益序列。
    pub fn into_result_parts(self) -> (Value, Value, Vec<Value>) {
        drop(self.state);
        (
            self.result,
            Arc::unwrap_or_clone(self.account_checkpoint),
            self.equity_points,
        )
    }
    pub fn state(&self) -> &Value {
        let scope = &self.result["scope"];
        if scope["schema_version"] != 3 || scope.get("minute_input_pin").is_none() {
            return &self.state;
        }
        self.expanded_state.get_or_init(|| {
            let mut state = self.state.clone();
            let count = self.result["manifest"]["inputs"]
                .as_array()
                .expect("verified inputs")
                .len();
            let rows = onlyalpha_domain::execution_history::economic_page_rows(
                &self.result["facts"],
                count,
            )
            .expect("verified minute facts");
            for row in rows {
                let mut row = row.expect("verified minute fact");
                if row["input"]["op"] == "MARK" {
                    let fact = row["input"]["payload"]["fact"].take();
                    let key = fact["fact_id"].as_str().expect("verified MARK").to_owned();
                    state["execution"]["perpetual"]["marks"][key] = fact;
                }
            }
            state
        })
    }
    /// 直接借用已完成的永续资金费入账明细。其他配置返回 null，无需展开估值历史。
    pub fn funding(&self) -> &Value {
        &self.state["execution"]["perpetual"]["funding"]
    }
    pub fn result(&self) -> &Value {
        &self.result
    }
    pub fn account_checkpoint(&self) -> &Value {
        &self.account_checkpoint
    }
    pub fn equity_points(&self) -> &[Value] {
        &self.equity_points
    }
}
/// Actual accepted finite admission data, never a durable Ready token.
pub struct MemoryAdmission {
    input: Arc<Value>,
    transaction: String,
    payload: String,
}
impl MemoryAdmission {
    pub fn input(&self) -> &Value {
        &self.input
    }
    pub fn transaction(&self) -> &str {
        &self.transaction
    }
    pub fn payload_fingerprint(&self) -> &str {
        &self.payload
    }
}
/// Local, current-owner evidence only; not caller constructible or serializable.
pub struct OriginalEvidence {
    seal: Arc<()>,
    sequence: u64,
    input: String,
    origin: Value,
    reference: Option<crate::perpetual::CheckedReference>,
    shared: Option<(Arc<Value>, usize)>,
}
impl WorkingState {
    /// Order 独立计量单条命令，调用方据此核对确证超限的最低字节数。
    pub const MAX_ORDER_COMMAND_BYTES: usize = onlyalpha_order::Manager::MAX_COMMAND_BYTES;

    /// 仅可读取已提交到当前工作前缀的订单命令。
    pub fn recorded_order_commands(&self) -> Result<impl Iterator<Item = &Value>, Error> {
        self.ready()?;
        Ok(self.owners.order.recorded_commands())
    }

    pub fn new(configuration: Value) -> Result<Self, Error> {
        Self::with_owners(Components::new(configuration)?)
    }
    /// Opens an unpublished, whole-fill playback using the original Run and
    /// frozen execution records. A configuration digest alone cannot open it.
    pub fn for_next_open(
        configuration: Value,
        run: &Value,
        frozen: &Value,
        input_pin: &str,
        policy: &Value,
    ) -> Result<Self, Error> {
        let owners = Components::for_next_open(configuration, run, frozen, input_pin, policy)?;
        let mut state = Self::with_owners(owners)?;
        state.evidence_binding = Some(hash(run));
        Ok(state)
    }
    fn with_owners(mut owners: Components) -> Result<Self, Error> {
        owners.enable_minute_marks()?;
        if owners.next_open_model.is_some() {
            owners.cash_owners = Some(crate::components::CashOwners {
                fee: Arc::new(crate::components::fee_owner(&owners.config)?),
                settlement: Arc::new(crate::components::settlement_authority(&owners.config)?),
            });
        } else if owners.config["schema_version"] == 2 {
            owners.working_settlement = Some((
                owners.meta["settlement_authority"].clone(),
                owners.settlement_owner()?,
            ));
        }
        let configuration_fingerprint = owners.configuration_fingerprint()?;
        Ok(Self {
            configuration_fingerprint,
            seal: Arc::new(()),
            evidence_binding: None,
            admissions: BTreeMap::new(),
            admission_orders: BTreeMap::new(),
            owners,
            valuation_snapshot: None,
            position_order_book: OnceLock::new(),
            current_book: OnceLock::new(),
            healthy: true,
        })
    }
    pub fn for_run(configuration: impl Into<Arc<Value>>, binding: &str) -> Result<Self, Error> {
        fp(&json!(binding))?;
        let mut owner = Self::with_owners(Components::new(configuration)?)?;
        owner.evidence_binding = Some(binding.into());
        Ok(owner)
    }
    /// 本工作态已核实的只读永续行情切片。逐笔应用仍须另行核实原件和场所事实。
    pub fn perpetual_source_cut(&self) -> Result<Arc<crate::MarketSourceCut>, Error> {
        self.ready()?;
        self.owners.funding_cut()
    }
    pub fn admission(&self, order: &str) -> Result<Arc<MemoryAdmission>, Error> {
        self.ready()?;
        self.admission_orders
            .get(order)
            .and_then(|id| self.admissions.get(id))
            .cloned()
            .ok_or_else(|| err("EXECUTION_MEMORY_ADMISSION_MISSING"))
    }
    pub fn order_submission(&self, cluster: &str, order: &str) -> Result<String, Error> {
        self.ready()?;
        Ok(boundary(self.owners.order.submission(cluster, order))?.into())
    }
    /// Read the original fee evidence used by an applied cash-spot fill.
    pub fn applied_spot_fees(&self, identity: &str) -> Result<Option<&Value>, Error> {
        self.ready()?;
        Ok(self.owners.meta["spot"]["fills"][identity]["origin"].get("fees"))
    }
    pub fn check_plain_input(&self, input: &Value) -> Result<(), Error> {
        self.ready()?;
        self.owners.require_original_evidence(input)
    }
    /// Bind the original closed Bar and the model rates to the caller-held Run execution pin.
    pub fn check_spot_valuation(
        &self,
        input: &Value,
        bar: &onlyalpha_domain::market::OnlyBar,
        expected_execution: &str,
        reconciled: bool,
    ) -> Result<OriginalEvidence, Error> {
        self.ready()?;
        let p = row(
            &input["payload"],
            &["market_input", "venue_source", "strategy_rates"],
        )?;
        fp(&p["venue_source"])?;
        let instrument = bar.instrument_id().to_string();
        let bases = &self.owners.config["spot_base_currencies"];
        let base = text(&bases[&instrument]["code"])
            .map_err(|_| err("EXECUTION_SPOT_VALUATION_SOURCE"))?;
        let at = OnlyTimestamp::from_unix_nanos(uint(&input["time"])?.into());
        if self.owners.config["schema_version"] != 4
            || input["op"] != "SPOT_VALUATION"
            || !bar.is_closed()
            || OnlyTimestamp::from_datetime(*bar.ts_init()) != at
            || if self.owners.config.get("minute_input_pin").is_some() {
                let reference = &p["market_input"];
                reference["row"]
                    .as_u64()
                    .and_then(|n| usize::try_from(n).ok())
                    .is_none_or(|n| *reference != minute_bar_reference(n, bar))
            } else {
                p["market_input"]["bar"] != bar.to_record()
            }
        {
            return Err(err("EXECUTION_SPOT_VALUATION_SOURCE"));
        }
        let invalid = || err("EXECUTION_SPOT_VALUATION_RATES");
        let quote = text(&self.owners.config["currency"]["code"])?;
        let balances = self.owners.config["spot_balances"]
            .as_array()
            .ok_or_else(invalid)?;
        let fixed = p["strategy_rates"]
            .as_object()
            .filter(|rates| rates.len() < 64)
            .ok_or_else(invalid)?
            .iter()
            .map(|(asset, value)| {
                let rate: OnlyDecimal = text(value)?.parse()?;
                if asset == base
                    || asset == quote
                    || rate.is_zero()
                    || rate.is_negative()
                    || !balances
                        .iter()
                        .any(|balance| balance["currency"]["code"] == asset.as_str())
                {
                    return Err(invalid());
                }
                Ok((asset.clone(), rate))
            })
            .collect::<Result<BTreeMap<_, _>, Error>>()?;
        if spot_execution_fingerprint(text(&p["venue_source"])?, &fixed) != expected_execution {
            return Err(invalid());
        }
        let rates = if reconciled {
            let mut rates: serde_json::Map<_, _> = fixed
                .into_iter()
                .map(|(asset, rate)| (asset, json!(rate.to_string())))
                .collect();
            rates.insert(base.to_owned(), json!(bar.close().value().to_string()));
            Value::Object(rates)
        } else {
            Value::Null
        };
        Ok(OriginalEvidence {
            seal: Arc::clone(&self.seal),
            sequence: self.sequence(),
            input: hash(input),
            origin: json!({"kind":"SPOT_VALUATION","rates":rates}),
            reference: None,
            shared: None,
        })
    }
    pub fn check_cash_observation(
        &self,
        input: &Value,
        observed: &onlyalpha_broker::ObservedFact,
    ) -> Result<OriginalEvidence, Error> {
        self.ready()?;
        let fact = observed.fact();
        let order = id(&input["payload"]["order"])?;
        let admission = self.admission(order)?;
        let intent = observed.intent().record();
        let broker = fact.record();
        if input.get("broker_record") != Some(&broker)
            || fact.order() != Some(order)
            || intent["command"]["scope"] != fact.scope().record()
            || intent["command"]["operation"] != "SUBMIT"
            || intent["command"]["order"] != order
            || intent["command"]["request"] != admission.input()["payload"]["request"]
            || intent["transaction"] != admission.transaction()
            || intent["payload_hash"] != admission.payload_fingerprint()
            || input["cluster"] != admission.input()["cluster"]
            || input["revision"] != admission.input()["revision"]
        {
            return Err(err("EXECUTION_CASH_OBSERVATION_MISMATCH"));
        }
        if self.owners.next_open_model.is_some() {
            self.owners
                .validate_cash_broker_terms(input, &broker, fact)?;
            if input["op"] == "FILL"
                && nonnegative(&input["payload"]["quantity"])?
                    != nonnegative(&admission.input()["payload"]["request"]["quantity"]["value"])?
            {
                return Err(err("EXECUTION_WHOLE_FILL_QUANTITY_OR_COUNT"));
            }
        }
        if input["op"] == "TERMINAL" {
            let snapshot = self.order(id(&input["cluster"])?, order)?;
            let venue = &snapshot["venue_order_id"]["value"];
            if !venue.is_null() && &broker["payload"]["venue"] != venue {
                return Err(err("EXECUTION_CASH_OBSERVATION_MISMATCH"));
            }
        }
        Ok(OriginalEvidence {
            seal: Arc::clone(&self.seal),
            sequence: self.sequence(),
            input: hash(input),
            origin: Value::Null,
            reference: None,
            shared: None,
        })
    }
    /// Bind a spot input to the original journal and its current economic prefix.
    /// A pending observation is retained by Broker and can be checked again
    /// after its fee or complete trade prefix becomes available.
    pub fn check_spot_observation(
        &self,
        input: &Value,
        observed: &onlyalpha_broker::ObservedFact,
        broker: &onlyalpha_broker::Broker,
    ) -> Result<OriginalEvidence, Error> {
        if self.owners.config["schema_version"] != 4 {
            return Err(err("EXECUTION_SPOT_PROFILE"));
        }
        let mut evidence = self.check_cash_observation(input, observed)?;
        let identity = observed.fact().identity();
        let original = broker
            .observed(identity)
            .map_err(|_| err(crate::spot::RECONCILING))?;
        if original.fact().record() != observed.fact().record()
            || original.intent().record() != observed.intent().record()
            || original.source() != observed.source()
        {
            return Err(err("EXECUTION_SPOT_ORIGINAL_JOURNAL"));
        }
        crate::spot::validate_observation(input, &original.fact().record())?;
        evidence.origin = match input["op"].as_str() {
            Some("ACCEPT") => json!({"kind":"SPOT_ACCEPT","origin":original.source()}),
            Some("FILL") => {
                let fees = broker
                    .spot_trade_fees_at(identity, uint(&input["time"])?)
                    .map_err(|_| err(crate::spot::RECONCILING))?;
                json!({"kind":"SPOT_FILL","origin":original.source(),"fees":fees})
            }
            Some("TERMINAL") => {
                let closure = broker
                    .terminal_closure(identity)
                    .map_err(|_| err(crate::spot::RECONCILING))?;
                for (trade, digest) in closure.trades() {
                    if self.owners.meta["spot"]["fills"][trade]["digest"].as_str()
                        != Some(digest.as_str())
                    {
                        return Err(err(crate::spot::RECONCILING));
                    }
                }
                json!({"kind":"SPOT_TERMINAL","closure":closure.record(),"trades":closure.trades()})
            }
            _ => return Err(err("EXECUTION_SPOT_OBSERVATION_KIND")),
        };
        Ok(evidence)
    }
    pub fn check_original_input(
        &self,
        input: &Value,
        cut: &crate::MarketSourceCut,
        broker: &onlyalpha_broker::MemoryBroker,
        source: Option<&onlyalpha_broker::source::SourceHistory>,
    ) -> Result<OriginalEvidence, Error> {
        self.original_evidence(input, None, cut, broker, source)
    }
    fn original_evidence(
        &self,
        input: &Value,
        shared: Option<&Arc<Value>>,
        cut: &crate::MarketSourceCut,
        broker: &onlyalpha_broker::MemoryBroker,
        source: Option<&onlyalpha_broker::source::SourceHistory>,
    ) -> Result<OriginalEvidence, Error> {
        self.ready()?;
        if self.owners.next_open_model.is_some()
            || self.evidence_binding.is_none()
            || self.owners.config["runtime_kind"] != "BACKTEST"
        {
            return Err(err("EXECUTION_MEMORY_ORIGINAL_BINDING"));
        }
        if self.owners.config["perpetual"]["execution_source_binding"] != broker.source_binding() {
            return Err(err("EXECUTION_MEMORY_SOURCE_BINDING"));
        }
        let (origin, reference) = self
            .owners
            .original_origin(input, cut, broker.original(), source, |intent| {
                let Some(admission) = intent["transaction"]
                    .as_str()
                    .and_then(|key| self.admissions.get(key))
                else {
                    return Ok(false);
                };
                Ok(admission.input()["op"] == "ADMIT"
                    && admission.input()["payload"]["request"] == intent["command"]["request"]
                    && admission.input()["payload"]["order"] == input["payload"]["order"]
                    && intent["payload_hash"] == admission.payload_fingerprint())
            })
            .map_err(|error| match error.0.as_str() {
                "EXECUTION_BROKER_FILL_SCOPE"
                | "EXECUTION_BROKER_VENUE"
                | "EXECUTION_PERPETUAL_FILL_EXCEEDS_ORDER" => err(PERPETUAL_RECONCILING),
                _ => error,
            })?;
        let canonical = onlyalpha_json::compact_bytes(input);
        Ok(OriginalEvidence {
            seal: Arc::clone(&self.seal),
            sequence: self.owners.sequence,
            input: hash_canonical(&canonical),
            origin,
            reference,
            shared: shared.map(|value| (Arc::clone(value), canonical.len())),
        })
    }
    /// 核验永续原件并持有同一份只读输入，供当前前缀的 apply_verified_shared 使用。
    pub fn check_shared_original_input(
        &self,
        input: &Arc<Value>,
        cut: &crate::MarketSourceCut,
        broker: &onlyalpha_broker::MemoryBroker,
        source: Option<&onlyalpha_broker::source::SourceHistory>,
    ) -> Result<OriginalEvidence, Error> {
        self.original_evidence(input, Some(input), cut, broker, source)
    }
    pub fn apply_verified(
        &mut self,
        input: &Value,
        evidence: OriginalEvidence,
    ) -> Result<WorkingStep, Error> {
        self.apply_evidence(input, None, evidence)
    }
    /// 应用成功后让步骤共享原文。只有凭据仍持有同一 Arc 时才直接复用已核验的摘要。
    pub fn apply_verified_shared(
        &mut self,
        input: &Arc<Value>,
        evidence: OriginalEvidence,
    ) -> Result<WorkingStep, Error> {
        self.apply_evidence(input, Some(input), evidence)
    }
    fn apply_evidence(
        &mut self,
        input: &Value,
        shared: Option<&Arc<Value>>,
        mut evidence: OriginalEvidence,
    ) -> Result<WorkingStep, Error> {
        self.ready()?;
        let same = shared
            .zip(evidence.shared.as_ref())
            .is_some_and(|(a, (b, _))| Arc::ptr_eq(a, b));
        if !same {
            evidence.shared = None;
        }
        if !Arc::ptr_eq(&self.seal, &evidence.seal)
            || self.owners.sequence != evidence.sequence
            || (!same && hash(input) != evidence.input)
        {
            self.healthy = false;
            return Err(err("EXECUTION_MEMORY_ORIGINAL_OWNER"));
        }
        self.apply_inner(input, Some(evidence), shared)
    }
    fn ready(&self) -> Result<(), Error> {
        if self.healthy {
            Ok(())
        } else {
            Err(err("MEMORY_SESSION_FAILED"))
        }
    }
    pub fn sequence(&self) -> u64 {
        self.owners.sequence
    }
    pub fn apply(&mut self, input: &Value) -> Result<WorkingStep, Error> {
        self.ready()?;
        if let Err(error) = self.check_plain_input(input) {
            if self.owners.next_open_model.is_none() {
                self.healthy = false;
            }
            return Err(error);
        }
        self.apply_inner(input, None, None)
    }
    // Each operation touches at most one order, one market decision and the
    // supplied valuation sources. Retain the exact prior entries so aliases
    // still fail in the original order. Sequence and input aliases are checked
    // on the complete owner before building this private candidate.
    fn cash_candidate(&self, input: &Value) -> Components {
        let mut candidate = self.owners.clone_data();
        let prior = &self.owners.meta;
        let mut view = json!({
            "margin_authority":prior["margin_authority"],
            "marks":prior["marks"],"valuation_marks":prior["valuation_marks"],
            "orders":{}, "markets":{}, "valuations":{}, "valuation_sources":{}
        });
        let mut select = |family: &str, key: &Value| {
            if let Some(key) = key.as_str()
                && let Some(entry) = prior[family].get(key)
            {
                view[family][key] = entry.clone();
            }
        };
        let payload = &input["payload"];
        select("orders", &payload["order"]);
        select("markets", &payload["market"]["source_ref"]);
        select("valuations", &payload["valuation"]["source_ref"]);
        if let Some(marks) = payload["marks"].as_array() {
            for mark in marks {
                select("valuation_sources", &mark["source_ref"]);
            }
        }
        candidate.meta = Arc::new(view);
        candidate
    }

    fn install_cash_candidate(&mut self, mut candidate: Components) {
        let mut changes = Arc::unwrap_or_clone(candidate.meta);
        let meta = Arc::make_mut(&mut self.owners.meta);
        for family in ["orders", "markets", "valuations", "valuation_sources"] {
            let Value::Object(entries) = changes[family].take() else {
                unreachable!("cash candidate index")
            };
            meta[family]
                .as_object_mut()
                .expect("cash index")
                .extend(entries);
        }
        for family in ["marks", "valuation_marks", "margin_authority"] {
            meta[family] = changes[family].take();
        }
        candidate.meta = Arc::clone(&self.owners.meta);
        self.owners = candidate;
    }

    // 原件关联、序列和别名已在完整前缀核验。资金费与券商回报只读写本次身份，
    // 其余入账状态仍由原处理程序校验。候选不持有可变的历史记录。
    fn minute_candidate(&self, input: &Value) -> Result<Components, Error> {
        fn without(record: &Value, skip: &[&str]) -> Value {
            Value::Object(
                record
                    .as_object()
                    .expect("execution metadata")
                    .iter()
                    .filter(|(name, _)| {
                        name.as_str() != "perpetual" && !skip.contains(&name.as_str())
                    })
                    .map(|(name, value)| (name.clone(), value.clone()))
                    .collect(),
            )
        }
        let prior = &self.owners.meta;
        let mut view = without(prior, &MINUTE_HISTORY);
        let previous = &prior["perpetual"];
        let mut next = without(previous, &MINUTE_FACTS);
        for family in MINUTE_FACTS {
            next[family] = json!({});
        }
        let mut select = |family: &str, key: &str| {
            if let Some(entry) = previous[family].get(key) {
                next[family][key] = entry.clone();
            }
        };
        let payload = &input["payload"];
        if input["op"] == "FUNDING" {
            let cut = self.owners.funding_cut()?;
            select("funding", id(&payload["fact"]["fact_id"])?);
            select(
                "boundaries",
                &crate::perpetual::funding_slot_key(&cut, &payload["fact"])?,
            );
        } else {
            select("broker_facts", text(&payload["broker"]["id"])?);
        }
        view["perpetual"] = next;
        let mut candidate = self.owners.clone_data();
        candidate.meta = Arc::new(view);
        // 资金费、回报仍从同一保证金前缀开始。独立复制，候选失败时不能改动原投影。
        candidate.working_margin = self
            .owners
            .working_margin
            .as_ref()
            .filter(|(saved, owner)| candidate.matches_margin(saved, owner))
            .cloned();
        Ok(candidate)
    }

    fn install_minute_candidate(&mut self, mut candidate: Components) {
        let prior = Arc::make_mut(&mut self.owners.meta);
        let next = Arc::make_mut(&mut candidate.meta);
        for family in MINUTE_HISTORY {
            next[family] = prior[family].take();
        }
        for family in MINUTE_FACTS {
            let Value::Object(changes) = next["perpetual"][family].take() else {
                unreachable!("minute candidate index")
            };
            let mut previous = prior["perpetual"][family].take();
            previous
                .as_object_mut()
                .expect("minute index")
                .extend(changes);
            next["perpetual"][family] = previous;
        }
        self.owners = candidate;
    }

    fn apply_inner(
        &mut self,
        input: &Value,
        evidence: Option<OriginalEvidence>,
        shared: Option<&Arc<Value>>,
    ) -> Result<WorkingStep, Error> {
        self.ready()?;
        self.healthy = false;
        let measured = evidence
            .as_ref()
            .and_then(|proof| proof.shared.as_ref())
            .map(|(_, len)| *len);
        let n = self.owners.validate_input_size(input, measured)?;
        let next_sequence = self
            .owners
            .sequence
            .checked_add(1)
            .ok_or_else(|| err("EXECUTION_SEQUENCE_OVERFLOW"))?;
        self.owners.invalidate_payloads();
        // apply_verified 在本次不可变借用上刚核对了所有者、前缀和原文。
        let (origin, verified_hash, reference) = match evidence {
            Some(proof) => (proof.origin, Some(proof.input), proof.reference),
            None => (Value::Null, None, None),
        };
        let quote = reference.is_some();
        let mut account_changed = true;
        let spot = self.owners.config["schema_version"] == 4;
        let perpetual_observation =
            self.owners.config["schema_version"] == 3 && origin.get("observation").is_some();
        let perpetual_funding =
            self.owners.config["schema_version"] == 3 && input["op"] == "FUNDING";
        let finite = self.owners.next_open_model.is_some();
        let mut snapshot = None;
        let applied = if spot && input["op"] == "SPOT_VALUATION" {
            // 单条估值只调用 Account 的原子提交。多所有者的成交等仍先在副本上全部成功。
            self.owners
                .spot_valuation(input, &origin)
                .map(|value| snapshot = value)
        } else if spot || perpetual_observation || perpetual_funding || finite {
            // An observed venue event can conflict with the current economic proof after
            // several owners have computed entries. Install those entries only together.
            let minute = self.owners.minute_marks.is_some();
            let mut candidate = if finite {
                self.cash_candidate(input)
            } else if minute {
                self.minute_candidate(input)?
            } else {
                self.owners.clone_data()
            };
            let result = if spot {
                candidate.spot_operation(input, &origin)
            } else {
                candidate.apply_operation(input)
            };
            match result {
                Ok(()) => {
                    if finite {
                        self.install_cash_candidate(candidate);
                    } else if minute {
                        self.install_minute_candidate(candidate);
                    } else {
                        self.owners = candidate;
                    }
                    Ok(())
                }
                Err(_) if perpetual_observation => {
                    self.healthy = true;
                    return Err(err(PERPETUAL_RECONCILING));
                }
                Err(_) if spot && matches!(input["op"].as_str(), Some("FILL" | "TERMINAL")) => {
                    self.healthy = true;
                    return Err(err(crate::spot::RECONCILING));
                }
                Err(error) => Err(error),
            }
        } else if let Some(reference) = reference {
            self.owners
                .perpetual_operation(input, Some(reference))
                .map(|changed| account_changed = changed)
        } else {
            self.owners.apply_operation(input)
        };
        match applied {
            Ok(()) => (),
            Err(error) if input["op"] == "ADMIT" && error.is_admission_rejection() => {
                self.healthy = true;
                return Err(error);
            }
            Err(error) => return Err(error),
        }
        if !spot && !origin.is_null() {
            let p = &input["payload"];
            let economic = &mut Arc::make_mut(&mut self.owners.meta)["perpetual"];
            let row = if input["op"] == "FUNDING" {
                &mut economic["funding"][text(&p["fact"]["fact_id"])?]
            } else {
                &mut economic["broker_facts"][text(&p["broker"]["id"])?]
            };
            if row.get("origin").is_none() {
                row["origin"] = origin;
            }
        }
        self.owners.sequence = next_sequence;
        let sequence = self.owners.sequence;
        let fingerprint = verified_hash.unwrap_or_else(|| hash(input));
        let meta = Arc::make_mut(&mut self.owners.meta);
        meta["inputs"][text(&input["input_id"])?] = json!(fingerprint);
        meta["sources"][text(&input["source_ref"])?] = json!(fingerprint);
        meta["last_runtime_sequence"] = json!(n);
        meta["transactions"][sequence.to_string()] = json!(format!("ETX-{fingerprint}"));
        self.owners.invalidate_payloads();
        // INDEX、旧槽及重复 MARK 不写账户。推进的 MARK 可能既估值又投影保证金，
        // 只在两者完成后读取一次账户。参考价均不改变持仓、委托或其身份关系。
        if account_changed || self.valuation_snapshot.is_none() {
            if quote && self.position_order_book.get().is_some_and(Result::is_ok) {
                snapshot = Some(self.owners.account.snapshot());
            }
            if let (Some(account), Some(Ok(book))) = (&snapshot, self.position_order_book.get_mut())
            {
                book["economic_version"] = account["economic_version"].clone();
            } else {
                self.position_order_book.take();
            }
            self.valuation_snapshot = snapshot;
        }
        self.current_book.take();
        self.healthy = true;
        let input = shared.map_or_else(|| Arc::new(input.clone()), Arc::clone);
        let payload_fingerprint = finite_input_fingerprint(
            self.evidence_binding.as_deref(),
            &self.configuration_fingerprint,
            sequence,
            &fingerprint,
        );
        if input["op"] == "ADMIT" && self.evidence_binding.is_some() {
            let transaction = format!("ETX-{fingerprint}");
            self.admission_orders.insert(
                text(&input["payload"]["order"])?.into(),
                transaction.clone(),
            );
            self.admissions.insert(
                transaction.clone(),
                Arc::new(MemoryAdmission {
                    input: Arc::clone(&input),
                    transaction,
                    payload: payload_fingerprint.clone(),
                }),
            );
        }
        Ok(WorkingStep {
            seal: Arc::clone(&self.seal),
            sequence,
            input,
            input_fingerprint: fingerprint,
            payload_fingerprint,
        })
    }
    pub fn state(&self) -> Result<Value, Error> {
        self.ready()?;
        let mut data = self.owners.state_data();
        self.owners.expand_minute_marks(&mut data["execution"])?;
        if let Some(record) = self.owners.expanded_margin()? {
            data["execution"]["margin_authority"] = record;
        }
        if let Some(cash) = &self.owners.cash_owners {
            cash.capture(&mut data["execution"]);
        }
        Ok(data)
    }
    pub fn account_snapshot(&self) -> Result<Value, Error> {
        self.ready()?;
        Ok(self
            .valuation_snapshot
            .clone()
            .unwrap_or_else(|| self.owners.account.snapshot()))
    }
    pub fn position_order_view(&self) -> Result<Value, Error> {
        self.position_order_book().cloned()
    }
    /// Borrow the validated position and order relations for this working prefix.
    pub fn position_order_book(&self) -> Result<&Value, Error> {
        self.ready()?;
        self.position_order_book
            .get_or_init(|| self.owners.position_order_data())
            .as_ref()
            .map_err(Clone::clone)
    }
    /// Current exposure and unfinished orders for the next event. Unlike
    /// position_order_book, this never represents the historical order set.
    pub fn current_exposure_book(&self) -> Result<&Value, Error> {
        self.ready()?;
        if self.owners.cash_owners.is_none() {
            return self.position_order_book();
        }
        self.current_book
            .get_or_init(|| self.owners.current_cash_exposure())
            .as_ref()
            .map_err(Clone::clone)
    }
    /// Exact checkpoint digest for a valuation, without serializing every order.
    pub fn position_checkpoint_fingerprint(&self) -> Result<String, Error> {
        self.ready()?;
        self.owners.payload_digest(1)
    }
    pub fn order(&self, cluster: &str, order: &str) -> Result<Value, Error> {
        self.ready()?;
        Ok(boundary(self.owners.order.get(cluster, order))?.to_record())
    }
    pub fn fee_order_preview(
        &self,
        cluster: &str,
        request: &Value,
        at: u64,
    ) -> Result<Value, Error> {
        self.ready()?;
        if onlyalpha_json::compact_len(request) > 65536
            || self.owners.config["profiles"].get(cluster).is_none()
        {
            return Err(err("EXECUTION_PREVIEW_SCOPE"));
        }
        bound_decimal_leaves(request)?;
        let mut order = self.owners.order.as_ref().clone();
        let outcome = boundary(order.apply(&json!({"schema_version":1,"op":"CREATE","cluster_id":cluster,"account_id":self.owners.config["account"],"request":request,"cause":hash(request),"at":at})))?;
        if outcome.result != onlyalpha_order::ApplyResult::Applied {
            return Err(err("EXECUTION_PREVIEW_REQUEST_CONFLICT"));
        }
        Ok(outcome
            .snapshot
            .ok_or_else(|| err("EXECUTION_PREVIEW_MISSING"))?
            .to_record())
    }
    /// Reconcile all retained inputs against these actual owners once at finish.
    /// The shared result assembler preserves Account/Ledger numerical authority,
    /// full orders/trades, timelines, reservations and risk diagnostics.
    pub fn finish(
        self,
        inputs: &[Value],
        binding: &Value,
        initial_ns: i64,
        final_ns: i64,
    ) -> Result<CompletedWorkingState, Error> {
        self.finish_with_input_refs(
            &inputs.iter().collect::<Vec<_>>(),
            binding,
            initial_ns,
            final_ns,
            None,
        )
    }

    /// Complete a finite run with the original Broker source's final hash.
    pub fn finish_with_broker_source(
        self,
        inputs: &[Value],
        binding: &Value,
        initial_ns: i64,
        final_ns: i64,
        broker_head: &str,
    ) -> Result<CompletedWorkingState, Error> {
        self.finish_with_input_refs(
            &inputs.iter().collect::<Vec<_>>(),
            binding,
            initial_ns,
            final_ns,
            Some(broker_head),
        )
    }

    /// Borrow the original applied inputs through reconciliation. Each input
    /// still has to match its transaction and the complete, ordered prefix.
    pub fn finish_with_input_refs(
        self,
        inputs: &[&Value],
        binding: &Value,
        initial_ns: i64,
        final_ns: i64,
        broker_head: Option<&str>,
    ) -> Result<CompletedWorkingState, Error> {
        self.finish_inner(
            inputs,
            binding,
            initial_ns,
            final_ns,
            FinishEvidence {
                broker_head,
                ..Default::default()
            },
        )
        .map(|finished| finished.completed)
    }

    /// 按全局顺序核对已应用的分钟永续输入页，沿用同一次对账和账户收尾。
    pub fn finish_with_input_pages(
        self,
        inputs: &Value,
        binding: &Value,
        initial_ns: i64,
        final_ns: i64,
        broker_head: Option<&str>,
    ) -> Result<CompletedWorkingState, Error> {
        if self.owners.config["schema_version"] != 3
            || self.owners.config.get("minute_input_pin").is_none()
        {
            return Err(err("MEMORY_BINDING_MISMATCH"));
        }
        self.finish_inner(
            &[],
            binding,
            initial_ns,
            final_ns,
            FinishEvidence {
                input_pages: Some(inputs),
                broker_head,
                ..Default::default()
            },
        )
        .map(|finished| finished.completed)
    }

    /// Complete the same economic checks and extract the selected owner
    /// observations from this working replay. Runtime verifies the driver,
    /// source pins and bar phases before publishing an in-process read.
    pub fn finish_with_attribution(
        self,
        inputs: &[Value],
        binding: &Value,
        initial_ns: i64,
        final_ns: i64,
        start: AttributionOwnerCut,
        end: AttributionOwnerCut,
    ) -> Result<(CompletedWorkingState, AttributionOwnerWindow), Error> {
        let finished = self.finish_inner(
            &inputs.iter().collect::<Vec<_>>(),
            binding,
            initial_ns,
            final_ns,
            FinishEvidence {
                cuts: Some((start, end)),
                ..Default::default()
            },
        )?;
        let window = finished
            .attribution
            .ok_or_else(|| err("ATTRIBUTION_OWNER_PREFIX"))?;
        Ok((finished.completed, window))
    }

    /// Complete the finite economic checks and bind each captured allocation
    /// transition to its applied fill and reconciled Fee Application.
    pub fn finish_with_cash_position_fills(
        self,
        inputs: &[Value],
        binding: &Value,
        initial_ns: i64,
        final_ns: i64,
        observations: Vec<CashFillObservation>,
    ) -> Result<(CompletedWorkingState, Vec<VerifiedCashPositionFill>), Error> {
        let finished = self.finish_inner(
            &inputs.iter().collect::<Vec<_>>(),
            binding,
            initial_ns,
            final_ns,
            FinishEvidence {
                observations: Some(observations),
                ..Default::default()
            },
        )?;
        Ok((finished.completed, finished.cash_position_fills))
    }

    /// 使用本次独立回放的所有者完成原有收尾，逐行比较经济结果，不生成第二份明细。
    /// 调用方仍须独立核对市场、策略与场所来源。比较成功不授予发布权限。
    pub fn matches_replay(
        self,
        inputs: &[&Value],
        binding: &Value,
        initial_ns: i64,
        final_ns: i64,
        check: ReplayCheck<'_>,
        broker_head: Option<&str>,
    ) -> Result<bool, Error> {
        match self.finish_economic(
            inputs,
            binding,
            initial_ns,
            final_ns,
            FinishEvidence {
                broker_head,
                ..FinishEvidence::default()
            },
            Some(check),
        )? {
            FinishOutput::Compared(matches) => Ok(matches),
            FinishOutput::Complete(_) => unreachable!("comparison cannot publish a result"),
        }
    }

    fn finish_inner(
        self,
        inputs: &[&Value],
        binding: &Value,
        initial_ns: i64,
        final_ns: i64,
        evidence: FinishEvidence<'_>,
    ) -> Result<FinishedWorkingReplay, Error> {
        match self.finish_economic(inputs, binding, initial_ns, final_ns, evidence, None)? {
            FinishOutput::Complete(finished) => Ok(*finished),
            FinishOutput::Compared(_) => unreachable!("completion requires the full result"),
        }
    }

    fn finish_economic(
        mut self,
        inputs: &[&Value],
        binding: &Value,
        initial_ns: i64,
        final_ns: i64,
        evidence: FinishEvidence<'_>,
        check: Option<ReplayCheck<'_>>,
    ) -> Result<FinishOutput, Error> {
        let FinishEvidence {
            input_pages,
            cuts,
            observations,
            broker_head,
        } = evidence;
        self.ready()?;
        fp(&binding["kernel_artifact"])?;
        fp(&binding["input_pin"])?;
        if binding["configuration"] != self.configuration_fingerprint
            || self
                .owners
                .config
                .get("minute_input_pin")
                .is_some_and(|pin| *pin != binding["input_pin"])
            || self.owners.next_open_model.is_some()
                && self.evidence_binding.as_ref() != Some(&hash(binding))
        {
            return Err(err("MEMORY_BINDING_MISMATCH"));
        }
        if self.owners.minute_marks.is_some() && input_pages.is_none() {
            return Err(err("MEMORY_COMPLETION_INPUT_PAGES_REQUIRED"));
        }
        let count = if input_pages.is_some() {
            boundary(usize::try_from(self.owners.sequence))?
        } else {
            inputs.len()
        };
        if initial_ns > final_ns
            || count as u64 != self.owners.sequence
            || self.owners.meta["inputs"].as_object().map(|m| m.len()) != Some(count)
        {
            return Err(err("MEMORY_COMPLETION_PREFIX"));
        }
        if self.owners.config["schema_version"] == 4 {
            if cuts.is_some() || observations.is_some() {
                return Err(err("EXECUTION_SPOT_ATTRIBUTION_UNAVAILABLE"));
            }
            return self.finish_spot(inputs, binding, initial_ns, final_ns, broker_head, check);
        }
        if self.owners.next_open_model.is_some() && (cuts.is_some() || observations.is_some()) {
            return Err(err("EXECUTION_NEXT_OPEN_ATTRIBUTION_UNSUPPORTED"));
        }
        if let Some(record) = self.owners.expanded_margin()? {
            Arc::make_mut(&mut self.owners.meta)["margin_authority"] = record;
            self.owners.working_margin = None;
            self.owners.invalidate_payloads();
        }
        // No further preview or lookup is possible after this consuming barrier.
        self.position_order_book.take();
        self.current_book.take();
        self.admissions.clear();
        self.admission_orders.clear();
        if let Some(cash) = self.owners.cash_owners.take() {
            cash.capture(Arc::make_mut(&mut self.owners.meta));
            self.owners.invalidate_payloads();
            // Check the complete archived order set once before closing.
            self.owners.verify_position_orders()?;
        }
        if let Some((start, end)) = &cuts {
            self.check_attribution_cuts(binding, start, end)?;
        }
        if broker_head.is_none()
            && crate::perpetual::uses_explicit_funding_timing(&self.owners.config)
        {
            return Err(err("RESULT_FINITE_FUNDING_SOURCE_REQUIRED"));
        }
        if let Some(head) = broker_head {
            fp(&json!(head))?;
        }
        let mut fee = crate::components::fee_owner(&self.owners.config)?;
        let mut expected = BTreeMap::new();
        use onlyalpha_domain::execution_history::{EconomicPages, economic_page_rows};
        use std::borrow::Cow;
        let mut transactions = Vec::with_capacity(inputs.len());
        let mut paged = input_pages.map(|_| EconomicPages::default());
        let mut paged_trades = Vec::new();
        let mut input_hashes = Vec::with_capacity(count);
        let mut input_digest = Sha256::new();
        input_digest.update(b"[");
        let mut funding_prefixes = serde_json::Map::new();
        let market_cut = (input_pages.is_some()
            || inputs.iter().any(|input| input["op"] == "FUNDING"))
        .then(|| self.owners.funding_cut())
        .transpose()?;
        let mut seen_native_fills = std::collections::BTreeSet::new();
        let invalid = |_| err("MEMORY_COMPLETION_PREFIX");
        let rows: Box<dyn Iterator<Item = Result<Cow<'_, Value>, Error>> + '_> = match input_pages {
            Some(pages) => Box::new(
                economic_page_rows(pages, count)
                    .map_err(invalid)?
                    .map(move |v| v.map(Cow::Owned).map_err(invalid)),
            ),
            None => Box::new(inputs.iter().map(|&v| Ok(Cow::Borrowed(v)))),
        };
        for (i, row) in rows.enumerate() {
            let original = row?;
            let input = original.as_ref();
            let sequence = i as u64 + 1;
            // 同一份规范字节同时核对交易身份和整个有序输入数组的摘要。
            let canonical = onlyalpha_json::compact_bytes(input);
            if i != 0 {
                input_digest.update(b",");
            }
            input_digest.update(&canonical);
            let input_hash = hash_canonical(&canonical);
            let transaction = format!("ETX-{input_hash}");
            let time = input["time"]
                .as_i64()
                .ok_or_else(|| err("RESULT_INPUT_TIME"))?;
            if time < initial_ns
                || time > final_ns
                || self.owners.meta["transactions"][sequence.to_string()] != transaction
                || self.owners.meta["inputs"][text(&input["input_id"])?] != input_hash
            {
                return Err(err("MEMORY_COMPLETION_PREFIX"));
            }
            input_hashes.push(input_hash);
            let native = input["op"] == "FILL"
                && input["payload"]["schema_version"] == 2
                && input["payload"]["broker"].is_object();
            let row = if native {
                &self.owners.meta["perpetual"]["broker_facts"]
                    [text(&input["payload"]["broker"]["id"])?]
            } else {
                &Value::Null
            };
            let duplicate = native
                && !seen_native_fills.insert(text(&input["payload"]["broker"]["id"])?.to_owned());
            let normalized = crate::reconciliation::canonical_fee_input(input, row, duplicate)?;
            if let Some(value) = &normalized {
                crate::reconciliation::record_fee_input(value.as_ref(), &mut fee, &mut expected)?;
            }
            if input["op"] == "FUNDING" {
                let identity = id(&input["payload"]["fact"]["fact_id"])?;
                if market_cut
                    .as_ref()
                    .is_some_and(|cut| cut.funding_timing(identity).is_some())
                {
                    let original = &self.owners.meta["perpetual"]["funding"][identity]["origin"];
                    if original.is_null() {
                        return Err(err("RESULT_FINITE_FUNDING_SOURCE_REQUIRED"));
                    }
                    funding_prefixes.insert(identity.into(), original.clone());
                }
            }
            let trade = input["op"] == "FILL" && !duplicate;
            if let Some(pages) = &mut paged {
                let mut fact = json!({"sequence":sequence,"transaction":transaction});
                fact["input"] = original.into_owned();
                if trade {
                    paged_trades.push(fact.clone());
                }
                pages.push(fact);
            } else {
                transactions.push((transaction, trade));
            }
        }
        drop(seen_native_fills);
        input_digest.update(b"]");
        let input_digest = digest_hex(&input_digest.finalize());
        if fee.checkpoint() != self.owners.meta["fee_authority"] {
            return Err(err("RECONCILIATION_FEE_HISTORY_UNAVAILABLE"));
        }
        drop(fee);
        let orders = crate::backtest_result::TranscriptOrders::capture(&self.owners.order);
        let owners = self.owners.completion_records(cuts.is_some())?;
        let account = &owners.account;
        if self.owners.next_open_model.is_some() {
            let record = &self.owners.meta["settlement_authority"];
            let mut settlement = crate::components::settlement_authority(&self.owners.config)?;
            boundary(settlement.restore_with_orders(
                record,
                &onlyalpha_settlement::digest(record),
                self.owners.order.snapshots(),
            ))?;
        }
        let (totals, differences) = crate::reconciliation::compare_commands(
            &self.owners.config,
            account,
            owners.ledger.fields(),
            &expected,
            self.owners.precision,
            boundary(self.owners.account.checkpoint_fee_commands(account))?,
        )?;
        let mut source = json!({"schema_version":1,"kind":"UNPUBLISHED_MEMORY_EXECUTION","configuration":self.configuration_fingerprint,"inputs":input_digest,"rows":count});
        if let Some(head) = broker_head {
            source["broker_source_head"] = json!(head);
        }
        if !funding_prefixes.is_empty() {
            source["funding_prefixes"] = Value::Object(funding_prefixes);
        }
        let reconciliation = json!({"schema_version":1,"source":source,"status":if differences.is_empty(){"MATCHED"}else{"MISMATCHED"},"totals":totals,"differences":differences});
        let initial = OnlyTimestamp::from_unix_nanos(initial_ns.into());
        let final_time = OnlyTimestamp::from_unix_nanos(final_ns.into());
        let mut manifest = json!({"schema_version":1,"configuration":self.configuration_fingerprint,"kernel_artifact":binding["kernel_artifact"],"input_pin":binding["input_pin"],"initial_time":initial.to_record(),"final_time":final_time.to_record()});
        manifest["inputs"] =
            Value::Array(input_hashes.iter().cloned().map(Value::String).collect());
        let make_rows = |transactions: Vec<(String, bool)>| {
            let mut facts = Vec::with_capacity(inputs.len());
            let mut trades = Vec::new();
            for (i, (input, (transaction, is_trade))) in
                inputs.iter().copied().zip(transactions).enumerate()
            {
                let mut fact = json!({"sequence":i as u64 + 1});
                fact["transaction"] = Value::String(transaction);
                fact["input"] = input.clone();
                if is_trade {
                    trades.push(fact.clone());
                }
                facts.push(fact);
            }
            (facts, trades)
        };
        // 普通回放只留下 Account 做逐笔独立复演。归因和仓位周期需要先读原组件与事实。
        let replay = |account_owner: &onlyalpha_account::Manager| {
            let performance = boundary(account_owner.performance(&initial))?.into_record();
            let points = equity_points_for_hashes(input_hashes, &performance)?;
            Ok::<_, Error>((performance, points))
        };
        self.owners.invalidate_payloads();
        let parts = self.owners.transcript_parts(
            &manifest,
            &json!({"schema_version":1,"status":"COMPLETED","reason":null}),
            &owners.position["state"],
            orders,
            source,
            reconciliation,
        );
        drop(manifest);
        let mut window = None;
        let mut cash_position_fills = Vec::new();
        let (completed_state, header, replayed, rows) = if cuts.is_none() && observations.is_none()
        {
            drop(expected);
            let account_owner = Arc::clone(&self.owners.account);
            if let Some(check) = check {
                // 逐个检查组件状态，无须组装随后即丢弃的整棵状态树。
                drop(self.owners);
                let checkpoint = owners.into_replay_checkpoint();
                let header = parts.map(|parts| parts.into_header());
                let (performance, points) = replay(&account_owner)?;
                drop(account_owner);
                let trade_count = transactions.iter().filter(|(_, trade)| *trade).count();
                let value = header?.with_counts(performance, inputs.len(), trade_count);
                if value["run"]["status"] != "COMPLETED" {
                    return Err(err("MEMORY_ECONOMIC_COMPLETION_REFUSED"));
                }
                let checkpoint = checkpoint?;
                return Ok(FinishOutput::Compared(
                    check.matches_rows(&value, inputs, &transactions)
                        && points == check.points
                        && check.checkpoint.is_none_or(|c| c == checkpoint.as_ref()),
                ));
            }
            let state = self.owners.into_completed_state(owners);
            let header = parts.map(|parts| parts.into_header());
            let replayed = replay(&account_owner)?;
            drop(account_owner);
            (state, header, replayed, make_rows(transactions))
        } else {
            let replayed = replay(&self.owners.account)?;
            let (facts, trades) = make_rows(transactions);
            window = cuts
                .map(|(start, end)| {
                    let crate::components::LedgerEvidence::Complete(ledger) = &owners.ledger else {
                        return Err(err("EXECUTION_CHECKPOINT_COMPONENTS"));
                    };
                    attribution::owner_window(start, end, &facts, &expected, account, ledger)
                })
                .transpose()?;
            if let Some(observations) = observations {
                cash_position_fills =
                    self.verified_cash_position_fills(binding, &trades, &expected, observations)?;
            }
            (
                self.owners.into_completed_state(owners),
                parts.map(|parts| parts.into_header()),
                replayed,
                (facts, trades),
            )
        };
        let (performance, equity_points) = replayed;
        let (facts, trades) = rows;
        let result = if let Some(pages) = paged {
            let mut result = header?.with_counts(performance, count, paged_trades.len());
            result["account_equity_timeline"] = result["runtime_performance"]["timeline"].clone();
            result["facts"] = pages.finish();
            result["trades"] = Value::Array(paged_trades);
            result
        } else {
            header?.assemble(performance, facts, trades).into_record()
        };
        if result["run"]["status"] != "COMPLETED" {
            return Err(err("MEMORY_ECONOMIC_COMPLETION_REFUSED"));
        }
        let (state, account_checkpoint) = completed_state?;
        let completed = CompletedWorkingState {
            expanded_state: OnceLock::new(),
            result,
            account_checkpoint,
            equity_points,
            state,
        };
        Ok(FinishOutput::Complete(Box::new(FinishedWorkingReplay {
            completed,
            attribution: window,
            cash_position_fills,
        })))
    }

    fn finish_spot(
        self,
        inputs: &[&Value],
        binding: &Value,
        initial_ns: i64,
        final_ns: i64,
        broker_head: Option<&str>,
        check: Option<ReplayCheck<'_>>,
    ) -> Result<FinishOutput, Error> {
        let minute = self.owners.config.get("minute_input_pin").is_some();
        let mut facts = Vec::with_capacity(if minute { 0 } else { inputs.len() });
        let mut hashes = Vec::with_capacity(inputs.len());
        let mut trades = Vec::new();
        for (index, &input) in inputs.iter().enumerate() {
            let sequence = index as u64 + 1;
            let time = input["time"]
                .as_i64()
                .ok_or_else(|| err("RESULT_INPUT_TIME"))?;
            let input_hash = hash(input);
            let transaction = format!("ETX-{input_hash}");
            if time < initial_ns
                || time > final_ns
                || self.owners.meta["transactions"][sequence.to_string()] != transaction
                || self.owners.meta["inputs"][text(&input["input_id"])?] != input_hash
            {
                return Err(err("MEMORY_COMPLETION_PREFIX"));
            }
            let fact = if !minute {
                json!({"sequence":sequence,"transaction":transaction,"input":input})
            } else if input["op"] == "FILL" {
                json!({"sequence":sequence,"transaction":transaction,
                "input":{"row":index,"page":index/ECONOMIC_PAGE_ROWS,"sha256":input_hash}})
            } else {
                Value::Null
            };
            hashes.push(input_hash);
            if input["op"] == "FILL" {
                let source = boundary(onlyalpha_broker::Fact::decode(&input["broker_record"]))?;
                let applied = &self.owners.meta["spot"]["fills"][source.identity()];
                if applied["digest"] != onlyalpha_broker::digest(&input["broker_record"]) {
                    return Err(err("EXECUTION_SPOT_SETTLEMENT_SOURCE"));
                }
                trades.push(fact.clone());
            }
            if !minute {
                facts.push(fact);
            }
        }
        let totals = self.owners.reconcile_spot()?;
        let mut source = json!({"schema_version":1,"kind":"UNPUBLISHED_MEMORY_EXECUTION",
            "configuration":hash(&self.owners.config),"inputs":record_array_digest(inputs.iter().copied()),"rows":inputs.len()});
        if let Some(head) = broker_head {
            fp(&json!(head))?;
            source["broker_source_head"] = json!(head);
        }
        let reconciliation = json!({"schema_version":1,"source":source,"status":"MATCHED","totals":totals,"differences":[]});
        let manifest = json!({"schema_version":1,"configuration":hash(&self.owners.config),
            "kernel_artifact":binding["kernel_artifact"],"input_pin":binding["input_pin"],
            "initial_time":OnlyTimestamp::from_unix_nanos(initial_ns.into()).to_record(),
            "final_time":OnlyTimestamp::from_unix_nanos(final_ns.into()).to_record(),
            "inputs":hashes});
        let mut performance = json!({"schema_version":1,"status":"UNAVAILABLE",
            "reason":"SPOT_PORTFOLIO_VALUATION_UNAVAILABLE","summary":null,"timeline":[]});
        let mut equity = Vec::new();
        let mut timeline = Value::Null;
        if inputs.iter().any(|input| input["op"] == "SPOT_VALUATION") {
            let initial = OnlyTimestamp::from_unix_nanos(initial_ns.into());
            let mut projection = EquityProjection::new(hashes);
            let computed = if minute {
                // 从账户独立复演的同一行生成曲线和结果页，避免刚压缩完就解压整页。
                self.owners
                    .account
                    .minute_spot_performance_with(&initial, |row| {
                        projection
                            .push(row)
                            .map_err(|error| onlyalpha_account::Error(error.0))
                    })
            } else {
                self.owners
                    .account
                    .performance(&initial)
                    .map(|value| (value, Value::Null))
            };
            match computed {
                Ok((value, pages)) => {
                    performance = value.into_record();
                    timeline = pages;
                    equity = if minute {
                        let count = performance["summary"]["valuation_count"]
                            .as_u64()
                            .and_then(|n| usize::try_from(n).ok())
                            .ok_or_else(|| err("RESULT_ACCOUNT_TIMELINE"))?;
                        if projection.points.len() != count
                            || timeline["count"] != count
                            || count == 0
                        {
                            return Err(err("RESULT_ACCOUNT_TIMELINE"));
                        }
                        if equity_number(&projection.points[0]["nav"])?
                            != equity_number(&performance["summary"]["initial_equity"])?
                        {
                            return Err(err("RESULT_ACCOUNT_SUMMARY"));
                        }
                        projection.finish(&performance)?
                    } else {
                        projection.project_flat(&performance)?
                    };
                }
                Err(error) if error.to_string() == "ACCOUNT_SPOT_EQUITY_UNAVAILABLE" => (),
                Err(error) => return Err(Error(error.to_string())),
            }
        }
        let header = self
            .owners
            .transcript_parts(
                &manifest,
                &json!({"schema_version":1,"status":"COMPLETED","reason":null}),
                &self.owners.position.state(),
                crate::backtest_result::TranscriptOrders::Record(
                    boundary(self.owners.order.checkpoint_record())?.0,
                ),
                source,
                reconciliation,
            )?
            .into_header();
        drop(manifest);
        let result = if minute {
            let mut value = header.with_counts(performance, inputs.len(), trades.len());
            value["account_equity_timeline"] = timeline;
            value["facts"] = page_reference("execution_facts.inputs", inputs);
            value["trades"] = Value::Array(trades);
            value
        } else {
            header.assemble(performance, facts, trades).into_record()
        };
        if result["run"]["status"] != "COMPLETED" {
            return Err(err("MEMORY_ECONOMIC_COMPLETION_REFUSED"));
        }
        let account_checkpoint = if minute {
            Arc::new(boundary(self.owners.account.minute_spot_checkpoint())?)
        } else {
            boundary(self.owners.account.checkpoint_record())?.0
        };
        if let Some(check) = check {
            return Ok(FinishOutput::Compared(
                result == *check.result
                    && equity == check.points
                    && check
                        .checkpoint
                        .is_none_or(|original| original == account_checkpoint.as_ref()),
            ));
        }
        Ok(FinishOutput::Complete(Box::new(FinishedWorkingReplay {
            completed: CompletedWorkingState {
                expanded_state: OnceLock::new(),
                result,
                account_checkpoint,
                equity_points: equity,
                state: self.owners.into_state_data(),
            },
            attribution: None,
            cash_position_fills: Vec::new(),
        })))
    }
}
// Project the Account owner's actual complete timeline once. This is the same
// prefix/high-water/drawdown relation used by the existing result reader, with
// Account's own drawdown reducer and final summary as the numerical authority.
pub(crate) fn equity_points_for_hashes(
    hashes: impl IntoIterator<Item = String>,
    performance: &Value,
) -> Result<Vec<Value>, Error> {
    EquityProjection::new(hashes).project_flat(performance)
}

fn equity_number(v: &Value) -> Result<OnlyDecimal, Error> {
    boundary(
        v.as_str()
            .ok_or_else(|| err("RESULT_ACCOUNT_DECIMAL"))?
            .parse(),
    )
}

// 只保留交付所需的曲线和当前归因前缀。完整账户快照由账户所有者分页持有。
struct EquityProjection {
    causes: BTreeMap<String, u64>,
    peak: Option<OnlyDecimal>,
    maximum: Option<OnlyDecimal>,
    previous: u64,
    points: Vec<Value>,
}

impl EquityProjection {
    fn new(hashes: impl IntoIterator<Item = String>) -> Self {
        Self {
            causes: hashes
                .into_iter()
                .enumerate()
                .map(|(i, hash)| (hash, i as u64 + 1))
                .collect(),
            peak: None,
            maximum: None,
            previous: 0,
            points: Vec::new(),
        }
    }

    fn project_flat(mut self, performance: &Value) -> Result<Vec<Value>, Error> {
        let rows = performance["timeline"]
            .as_array()
            .filter(|rows| !rows.is_empty())
            .ok_or_else(|| err("RESULT_ACCOUNT_TIMELINE"))?;
        self.peak = Some(equity_number(&performance["summary"]["initial_equity"])?);
        for point in rows {
            self.push(point)?;
        }
        self.finish(performance)
    }

    fn push(&mut self, point: &Value) -> Result<(), Error> {
        let prefix = if self.points.is_empty() {
            if point["source"] != "ACCOUNT_CREATED" {
                return Err(err("RESULT_ACCOUNT_GENESIS"));
            }
            0
        } else {
            *self
                .causes
                .get(
                    point["provenance"]["upstream_cause"]
                        .as_str()
                        .ok_or_else(|| err("RESULT_ACCOUNT_CAUSE"))?,
                )
                .ok_or_else(|| err("RESULT_ACCOUNT_CAUSE"))?
        };
        if prefix < self.previous {
            return Err(err("RESULT_ACCOUNT_PREFIX"));
        }
        self.previous = prefix;
        let nav = equity_number(&point["snapshot"]["equity"])?;
        let peak = self.peak.get_or_insert_with(|| nav.clone());
        if nav > *peak {
            *peak = nav.clone();
        }
        let drawdown = boundary(onlyalpha_account::equity_drawdown(&nav, peak))?;
        if let Some(d) = &drawdown
            && self.maximum.as_ref().is_none_or(|m| d < m)
        {
            self.maximum = Some(d.clone());
        }
        self.points.push(json!({"execution_prefix":prefix,"account_sequence":point["account_sequence"],"nav":nav.to_string(),"high_water_mark":peak.to_string(),"drawdown":drawdown.map(|d|d.to_string())}));
        Ok(())
    }

    fn finish(self, performance: &Value) -> Result<Vec<Value>, Error> {
        let summary = &performance["summary"];
        let expected = if summary["maximum_drawdown"].is_null() {
            None
        } else {
            Some(equity_number(&summary["maximum_drawdown"])?)
        };
        let last = self
            .points
            .last()
            .ok_or_else(|| err("RESULT_ACCOUNT_TIMELINE"))?;
        if self.maximum != expected
            || equity_number(&last["nav"])? != equity_number(&summary["final_equity"])?
        {
            return Err(err("RESULT_ACCOUNT_SUMMARY"));
        }
        Ok(self.points)
    }
}

#[cfg(test)]
#[path = "tests/working_state_tests.rs"]
mod tests;
