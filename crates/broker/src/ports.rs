use crate::{BrokerCommand, CommandState, Error, Fact, OrderView, Scope, Snapshot, model::*};
use serde_json::{Value, json};
use std::collections::BTreeSet;
/// Owning Runtime reader. Implementations MUST read committed Ready records and validate exact
/// scope/request/application relations and current dispatch eligibility. Historical Ready intent
/// is insufficient after dispatch, UNKNOWN/reconciliation or a terminal transition. Cancel must
/// bind the current pending request's complete canonical payload, including reason/metadata.
/// A matching caller-supplied digest is not this authority.
/// An unavailable or non-Ready proof returns Err/None, never a synthetic success.
pub trait RuntimeReader {
    fn ready_intent(&self, command: &BrokerCommand) -> Result<ReadyIntent, Error>;
    fn application_receipt(&self, fact: &Fact) -> Result<Option<ApplicationReceipt>, Error>;
    fn order_view(&self, command: &BrokerCommand) -> Result<Option<OrderView>, Error>;
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadyIntent {
    pub(crate) command: BrokerCommand,
    pub(crate) transaction: String,
    pub(crate) payload_hash: String,
    admitted_at: Option<Value>,
}
impl ReadyIntent {
    pub fn new(
        command: BrokerCommand,
        transaction: String,
        payload_hash: String,
    ) -> Result<Self, Error> {
        id(&json!(transaction))?;
        fp(&json!(payload_hash))?;
        Ok(Self {
            command,
            transaction,
            payload_hash,
            admitted_at: None,
        })
    }
    /// 显式模拟来源使用 Runtime 原 Ready 准入时刻，未绑定的原格式不新增字段。
    pub fn at_admission(mut self, at: &Value) -> Result<Self, Error> {
        integer(at, false)?;
        self.admitted_at = Some(at.clone());
        Ok(self)
    }
    pub fn admitted_at(&self) -> Option<&Value> {
        self.admitted_at.as_ref()
    }
    pub fn record(&self) -> Value {
        json!({"command":self.command.record(),"transaction":self.transaction,"payload_hash":self.payload_hash})
    }
    pub(crate) fn decode(v: &Value) -> Result<Self, Error> {
        row(v, &["command", "transaction", "payload_hash"])?;
        Self::new(
            BrokerCommand::decode(&v["command"])?,
            text(&v["transaction"])?.into(),
            text(&v["payload_hash"])?.into(),
        )
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApplicationStatus {
    Applied,
    Duplicate,
}
/// A relation read from the owning Runtime, not an acknowledgement by update ID alone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApplicationReceipt {
    pub(crate) scope: Scope,
    pub(crate) identity: String,
    pub(crate) fingerprint: String,
    pub(crate) transaction: String,
    pub(crate) payload_hash: String,
    pub(crate) status: ApplicationStatus,
}
impl ApplicationReceipt {
    pub fn new(
        fact: &Fact,
        transaction: String,
        payload_hash: String,
        status: ApplicationStatus,
    ) -> Result<Self, Error> {
        id(&json!(transaction))?;
        fp(&json!(payload_hash))?;
        Ok(Self {
            scope: fact.scope(),
            identity: fact.identity().into(),
            fingerprint: fact.fingerprint().into(),
            transaction,
            payload_hash,
            status,
        })
    }
    pub fn transaction(&self) -> &str {
        &self.transaction
    }

    pub fn payload_fingerprint(&self) -> &str {
        &self.payload_hash
    }

    pub fn matches(&self, f: &Fact) -> bool {
        self.scope == f.scope()
            && self.identity == f.identity()
            && self.fingerprint == f.fingerprint()
    }
    pub(crate) fn record(&self) -> Value {
        json!({"scope":self.scope.record(),"identity":self.identity,"fingerprint":self.fingerprint,"transaction":self.transaction,"payload_hash":self.payload_hash,"status":if self.status==ApplicationStatus::Applied{"APPLIED"}else{"DUPLICATE"}})
    }
    pub(crate) fn decode(v: &Value) -> Result<Self, Error> {
        row(
            v,
            &[
                "scope",
                "identity",
                "fingerprint",
                "transaction",
                "payload_hash",
                "status",
            ],
        )?;
        let status = match text(&v["status"])? {
            "APPLIED" => ApplicationStatus::Applied,
            "DUPLICATE" => ApplicationStatus::Duplicate,
            _ => return Err(err("BROKER_RECEIPT_STATUS")),
        };
        id(&v["identity"])?;
        id(&v["transaction"])?;
        fp(&v["fingerprint"])?;
        fp(&v["payload_hash"])?;
        Ok(Self {
            scope: Scope::decode(&v["scope"])?,
            identity: text(&v["identity"])?.into(),
            fingerprint: text(&v["fingerprint"])?.into(),
            transaction: text(&v["transaction"])?.into(),
            payload_hash: text(&v["payload_hash"])?.into(),
            status,
        })
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DispatchResult {
    Received,
    Rejected,
    Unknown,
}

/// Exact venue observation used for a confirmed externally driven RESULT.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExternalResultEvidence {
    sequence: u64,
    sha256: String,
    request: u32,
}

impl ExternalResultEvidence {
    pub fn new(sequence: u64, sha256: String, request: u32) -> Result<Self, Error> {
        if sequence == 0 {
            return Err(err("BROKER_RESULT_EVIDENCE"));
        }
        fp(&json!(sha256))?;
        Ok(Self {
            sequence,
            sha256,
            request,
        })
    }
    pub fn sequence(&self) -> u64 {
        self.sequence
    }
    pub fn sha256(&self) -> &str {
        &self.sha256
    }
    pub fn request(&self) -> u32 {
        self.request
    }
    pub(crate) fn record(&self) -> Value {
        json!({"sequence": self.sequence, "sha256": self.sha256, "request": self.request})
    }
    pub(crate) fn decode(value: &Value) -> Result<Self, Error> {
        row(value, &["sequence", "sha256", "request"])?;
        Self::new(
            value["sequence"]
                .as_u64()
                .ok_or_else(|| err("BROKER_RESULT_EVIDENCE"))?,
            text(&value["sha256"])?.to_owned(),
            value["request"]
                .as_u64()
                .and_then(|id| u32::try_from(id).ok())
                .ok_or_else(|| err("BROKER_RESULT_EVIDENCE"))?,
        )
    }
}
/// External adapters must declare unsupported capabilities before dispatch. Once entered, errors
/// are UNKNOWN; Received is only command receipt, never an Accepted/Cancelled trading fact.
pub trait TradingPort {
    /// 在原 DISPATCHED 持久化前检查实际场所是否能接纳此原命令；返回错误未产生派发。
    fn check_dispatch(&self, _intent: &ReadyIntent) -> Result<(), Error> {
        Ok(())
    }

    fn capabilities(&self) -> Capabilities;
    fn dispatch(&mut self, command: &BrokerCommand) -> Result<DispatchResult, Error>;
    /// Read-only observation of the actual appended dispatch, never permission
    /// manufactured by an adapter. Existing external ports retain their behavior.
    fn dispatch_observed(
        &mut self,
        command: &BrokerCommand,
        _original: &DispatchObservation,
    ) -> Result<DispatchResult, Error> {
        self.dispatch(command)
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Capabilities(BTreeSet<String>);
impl Capabilities {
    pub fn new(names: &[&str]) -> Result<Self, Error> {
        let allowed = [
            "CONNECT",
            "AUTHENTICATE",
            "SUBMIT_ORDER",
            "CANCEL_ORDER",
            "QUERY_ACCOUNT",
            "QUERY_BALANCES",
            "QUERY_POSITIONS",
            "QUERY_OPEN_ORDERS",
            "QUERY_ORDERS",
            "QUERY_TRADES",
            "QUERY_FEE_EVIDENCE",
            "PUSH_ORDER_UPDATES",
            "PUSH_TRADE_UPDATES",
            "PUSH_ACCOUNT_UPDATES",
            "PUSH_POSITION_UPDATES",
            "MARKET_ORDER",
            "LIMIT_ORDER",
            "PARTIAL_FILL",
        ];
        if names.iter().any(|n| !allowed.contains(n)) {
            return Err(err("BROKER_CAPABILITY"));
        }
        let set = names.iter().map(|s| s.to_string()).collect::<BTreeSet<_>>();
        if set.len() != names.len() {
            return Err(err("BROKER_CAPABILITY_DUPLICATE"));
        }
        Ok(Self(set))
    }
    pub fn contains(&self, name: &str) -> bool {
        self.0.contains(name)
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Connection {
    Disconnected,
    Connecting,
    Connected,
    Authenticating,
    Ready,
    Reconnecting,
    Failed,
}
pub trait ConnectionPort {
    fn connect(&mut self) -> Result<Connection, Error>;
    fn authenticate(&mut self) -> Result<Connection, Error>;
    fn disconnect(&mut self) -> Result<(), Error>;
}
/// Query records are validated normalized Broker records, never mutable manager handles.
pub trait AccountPort {
    fn account(&self, scope: &Scope) -> Result<Snapshot, Error>;
    fn balances(&self, scope: &Scope) -> Result<Vec<Snapshot>, Error>;
}
pub trait PositionPort {
    fn positions(&self, scope: &Scope) -> Result<Vec<Snapshot>, Error>;
}
pub trait OrderQueryPort {
    fn orders(&self, scope: &Scope, open_only: bool) -> Result<Vec<OrderView>, Error>;
}
pub trait TradeQueryPort {
    fn trades(&self, scope: &Scope, since_sequence: Option<u64>) -> Result<Vec<Fact>, Error>;
}
pub trait FeeEvidencePort {
    fn fee_evidence(&self, scope: &Scope, order: &str) -> Result<Vec<Value>, Error>;
}
pub fn fee_evidence_port<'a>(
    capabilities: &Capabilities,
    port: Option<&'a dyn FeeEvidencePort>,
) -> Result<&'a dyn FeeEvidencePort, Error> {
    if !capabilities.contains("QUERY_FEE_EVIDENCE") {
        return Err(err("BROKER_UNSUPPORTED_CAPABILITY"));
    }
    port.ok_or_else(|| err("BROKER_CAPABILITY_PORT_MISSING"))
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Presence {
    Present,
    AbsentProven,
    Inconclusive,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Discovery {
    pub(crate) command: BrokerCommand,
    pub(crate) proof: String,
    pub(crate) as_of: u64,
    pub(crate) presence: Presence,
    pub(crate) economic_through: Option<bigdecimal::num_bigint::BigInt>,
    pub(crate) view: Option<OrderView>,
    pub(crate) facts: Vec<Fact>,
}
impl Discovery {
    pub fn new(
        command: BrokerCommand,
        proof: String,
        as_of: u64,
        presence: Presence,
        view: Option<OrderView>,
        facts: Vec<Fact>,
    ) -> Result<Self, Error> {
        id(&json!(proof))?;
        if as_of == 0 {
            return Err(err("BROKER_DISCOVERY_WATERMARK"));
        }
        if (presence == Presence::Present) != view.is_some()
            || (presence != Presence::Present && !facts.is_empty())
            || view.as_ref().is_some_and(|v| !v.matches(&command))
        {
            return Err(err("BROKER_DISCOVERY_VIEW"));
        }
        let mut seen = BTreeSet::new();
        for f in &facts {
            if f.scope() != *command.scope()
                || f.order() != Some(command.order())
                || !seen.insert(f.identity())
            {
                return Err(err("BROKER_DISCOVERY_FACT_SCOPE"));
            }
            if let Some(v) = &view {
                let venue = if f.value["kind"] == "TRADE" {
                    &f.value["payload"]["fill"]["venue_order_id"]["value"]
                } else {
                    &f.value["payload"]["venue"]
                };
                if !venue.is_null() && *venue != v.record()["venue"] {
                    return Err(err("BROKER_DISCOVERY_VENUE"));
                }
            }
        }
        Ok(Self {
            command,
            proof,
            as_of,
            economic_through: None,
            presence,
            view,
            facts,
        })
    }
    /// 由实际场所查询声明此单经济时间前缀完整，普通 provider sequence 单独保留。
    pub fn with_economic_through(
        mut self,
        at: impl Into<bigdecimal::num_bigint::BigInt>,
    ) -> Result<Self, Error> {
        let at: bigdecimal::num_bigint::BigInt = at.into();
        if at.to_string().len() > 4096 {
            return Err(err("BROKER_DISCOVERY_ECONOMIC_TIME"));
        }
        // 已观察较新的事实不妨碍较早的封闭前缀；两者不是同一个水位。
        self.economic_through = Some(at);
        Ok(self)
    }
    /// 查询父行的数据。事实由原序保存在独立子行。
    pub fn header(&self) -> Value {
        let mut r = json!({"command":self.command.record(),"proof":self.proof,"as_of":self.as_of,"presence":match self.presence{Presence::Present=>"PRESENT",Presence::AbsentProven=>"ABSENT_PROVEN",Presence::Inconclusive=>"INCONCLUSIVE"},"view":self.view.as_ref().map(OrderView::record)});
        if let Some(n) = &self.economic_through {
            r["economic_through_ns"] =
                Value::Number(n.to_string().parse().expect("integer spelling"));
        }
        r
    }
    pub fn facts(&self) -> &[Fact] {
        &self.facts
    }
    pub fn record(&self) -> Value {
        let mut r = self.header();
        r["facts"] = Value::Array(self.facts.iter().map(Fact::record).collect());
        r
    }
    /// 被动协议数据。原来源查询由绑定宿主单独验证。
    pub fn decode(v: &Value) -> Result<Self, Error> {
        let mut keys = vec!["command", "proof", "as_of", "presence", "view", "facts"];
        if v.get("economic_through_ns").is_some() {
            keys.push("economic_through_ns");
        }
        row(v, &keys)?;
        let presence = match text(&v["presence"])? {
            "PRESENT" => Presence::Present,
            "ABSENT_PROVEN" => Presence::AbsentProven,
            "INCONCLUSIVE" => Presence::Inconclusive,
            _ => return Err(err("BROKER_PRESENCE")),
        };
        let view = if v["view"].is_null() {
            None
        } else {
            Some(OrderView::decode(&v["view"])?)
        };
        let discovery = Self::new(
            BrokerCommand::decode(&v["command"])?,
            text(&v["proof"])?.into(),
            v["as_of"]
                .as_u64()
                .ok_or_else(|| err("BROKER_DISCOVERY_WATERMARK"))?,
            presence,
            view,
            v["facts"]
                .as_array()
                .ok_or_else(|| err("BROKER_FACTS"))?
                .iter()
                .map(Fact::decode)
                .collect::<Result<_, _>>()?,
        )?;
        if v.get("economic_through_ns").is_some() {
            discovery.with_economic_through(integer(&v["economic_through_ns"], false)?)
        } else {
            Ok(discovery)
        }
    }
}
/// Provider-owned discovery must prove absence, bind client identity across sessions, and return
/// the complete missing observations at the provider query cut. Optional economic_through is a
/// separate closed economic prefix and may precede already observed facts. Inconclusive queries
/// never prove absence.
pub trait DiscoveryPort {
    fn discover(&mut self, command: &BrokerCommand) -> Result<Discovery, Error>;
}

/// Immutable association committed in a WASM command's INTENT before DISPATCHED.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExternalDispatchBinding {
    artifact: String,
    verifier: String,
    configuration: String,
    installation: String,
}

impl ExternalDispatchBinding {
    pub(crate) fn installation(&self) -> &str {
        &self.installation
    }

    pub fn new(
        artifact: String,
        verifier: String,
        configuration: String,
        installation: String,
    ) -> Result<Self, Error> {
        let binding = Self {
            artifact,
            verifier,
            configuration,
            installation,
        };
        for digest in [
            &binding.artifact,
            &binding.verifier,
            &binding.configuration,
            &binding.installation,
        ] {
            fp(&json!(digest))?;
        }
        Ok(binding)
    }

    pub(crate) fn record(&self) -> Value {
        json!({"artifact": self.artifact, "verifier": self.verifier,
            "configuration": self.configuration, "installation": self.installation})
    }

    pub(crate) fn decode(value: &Value) -> Result<Self, Error> {
        row(
            value,
            &["artifact", "verifier", "configuration", "installation"],
        )?;
        Self::new(
            text(&value["artifact"])?.into(),
            text(&value["verifier"])?.into(),
            text(&value["configuration"])?.into(),
            text(&value["installation"])?.into(),
        )
    }
}

/// Read-only evidence of an actual DISPATCHED record. It carries no send capability.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DispatchObservation {
    pub(crate) command: BrokerCommand,
    pub(crate) record: crate::Record,
    pub(crate) admitted_at: Option<Value>,
    pub(crate) binding: Option<Box<ExternalDispatchBinding>>,
}
impl DispatchObservation {
    pub fn command(&self) -> &BrokerCommand {
        &self.command
    }
    pub fn record(&self) -> Value {
        self.record.record()
    }
    pub fn admitted_at(&self) -> Option<&Value> {
        self.admitted_at.as_ref()
    }
    pub fn binding(&self) -> Option<&ExternalDispatchBinding> {
        self.binding.as_deref()
    }
    pub fn sequence(&self) -> u64 {
        self.record.sequence()
    }
    pub fn fingerprint(&self) -> &str {
        self.record.fingerprint()
    }
}

/// Created only by a confirmed new append. Reading or recovering a journal cannot mint it.
pub struct FreshExternalDispatch(pub(crate) DispatchObservation);

impl FreshExternalDispatch {
    pub fn observation(&self) -> &DispatchObservation {
        &self.0
    }
}

pub enum ExternalDispatchStart {
    Started(FreshExternalDispatch),
    Existing(CommandState),
}
/// Finite BACKTEST calculation input. It cannot be supplied as RuntimeReader
/// and is never returned as a durable Ready token to an external caller.
#[derive(Clone)]
pub struct SimulationIntent(pub(crate) ReadyIntent);
impl SimulationIntent {
    pub fn new(
        command: BrokerCommand,
        transaction: String,
        payload: String,
        at: &Value,
    ) -> Result<Self, Error> {
        if command.scope().record()["runtime_kind"] != "BACKTEST" {
            return Err(err("FINITE_BACKTEST_REQUIRED"));
        }
        Ok(Self(
            ReadyIntent::new(command, transaction, payload)?.at_admission(at)?,
        ))
    }
}
pub trait FiniteRuntimeReader {
    fn simulation_intent(&self, command: &BrokerCommand) -> Result<SimulationIntent, Error>;
    /// Read the immutable admission or cancellation that established an original
    /// simulated command. Runtime owners with separate readiness checks must
    /// override this method and read the historical application.
    fn simulation_replay_intent(&self, command: &BrokerCommand) -> Result<SimulationIntent, Error> {
        self.simulation_intent(command)
    }
    fn simulation_receipt(&self, fact: &Fact) -> Result<Option<ApplicationReceipt>, Error>;
    fn simulation_order(&self, command: &BrokerCommand) -> Result<Option<OrderView>, Error>;
}
