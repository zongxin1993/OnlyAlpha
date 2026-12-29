use crate::{model::*, ports::*};
use onlyalpha_domain::execution_history::{HistoryError, ReceiptIndex};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};
/// The sole append capability is constructed after validation of the current owning prefix.
/// Decoding a Record does not grant this capability.
/// ```compile_fail
/// use onlyalpha_broker::AppendIntent;
/// let forged = AppendIntent { value: serde_json::json!({}) };
/// ```
pub struct AppendIntent {
    value: Value,
    admitted_at: Option<Value>,
}
impl AppendIntent {
    /// 来源绑定介质单独保存原 Runtime 准入时刻，原协议 record 及其预算保持原格式。
    pub fn admitted_at(&self) -> Option<&Value> {
        self.admitted_at.as_ref()
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record(Value);
pub(crate) const GENESIS_HEAD: &str =
    "0000000000000000000000000000000000000000000000000000000000000000";
const FINITE_MEMORY_LIMIT: usize = 128 * 1024 * 1024;
impl Record {
    pub fn new(intent: &AppendIntent) -> Self {
        Self(intent.value.clone())
    }
    pub fn record(&self) -> Value {
        self.0.clone()
    }
    pub(crate) fn sequence(&self) -> u64 {
        self.0["sequence"].as_u64().expect("validated sequence")
    }
    pub(crate) fn fingerprint(&self) -> &str {
        self.0["hash"].as_str().expect("validated hash")
    }
    pub fn decode(v: &Value) -> Result<Self, Error> {
        Self::validate(v)?;
        Ok(Self(v.clone()))
    }
    pub(crate) fn verify_hash(v: &Value) -> Result<(), Error> {
        Self::validate(v)?;
        let body = onlyalpha_json::compact_without_root_member(v, "hash")
            .map_err(|_| err("BROKER_JOURNAL_CHAIN"))?;
        if v["hash"] != sha(&body) {
            return Err(err("BROKER_JOURNAL_CHAIN"));
        }
        Ok(())
    }
    fn validate(v: &Value) -> Result<(), Error> {
        row(
            v,
            &[
                "schema_version",
                "sequence",
                "previous",
                "scope",
                "event",
                "hash",
            ],
        )?;
        if v["schema_version"] != 1 || v["sequence"].as_u64().is_none_or(|n| n == 0) {
            return Err(err("BROKER_RECORD"));
        }
        Scope::decode(&v["scope"])?;
        fp(&v["previous"])?;
        fp(&v["hash"])?;
        bounded(v)?;
        Ok(())
    }
}

fn apply_record(
    state: &mut State,
    scope: &Scope,
    capacity: usize,
    sequence: u64,
    previous: &str,
    value: &Value,
) -> Result<(), Error> {
    Record::verify_hash(value)?;
    if value["sequence"] != sequence
        || value["scope"] != scope.record()
        || value["previous"] != previous
    {
        return Err(err("BROKER_JOURNAL_CHAIN"));
    }
    let command = prepare_event(state, scope, &value["event"], capacity, sequence)?;
    state.install_command(command);
    Ok(())
}

// 逐条借用已解析的有限日志，沿用恢复入口的协议状态机和原件校验。
pub(crate) fn verify_next_open_journal(
    scope: &Scope,
    records: &[Value],
    summary: &Value,
) -> Result<(), Error> {
    let mut state = State::default();
    let mut previous = GENESIS_HEAD;
    let mut bytes = 0usize;
    for (index, record) in records.iter().enumerate() {
        apply_record(
            &mut state,
            scope,
            65536,
            (index + 1) as u64,
            previous,
            record,
        )?;
        previous = fp(&record["hash"])?;
        bytes = bytes
            .checked_add(onlyalpha_json::compact_len(record))
            .ok_or_else(|| err("BROKER_MEMORY_BUDGET"))?;
    }
    if !state.pending.is_empty()
        || summary
            != &json!({"scope":scope.record(),"events":records.len(),"head":previous,"bytes":bytes})
    {
        return Err(err("BROKER_NEXT_OPEN_SUMMARY"));
    }
    Ok(())
}

/// A serialized, scoped owning journal. Append is atomic, contiguous, immutable and queryable.
/// Drivers must retain the exact record and reject changed payloads/sequence aliases. Err may
/// mean committed: callers reload; they never mint another command identity to bypass uncertainty.
pub trait Journal {
    fn records(&self) -> Result<Vec<Record>, Error>;
    fn append(&mut self, intent: &AppendIntent) -> Result<(), Error>;

    /// Compare the owning, committed head without replay or a blocking read. The caller holds
    /// the same ordering as head updates through the actual transport handoff.
    fn matches_current_head(&self, _: &JournalPrefix) -> Result<bool, Error> {
        Err(err("BROKER_CURRENT_HEAD_UNAVAILABLE"))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JournalPrefix {
    sequence: u64,
    fingerprint: Box<str>,
}

pub struct CheckedExternalDispatch {
    prefix: JournalPrefix,
    original: DispatchObservation,
}

impl JournalPrefix {
    pub fn sequence(&self) -> u64 {
        self.sequence
    }
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    pub fn matches_last_record(&self, last: Option<&Record>) -> bool {
        last.map_or(self.sequence == 0, |record| {
            record.sequence() == self.sequence && record.fingerprint() == self.fingerprint()
        })
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandState {
    Durable,
    Unknown,
    Known,
    Reconciling,
    Resolved,
}
#[derive(Clone, Debug)]
struct Entry {
    intent: ReadyIntent,
    binding: Option<ExternalDispatchBinding>,
    state: CommandState,
    result_recorded: bool,
    external_result: Option<ExternalResultEvidence>,
    discovery: Option<Discovery>,
    discovery_evidence: Option<Arc<ExternalFactEvidence>>,
    resolution_evidence: Option<Arc<ExternalFactEvidence>>,
}
#[derive(Clone, PartialEq, Eq)]
struct JournalObservation {
    first: Fact,
    first_sequence: u64,
    external: Option<Arc<ExternalFactEvidence>>,
}

/// The exact owning observation prefix entries checked before publishing venue facts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExternalFactEvidence {
    binding: String,
    receipts: Vec<(u64, String)>,
}

impl ExternalFactEvidence {
    pub fn new(binding: String, receipts: Vec<(u64, String)>) -> Result<Self, Error> {
        fp(&json!(binding))?;
        if receipts.is_empty()
            || receipts[0].0 == 0
            || receipts.windows(2).any(|pair| pair[0].0 >= pair[1].0)
        {
            return Err(err("BROKER_EXTERNAL_OBSERVATION_ORDER"));
        }
        for (_, digest) in &receipts {
            fp(&json!(digest))?;
        }
        Ok(Self { binding, receipts })
    }

    pub fn binding(&self) -> &str {
        &self.binding
    }

    pub fn receipts(&self) -> &[(u64, String)] {
        &self.receipts
    }

    fn record(&self) -> Value {
        json!({"binding": self.binding, "receipts": self.receipts})
    }

    fn decode(value: &Value) -> Result<Self, Error> {
        row(value, &["binding", "receipts"])?;
        let receipts = serde_json::from_value(value["receipts"].clone())
            .map_err(|_| err("BROKER_EXTERNAL_OBSERVATION_RELATION"))?;
        Self::new(text(&value["binding"])?.to_owned(), receipts)
    }
}

// 候选只在写入时复制对应索引的页目录。重复、冲突和首次出现序号仍由协议判断。
type Bindings<V> = Arc<ReceiptIndex<String, V>>;

fn bind<V: Clone + Eq>(
    index: &mut Bindings<V>,
    key: String,
    value: V,
    conflict: &str,
) -> Result<(), Error> {
    Arc::make_mut(index)
        .bind(key, value)
        .map_err(|error| match error {
            HistoryError::InvalidRecord => err(conflict),
            HistoryError::Allocation | HistoryError::Sequence => err("BROKER_MEMORY_BUDGET"),
        })
}

// 只由已核实的命令变更维护，不作为派发或恢复凭证。
#[derive(Clone, Default)]
struct CommandIndex {
    requests: std::collections::BTreeSet<Vec<u8>>,
    order_by_client: BTreeMap<String, String>,
    client_by_order: BTreeMap<String, String>,
    cancelling: std::collections::BTreeSet<String>,
    uncertain: std::collections::BTreeSet<String>,
}

impl CommandIndex {
    // 两种请求均已按契约解码并核对重编码结果，按完整规范标识比较。
    fn request_key(command: &BrokerCommand) -> Vec<u8> {
        onlyalpha_json::compact_bytes(&command.value["request"]["request_id"])
    }

    fn conflicts(&self, command: &BrokerCommand) -> bool {
        let client = command.client();
        let order = command.order();
        self.order_by_client
            .get(client)
            .is_some_and(|old| old != order)
            || self.requests.contains(&Self::request_key(command))
            || self.client_by_order.get(order).is_some_and(|old| {
                old != client
                    || command.operation() == Operation::Submit
                    || self.cancelling.contains(order)
            })
    }

    fn observe(&mut self, entry: &Entry) {
        let c = &entry.intent.command;
        if entry.state == CommandState::Durable {
            self.requests.insert(Self::request_key(c));
            self.order_by_client
                .insert(c.client().into(), c.order().into());
            self.client_by_order
                .insert(c.order().into(), c.client().into());
            if c.operation() == Operation::Cancel {
                self.cancelling.insert(c.order().into());
            }
        } else if entry.state == CommandState::Resolved && c.operation() == Operation::Cancel {
            self.cancelling.remove(c.order());
        }
        if matches!(
            entry.state,
            CommandState::Unknown | CommandState::Reconciling
        ) {
            self.uncertain.insert(c.id().into());
        } else {
            self.uncertain.remove(c.id());
        }
    }
}

#[derive(Clone, Default)]
struct State {
    commands: Arc<BTreeMap<Arc<str>, Arc<Entry>>>,
    command_index: Arc<CommandIndex>,
    // Only a validated DISPATCHED event can populate this index. It is
    // rebuilt from the same ordered journal on recovery and finite replay.
    submitted: Bindings<(u64, String)>,
    pending: Vec<Fact>,
    seen: Bindings<JournalObservation>,
    trade_receipts: Bindings<ApplicationReceipt>,
    venues: Bindings<String>,
    order_venues: Bindings<(String, u64)>,
    trades: Bindings<String>,
    conflict: bool,
    unscoped_conflict: bool,
    conflicted_orders: std::collections::BTreeSet<String>,
    conflicted_identities: std::collections::BTreeSet<String>,
    ambiguous_orders: std::collections::BTreeSet<String>,
}
impl State {
    fn install_command(&mut self, change: Option<Arc<Entry>>) {
        if let Some(entry) = change {
            Arc::make_mut(&mut self.command_index).observe(&entry);
            Arc::make_mut(&mut self.commands).insert(entry.intent.command.id().into(), entry);
        }
    }

    fn order_conflict(&self, order: Option<&str>) -> bool {
        self.unscoped_conflict || order.is_some_and(|order| self.conflicted_orders.contains(order))
    }
    fn observation_conflict(&self, identity: &str, order: Option<&str>) -> bool {
        self.unscoped_conflict
            || self.conflicted_identities.contains(identity)
            || order.is_some_and(|order| self.ambiguous_orders.contains(order))
    }
}

#[derive(Default)]
struct PendingCounts {
    economic: usize,
    spot_fee: usize,
}
impl PendingCounts {
    fn new(facts: &[Fact]) -> Self {
        let mut counts = Self::default();
        for fact in facts {
            *counts.slot(fact) += 1;
        }
        counts
    }

    fn slot(&mut self, fact: &Fact) -> &mut usize {
        if fact.value["kind"] == "SPOT_FEE" {
            &mut self.spot_fee
        } else {
            &mut self.economic
        }
    }

    fn try_add(&mut self, fact: &Fact, capacity: usize) -> bool {
        let pending = self.slot(fact);
        if *pending == capacity {
            return false;
        }
        *pending += 1;
        true
    }
}

fn order_binding_venue(fact: &Fact) -> Option<&str> {
    let payload = &fact.value["payload"];
    match fact.value["kind"].as_str() {
        Some("TRADE") => payload["fill"]["venue_order_id"]["value"].as_str(),
        // A supplemental fee's venue is an association to verify against its fill.
        Some("SPOT_FEE") => None,
        _ => payload["venue"].as_str(),
    }
}

fn add_facts(
    state: &mut State,
    scope: &Scope,
    facts: &[Fact],
    capacity: usize,
    sequence: u64,
    external: Option<Arc<ExternalFactEvidence>>,
) -> Result<(), Error> {
    let mut pending = PendingCounts::new(&state.pending);
    for f in facts {
        if f.scope() != *scope {
            return Err(err("BROKER_FACT_SCOPE"));
        }
        if observation_conflict(state, f).is_some() {
            return Err(err("BROKER_FACT_CONFLICT"));
        }
        if let Some(order) = f.order() {
            if let Some(venue) = order_binding_venue(f)
                && state.order_venues.get(order).is_none()
            {
                bind(
                    &mut state.venues,
                    venue.into(),
                    order.into(),
                    "BROKER_FACT_CONFLICT",
                )?;
                bind(
                    &mut state.order_venues,
                    order.into(),
                    (venue.into(), sequence),
                    "BROKER_FACT_CONFLICT",
                )?;
            }
            if f.value["kind"] == "TRADE" {
                let fill = &f.value["payload"]["fill"];
                for (field, prefix) in [("trade_id", "TRADE"), ("venue_trade_id", "VENUE_TRADE")] {
                    if let Some(trade) = fill[field]["value"].as_str() {
                        let key = format!("{prefix}:{trade}");
                        if state.trades.get(&key).is_none() {
                            bind(&mut state.trades, key, order.into(), "BROKER_FACT_CONFLICT")?;
                        }
                    }
                }
            }
        }
        if state.seen.get(f.identity()).is_some() {
            continue;
        }
        if !pending.try_add(f, capacity) {
            return Err(err("BROKER_INBOUND_OVERFLOW"));
        }
        bind(
            &mut state.seen,
            f.identity().into(),
            JournalObservation {
                first: f.clone(),
                first_sequence: sequence,
                external: external.clone(),
            },
            "BROKER_FACT_CONFLICT",
        )?;
        state.pending.push(f.clone());
    }
    Ok(())
}

enum ObservationConflict<'a> {
    Identity(Option<&'a str>),
    OrderBinding(&'a str),
}

fn observation_conflict<'a>(state: &'a State, fact: &'a Fact) -> Option<ObservationConflict<'a>> {
    if let Some(previous) = state.seen.get(fact.identity())
        && previous.first.fingerprint() != fact.fingerprint()
    {
        return Some(ObservationConflict::Identity(previous.first.order()));
    }
    let order = fact.order()?;
    if let Some(venue) = order_binding_venue(fact) {
        if let Some(previous) = state
            .venues
            .get(venue)
            .filter(|previous| previous.as_str() != order)
        {
            return Some(ObservationConflict::OrderBinding(previous));
        }
        if state
            .order_venues
            .get(order)
            .is_some_and(|(old, _)| old != venue)
        {
            return Some(ObservationConflict::OrderBinding(order));
        }
    }
    if fact.value["kind"] == "TRADE" {
        let fill = &fact.value["payload"]["fill"];
        for (field, label) in [("trade_id", "TRADE"), ("venue_trade_id", "VENUE_TRADE")] {
            if let Some(identity) = fill[field]["value"].as_str()
                && let Some(previous) = state
                    .trades
                    .get(&format!("{label}:{identity}"))
                    .filter(|previous| previous.as_str() != order)
            {
                return Some(ObservationConflict::OrderBinding(previous));
            }
        }
    }
    None
}

fn record_conflict(
    state: &mut State,
    scope: &Scope,
    event: &Value,
    sequence: u64,
) -> Result<(), Error> {
    let Some(attempt) = event.get("attempt") else {
        row(event, &["kind"])?;
        state.unscoped_conflict = true;
        state.conflict = true;
        return Ok(());
    };
    row(event, &["kind", "attempt"])?;
    let facts = match attempt["kind"].as_str() {
        Some("INGRESS") => &attempt["facts"],
        Some("DISCOVERY") => &attempt["discovery"]["facts"],
        _ => return Err(err("BROKER_CONFLICT_PROOF")),
    }
    .as_array()
    .ok_or_else(|| err("BROKER_FACTS"))?
    .iter()
    .map(Fact::decode)
    .collect::<Result<Vec<_>, _>>()?;
    let mut candidate = state.clone();
    if !prepare_event(&mut candidate, scope, attempt, usize::MAX, sequence)
        .is_err_and(|error| error.to_string() == "BROKER_FACT_CONFLICT")
    {
        return Err(err("BROKER_CONFLICT_PROOF"));
    }
    let mut trial = state.clone();
    let mut located = false;
    for fact in &facts {
        if let Some(conflict) = observation_conflict(&trial, fact) {
            located = true;
            match (fact.order(), conflict) {
                (Some(order), ObservationConflict::Identity(Some(previous))) => {
                    state.conflicted_orders.insert(order.into());
                    state.conflicted_orders.insert(previous.into());
                    state.conflicted_identities.insert(fact.identity().into());
                }
                (Some(order), ObservationConflict::OrderBinding(previous)) => {
                    for implicated in [order, previous] {
                        state.conflicted_orders.insert(implicated.into());
                        state.ambiguous_orders.insert(implicated.into());
                    }
                }
                _ => state.unscoped_conflict = true,
            }
        } else {
            add_facts(
                &mut trial,
                scope,
                std::slice::from_ref(fact),
                usize::MAX,
                sequence,
                None,
            )?;
        }
    }
    state.unscoped_conflict |= !located;
    state.conflict = true;
    Ok(())
}

fn same_application(a: &ApplicationReceipt, b: &ApplicationReceipt) -> bool {
    a.transaction == b.transaction && a.payload_hash == b.payload_hash
}

fn check_spot_fee_application(
    state: &State,
    fact: &Fact,
    receipt: &ApplicationReceipt,
) -> Result<(), Error> {
    let fee = &fact.value["payload"];
    let fill = id(&fee["fill_identity"])?;
    let trade = state
        .seen
        .get(fill)
        .ok_or_else(|| err("BROKER_APPLICATION_NOT_READY"))?;
    let proof = state
        .trade_receipts
        .get(fill)
        .ok_or_else(|| err("BROKER_APPLICATION_NOT_READY"))?;
    let raw = &trade.first.value["payload"];
    if !same_application(proof, receipt)
        || raw["order"] != fee["order"]
        || raw["fill"]["venue_order_id"]["value"] != fee["venue"]
        || raw
            .get("spot_fees")
            .is_some_and(|fees| fees != &fee["spot_fees"])
        || fact.value["quality"] != json!([])
        || trade.first.value["quality"] != json!([])
    {
        return Err(err("BROKER_RECEIPT_RELATION"));
    }
    Ok(())
}

fn record_application(state: &mut State, receipt: ApplicationReceipt) -> Result<(), Error> {
    let original = state
        .seen
        .get(&receipt.identity)
        .ok_or_else(|| err("BROKER_RECEIPT_RELATION"))?;
    if !receipt.matches(&original.first) {
        return Err(err("BROKER_RECEIPT_RELATION"));
    }
    match original.first.value["kind"].as_str() {
        Some("TRADE") => {
            if let Some(previous) = state.trade_receipts.get(&receipt.identity) {
                if !same_application(previous, &receipt) {
                    return Err(err("BROKER_RECEIPT_RELATION"));
                }
            } else {
                bind(
                    &mut state.trade_receipts,
                    receipt.identity.clone(),
                    receipt,
                    "BROKER_RECEIPT_RELATION",
                )?;
            }
        }
        Some("SPOT_FEE") => {
            check_spot_fee_application(state, &original.first, &receipt)?;
        }
        _ => {}
    }
    Ok(())
}

// 对候选应用其他字段，命令表与索引延迟到所有检查成功后一起更新。
fn prepare_event(
    state: &mut State,
    scope: &Scope,
    event: &Value,
    capacity: usize,
    sequence: u64,
) -> Result<Option<Arc<Entry>>, Error> {
    let mut change = None;
    let kind = text(&event["kind"])?;
    match kind {
        "INTENT" => {
            let binding = match event.get("installation") {
                Some(binding) => {
                    row(event, &["kind", "intent", "installation"])?;
                    Some(ExternalDispatchBinding::decode(binding)?)
                }
                None if event.get("admitted_at").is_some() => {
                    row(event, &["kind", "intent", "admitted_at"])?;
                    if scope.record()["runtime_kind"] != "BACKTEST" {
                        return Err(err("FINITE_BACKTEST_REQUIRED"));
                    }
                    None
                }
                None => {
                    row(event, &["kind", "intent"])?;
                    None
                }
            };
            let i = decode_intent_event(event)?;
            let c = &i.command;
            if c.scope() != scope || state.commands.contains_key(c.id()) {
                return Err(err("BROKER_INTENT_CONFLICT"));
            }
            if state.command_index.conflicts(c) {
                return Err(err("BROKER_ORDER_COMMAND_CONFLICT"));
            }
            change = Some(Arc::new(Entry {
                intent: i,
                binding,
                state: CommandState::Durable,
                result_recorded: false,
                external_result: None,
                discovery: None,
                discovery_evidence: None,
                resolution_evidence: None,
            }));
        }
        "DISPATCHED" | "RESULT" | "DISCOVERY" | "RESOLVE" => {
            let key = text(&event["command_id"])?;
            let mut entry = state
                .commands
                .get(key)
                .cloned()
                .ok_or_else(|| err("BROKER_COMMAND_MISSING"))?;
            let e = Arc::make_mut(&mut entry);
            match kind {
                "DISPATCHED" => {
                    row(event, &["kind", "command_id"])?;
                    if e.state != CommandState::Durable {
                        return Err(err("BROKER_DISPATCH_TRANSITION"));
                    }
                    if e.intent.command.operation() == Operation::Submit {
                        let order = e.intent.command.order();
                        if state.submitted.get(order).is_some() {
                            return Err(err("BROKER_ORIGINAL_DISPATCH_AMBIGUOUS"));
                        }
                        bind(
                            &mut state.submitted,
                            order.into(),
                            (sequence, key.into()),
                            "BROKER_ORIGINAL_DISPATCH_AMBIGUOUS",
                        )?;
                    }
                    e.state = CommandState::Unknown;
                }
                "RESULT" => {
                    if e.state != CommandState::Unknown
                        || e.result_recorded
                        || e.discovery.is_some()
                    {
                        return Err(err("BROKER_RESULT_TRANSITION"));
                    }
                    if e.binding.is_some() {
                        row(event, &["kind", "command_id", "result", "observation"])?;
                        if event["result"] == "UNKNOWN" {
                            return Err(err("BROKER_RESULT_EVIDENCE"));
                        }
                        e.external_result =
                            Some(ExternalResultEvidence::decode(&event["observation"])?);
                    } else {
                        row(event, &["kind", "command_id", "result"])?;
                    }
                    e.result_recorded = true;
                    match text(&event["result"])? {
                        "RECEIVED" | "REJECTED" => e.state = CommandState::Known,
                        "UNKNOWN" => (),
                        _ => return Err(err("BROKER_RESULT")),
                    }
                }
                "DISCOVERY" => {
                    let external = if let Some(value) = event.get("observations") {
                        row(event, &["kind", "command_id", "discovery", "observations"])?;
                        Some(Arc::new(ExternalFactEvidence::decode(value)?))
                    } else {
                        row(event, &["kind", "command_id", "discovery"])?;
                        None
                    };
                    if e.binding
                        .as_ref()
                        .map(ExternalDispatchBinding::installation)
                        != external.as_deref().map(ExternalFactEvidence::binding)
                    {
                        return Err(err("BROKER_EXTERNAL_OBSERVATION_RELATION"));
                    }
                    if !matches!(
                        e.state,
                        CommandState::Unknown | CommandState::Known | CommandState::Reconciling
                    ) {
                        return Err(err("BROKER_DISCOVERY_TRANSITION"));
                    }
                    let mut d = Discovery::decode(&event["discovery"])?;
                    if d.command != e.intent.command
                        || e.discovery
                            .as_ref()
                            .is_some_and(|old| old.proof == d.proof || d.as_of < old.as_of)
                    {
                        return Err(err("BROKER_DISCOVERY_COMMAND"));
                    }
                    if let Some(old) = &e.discovery {
                        if old.presence == Presence::Present && d.presence != Presence::Present {
                            return Err(err("BROKER_DISCOVERY_REGRESSION"));
                        }
                        let mut cumulative = old.facts.clone();
                        for f in &d.facts {
                            if let Some(previous) =
                                cumulative.iter().find(|p| p.identity() == f.identity())
                            {
                                if previous.fingerprint() != f.fingerprint() {
                                    return Err(err("BROKER_FACT_CONFLICT"));
                                }
                            } else {
                                cumulative.push(f.clone());
                            }
                        }
                        d.facts = cumulative;
                    }
                    e.discovery = Some(d.clone());
                    e.discovery_evidence = external.clone();
                    e.state = CommandState::Reconciling;
                    add_facts(state, scope, &d.facts, capacity, sequence, external)?;
                }
                "RESOLVE" => {
                    let external = if let Some(observations) = event.get("observations") {
                        row(
                            event,
                            &[
                                "kind",
                                "command_id",
                                "discovery",
                                "local",
                                "receipts",
                                "observations",
                            ],
                        )?;
                        Some(Arc::new(ExternalFactEvidence::decode(observations)?))
                    } else {
                        row(
                            event,
                            &["kind", "command_id", "discovery", "local", "receipts"],
                        )?;
                        None
                    };
                    if e.binding
                        .as_ref()
                        .map(ExternalDispatchBinding::installation)
                        != external.as_deref().map(ExternalFactEvidence::binding)
                    {
                        return Err(err("BROKER_EXTERNAL_OBSERVATION_RELATION"));
                    }
                    if let (Some(previous), Some(current)) = (&e.discovery_evidence, &external)
                        && previous.receipts().last().expect("nonempty").0
                            >= current.receipts()[0].0
                    {
                        return Err(err("BROKER_STALE_DISCOVERY"));
                    }
                    if e.state != CommandState::Reconciling {
                        return Err(err("BROKER_RESOLVE_TRANSITION"));
                    }
                    let old = e
                        .discovery
                        .as_ref()
                        .ok_or_else(|| err("BROKER_DISCOVERY_MISSING"))?;
                    let d = Discovery::decode(&event["discovery"])?;
                    if d.command != e.intent.command || d.proof == old.proof || d.as_of < old.as_of
                    {
                        return Err(err("BROKER_STALE_DISCOVERY"));
                    }
                    let receipts = event["receipts"]
                        .as_array()
                        .ok_or_else(|| err("BROKER_RECEIPTS"))?
                        .iter()
                        .map(ApplicationReceipt::decode)
                        .collect::<Result<Vec<_>, _>>()?;
                    if d.presence == Presence::AbsentProven
                        && old.presence == Presence::AbsentProven
                        && e.intent.command.operation() == Operation::Submit
                    {
                        if !receipts.is_empty()
                            || !event["local"].is_null()
                            || !old.facts.is_empty()
                            || !d.facts.is_empty()
                        {
                            return Err(err("BROKER_ABSENCE_PROOF"));
                        }
                    } else {
                        let local = OrderView::decode(&event["local"])?;
                        if d.presence != Presence::Present
                            || old.presence != Presence::Present
                            || d.view.as_ref() != Some(&local)
                            || old.view != d.view
                            || !d.facts.is_empty()
                            || receipts.len() != old.facts.len()
                        {
                            return Err(err("BROKER_NOT_CONVERGED"));
                        }
                        for (f, r) in old.facts.iter().zip(&receipts) {
                            if !r.matches(f) {
                                return Err(err("BROKER_RECEIPT_RELATION"));
                            }
                        }
                    }
                    let identities = old
                        .facts
                        .iter()
                        .map(|f| f.identity().to_string())
                        .collect::<Vec<_>>();
                    e.state = CommandState::Resolved;
                    e.resolution_evidence = external;
                    // Discovery can return fee evidence before its trade. Record
                    // the applied trade receipts first to validate that relation.
                    for supplemental in [false, true] {
                        for receipt in &receipts {
                            let original = state
                                .seen
                                .get(&receipt.identity)
                                .ok_or_else(|| err("BROKER_RECEIPT_RELATION"))?;
                            if (original.first.value["kind"] == "SPOT_FEE") == supplemental {
                                record_application(state, receipt.clone())?;
                            }
                        }
                    }
                    state
                        .pending
                        .retain(|f| !identities.iter().any(|id| id == f.identity()));
                }
                _ => unreachable!(),
            }
            change = Some(entry);
        }
        "INGRESS" => {
            let external = if let Some(observations) = event.get("observations") {
                row(event, &["kind", "facts", "observations"])?;
                Some(Arc::new(ExternalFactEvidence::decode(observations)?))
            } else {
                row(event, &["kind", "facts"])?;
                None
            };
            let facts = event["facts"]
                .as_array()
                .ok_or_else(|| err("BROKER_FACTS"))?
                .iter()
                .map(Fact::decode)
                .collect::<Result<Vec<_>, _>>()?;
            add_facts(state, scope, &facts, capacity, sequence, external)?;
        }
        "ACK" => {
            row(event, &["kind", "receipt"])?;
            let r = ApplicationReceipt::decode(&event["receipt"])?;
            if !state.pending.iter().any(|f| f.identity() == r.identity) {
                return Err(err("BROKER_PENDING_MISSING"));
            }
            state.pending.retain(|f| f.identity() != r.identity);
            record_application(state, r)?;
        }
        "CONFLICT" => {
            record_conflict(state, scope, event, sequence)?;
        }
        _ => return Err(err("BROKER_EVENT_KIND")),
    }
    Ok(change)
}
pub struct Broker {
    finite: bool,
    next_open: bool,
    retained_bytes: usize,
    scope: Scope,
    capacity: usize,
    state: State,
    history: Vec<Record>,
    connection: Connection,
    account_known: bool,
    discovery_complete: bool,
    stream_trusted: bool,
}
impl Broker {
    pub fn recover(scope: Scope, journal: &impl Journal, capacity: usize) -> Result<Self, Error> {
        if capacity == 0 || capacity > 65536 {
            return Err(err("BROKER_CAPACITY"));
        }
        let mut b = Self {
            finite: false,
            next_open: false,
            retained_bytes: 0,
            scope,
            capacity,
            state: State::default(),
            history: vec![],
            connection: Connection::Disconnected,
            account_known: false,
            discovery_complete: false,
            stream_trusted: false,
        };
        b.refresh(journal)?;
        Ok(b)
    }
    fn reload(&mut self, j: &impl Journal) -> Result<(), Error> {
        let records = j.records()?;
        if !records.starts_with(&self.history) {
            self.stream_trusted = false;
            return Err(err("BROKER_HISTORY_REWRITTEN"));
        }
        let mut state = State::default();
        let mut previous = GENESIS_HEAD;
        for (n, record) in records.iter().enumerate() {
            apply_record(
                &mut state,
                &self.scope,
                self.capacity,
                (n + 1) as u64,
                previous,
                &record.0,
            )?;
            previous = record.fingerprint();
        }
        self.state = state;
        self.history = records;
        Ok(())
    }
    /// 从原序 Journal 更新已有协议对象，不派发或追加事件。
    pub fn refresh(&mut self, j: &impl Journal) -> Result<(), Error> {
        // Only MemoryBroker can create and exclusively retain this instance.
        // No caller journal is admitted or read on this path.
        if self.finite {
            return Ok(());
        }
        let result = self.reload(j);
        if result.is_err() {
            self.stream_trusted = false;
        }
        result
    }
    fn append(&mut self, j: &mut impl Journal, event: Value) -> Result<(), Error> {
        self.append_at(j, event, None)
    }
    fn append_at(
        &mut self,
        j: &mut impl Journal,
        event: Value,
        admitted_at: Option<Value>,
    ) -> Result<(), Error> {
        self.refresh(j)?;
        let mut candidate = self.state.clone();
        let command = prepare_event(
            &mut candidate,
            &self.scope,
            &event,
            self.capacity,
            self.history.len() as u64 + 1,
        )?;
        let mut v = json!({"schema_version":1,"sequence":self.history.len()+1,"previous":self.history.last().map(|r|text(&r.0["hash"]).expect("validated")).unwrap_or(&"0".repeat(64)),"scope":self.scope.record(),"event":event});
        v["hash"] = json!(digest(&v));
        Record::validate(&v)?;
        if self.finite {
            let bytes = self
                .retained_bytes
                .checked_add(onlyalpha_json::compact_len(&v))
                .filter(|n| self.next_open || *n <= FINITE_MEMORY_LIMIT)
                .ok_or_else(|| err("BROKER_MEMORY_BUDGET"))?;
            self.history
                .try_reserve(1)
                .map_err(|_| err("BROKER_MEMORY_BUDGET"))?;
            self.history.push(Record(v));
            self.state = candidate;
            // 此时旧候选引用已释放，独占的表无需整表复制。
            self.state.install_command(command);
            self.retained_bytes = bytes;
            return Ok(());
        }
        let intent = AppendIntent {
            value: v.clone(),
            admitted_at,
        };
        if let Err(e) = j.append(&intent) {
            self.stream_trusted = false;
            return Err(e);
        }
        self.refresh(j)?;
        if self.history.last() != Some(&Record(v)) {
            self.stream_trusted = false;
            return Err(err("BROKER_APPEND_NOT_OBSERVABLE"));
        }
        Ok(())
    }
    pub fn set_connection(&mut self, connection: Connection) {
        if self.connection != connection {
            self.account_known = false;
            self.discovery_complete = false;
            self.stream_trusted = false;
        }
        self.connection = connection;
    }
    /// Explicit transport/account/discovery observations, never an order-convergence proof.
    pub fn set_health(
        &mut self,
        account_known: bool,
        discovery_complete: bool,
        stream_trusted: bool,
    ) {
        self.account_known = account_known;
        self.discovery_complete = discovery_complete;
        self.stream_trusted = stream_trusted;
    }
    pub fn ready(&self) -> bool {
        self.ready_with_dispatch(None)
    }
    fn ready_with_dispatch(&self, current: Option<&str>) -> bool {
        self.connection == Connection::Ready
            && self.account_known
            && self.discovery_complete
            && self.stream_trusted
            && !self.state.conflict
            && self
                .state
                .command_index
                .uncertain
                .iter()
                .all(|id| Some(id.as_str()) == current)
    }
    pub fn command_state(&self, id: &str) -> Option<CommandState> {
        self.state.commands.get(id).map(|e| e.state)
    }
    pub fn pending(&self) -> &[Fact] {
        &self.state.pending
    }
    /// The cancellation target is the original dispatched submit in this exact scope.
    pub fn cancellation_target(
        &mut self,
        journal: &impl Journal,
        cancel: &BrokerCommand,
    ) -> Result<BrokerCommand, Error> {
        self.refresh(journal)?;
        if cancel.scope() != &self.scope || cancel.operation() != Operation::Cancel {
            return Err(err("BROKER_CANCEL_SCOPE"));
        }
        self.state
            .commands
            .values()
            .find(|entry| {
                let command = &entry.intent.command;
                command.operation() == Operation::Submit
                    && command.order() == cancel.order()
                    && command.client() == cancel.client()
                    && entry.state != CommandState::Durable
            })
            .map(|entry| entry.intent.command.clone())
            .ok_or_else(|| err("BROKER_CANCEL_TARGET"))
    }
    /// 核对已校验的本地日志前缀，包含已确认的观察。需要当前前缀时先刷新 Journal。
    pub fn has_observed(&self, fact: &Fact) -> Result<bool, Error> {
        match self.confirmed_occurrence(fact)? {
            Some(first) if first != fact => Err(err("BROKER_FACT_PROVENANCE")),
            observed => Ok(observed.is_some()),
        }
    }

    /// Return the first journal occurrence of the same economic fact. A later venue query
    /// can have its own receive time. Runtime application receipts belong to the first one.
    pub fn confirmed_occurrence(&self, fact: &Fact) -> Result<Option<&Fact>, Error> {
        if fact.scope() != self.scope {
            return Err(err("BROKER_FACT_SCOPE"));
        }
        if self
            .state
            .observation_conflict(fact.identity(), fact.order())
        {
            return Err(err("BROKER_FACT_CONFLICT"));
        }
        match self.state.seen.get(fact.identity()) {
            Some(row) if row.first.fingerprint() != fact.fingerprint() => {
                Err(err("BROKER_FACT_CONFLICT"))
            }
            row => Ok(row.map(|row| &row.first)),
        }
    }

    pub fn dispatch(
        &mut self,
        j: &mut impl Journal,
        runtime: &impl RuntimeReader,
        adapter: &mut impl TradingPort,
        command: &BrokerCommand,
    ) -> Result<CommandState, Error> {
        match self.begin_dispatch(
            j,
            runtime,
            command,
            None,
            || adapter.capabilities(),
            |intent| adapter.check_dispatch(intent),
        )? {
            ExternalDispatchStart::Started(fresh) => {
                let outcome = adapter
                    .dispatch_observed(command, fresh.observation())
                    .unwrap_or(DispatchResult::Unknown);
                self.finish_dispatch(j, fresh.observation(), outcome, None)
            }
            ExternalDispatchStart::Existing(state) => Ok(state),
        }
    }

    /// Commit the qualified command and its pinned WASM installation before starting I/O.
    pub fn begin_external_dispatch(
        &mut self,
        j: &mut impl Journal,
        runtime: &impl RuntimeReader,
        command: &BrokerCommand,
        capabilities: &Capabilities,
        binding: &ExternalDispatchBinding,
        preflight: impl FnOnce(&ReadyIntent) -> Result<(), Error>,
    ) -> Result<ExternalDispatchStart, Error> {
        if self.finite {
            return Err(err("BROKER_EXTERNAL_DURABILITY_REQUIRED"));
        }
        self.begin_dispatch(
            j,
            runtime,
            command,
            Some(binding),
            || capabilities.clone(),
            preflight,
        )
    }

    fn begin_dispatch(
        &mut self,
        j: &mut impl Journal,
        runtime: &impl RuntimeReader,
        command: &BrokerCommand,
        binding: Option<&ExternalDispatchBinding>,
        capabilities: impl FnOnce() -> Capabilities,
        preflight: impl FnOnce(&ReadyIntent) -> Result<(), Error>,
    ) -> Result<ExternalDispatchStart, Error> {
        self.refresh(j)?;
        if command.scope() != &self.scope {
            return Err(err("BROKER_COMMAND_SCOPE"));
        }
        if let Some(e) = self.state.commands.get(command.id()) {
            if e.intent.command != *command {
                return Err(err("BROKER_COMMAND_PAYLOAD_CONFLICT"));
            }
            if e.binding.as_ref() != binding {
                return Err(err("BROKER_EXTERNAL_BINDING_MISMATCH"));
            }
            if e.state != CommandState::Durable {
                return Ok(ExternalDispatchStart::Existing(e.state));
            }
        }
        let capabilities = capabilities();
        let required = if command.operation() == Operation::Submit {
            "SUBMIT_ORDER"
        } else {
            "CANCEL_ORDER"
        };
        if !capabilities.contains(required)
            || (command.operation() == Operation::Submit
                && !capabilities.contains(if command.value["request"]["order_type"] == "LIMIT" {
                    "LIMIT_ORDER"
                } else {
                    "MARKET_ORDER"
                }))
        {
            return Err(err("BROKER_UNSUPPORTED_CAPABILITY"));
        }
        if command.operation() == Operation::Submit
            && (!self.ready() || (binding.is_some() && !self.state.pending.is_empty()))
        {
            return Err(err("BROKER_NOT_READY"));
        }
        let intent = runtime.ready_intent(command)?;
        if intent.command != *command
            || self.state.commands.get(command.id()).is_some_and(|e| {
                e.intent.record() != intent.record()
                    || (self.finite && e.intent.admitted_at() != intent.admitted_at())
            })
        {
            return Err(err("BROKER_RUNTIME_INTENT_RELATION"));
        }
        preflight(&intent)?;
        if !self.state.commands.contains_key(command.id()) {
            let mut event = json!({"kind":"INTENT","intent":intent.record()});
            if let Some(binding) = binding {
                event["installation"] = binding.record();
            } else if self.finite {
                event["admitted_at"] = intent
                    .admitted_at()
                    .ok_or_else(|| err("BROKER_FINITE_REPLAY_INTENT"))?
                    .clone();
            }
            self.append(j, event)?;
        }
        self.append_at(
            j,
            json!({"kind":"DISPATCHED","command_id":command.id()}),
            intent.admitted_at().cloned(),
        )?;
        let observed = DispatchObservation {
            command: command.clone(),
            record: self
                .history
                .last()
                .ok_or_else(|| err("BROKER_DISPATCH_MISSING"))?
                .clone(),
            admitted_at: intent.admitted_at().cloned(),
            binding: binding.cloned().map(Box::new),
        };
        Ok(ExternalDispatchStart::Started(FreshExternalDispatch(
            observed,
        )))
    }

    /// Replay and check the candidate before entering the transport handoff boundary.
    pub fn check_external_dispatch(
        &mut self,
        j: &impl Journal,
        original: &DispatchObservation,
    ) -> Result<CheckedExternalDispatch, Error> {
        self.refresh(j)?;
        if original.binding.is_none() {
            return Err(err("BROKER_EXTERNAL_BINDING_MISMATCH"));
        }
        self.unfinished_dispatch(original)?;
        if self.state.conflict
            || (original.command.operation() == Operation::Submit
                && (!self.state.pending.is_empty()
                    || !self.ready_with_dispatch(Some(original.command.id()))))
        {
            return Err(err("BROKER_NOT_READY"));
        }
        Ok(CheckedExternalDispatch {
            prefix: self.current_prefix(),
            original: original.clone(),
        })
    }

    /// Consume the one-shot capability using bounded checks, while holding the owning gates.
    pub fn consume_external_dispatch(
        &self,
        j: &impl Journal,
        checked: CheckedExternalDispatch,
        fresh: FreshExternalDispatch,
        runtime_current: impl FnOnce(&DispatchObservation) -> Result<ReadyIntent, Error>,
    ) -> Result<DispatchObservation, Error> {
        let original = fresh.0;
        if checked.original != original
            || checked.prefix != self.current_prefix()
            || !j.matches_current_head(&checked.prefix)?
        {
            return Err(err("BROKER_CURRENT_HEAD_CHANGED"));
        }
        let entry = self.unfinished_dispatch(&original)?;
        if self.state.conflict
            || (original.command.operation() == Operation::Submit
                && !(self.connection == Connection::Ready
                    && self.account_known
                    && self.discovery_complete
                    && self.stream_trusted
                    && self.state.pending.is_empty()))
        {
            return Err(err("BROKER_NOT_READY"));
        }
        if runtime_current(&original)?.record() != entry.intent.record() {
            return Err(err("BROKER_RUNTIME_INTENT_RELATION"));
        }
        Ok(original)
    }

    fn unfinished_dispatch(&self, original: &DispatchObservation) -> Result<&Entry, Error> {
        let entry = self
            .state
            .commands
            .get(original.command.id())
            .ok_or_else(|| err("BROKER_COMMAND_MISSING"))?;
        let index = usize::try_from(original.record.sequence() - 1)
            .map_err(|_| err("BROKER_DISPATCH_MISSING"))?;
        if entry.intent.command != original.command
            || entry.binding.as_ref() != original.binding()
            || self.history.get(index) != Some(&original.record)
            || entry.result_recorded
            || entry.discovery.is_some()
            || entry.state != CommandState::Unknown
        {
            return Err(err("BROKER_DISPATCH_RELATION"));
        }
        Ok(entry)
    }

    /// Commit the independently verified result for the exact external operation.
    pub fn finish_external_dispatch(
        &mut self,
        j: &mut impl Journal,
        original: &DispatchObservation,
        outcome: DispatchResult,
        evidence: &ExternalResultEvidence,
    ) -> Result<CommandState, Error> {
        if original.binding.is_none() {
            return Err(err("BROKER_EXTERNAL_BINDING_MISMATCH"));
        }
        self.finish_dispatch(j, original, outcome, Some(evidence))
    }

    fn finish_dispatch(
        &mut self,
        j: &mut impl Journal,
        original: &DispatchObservation,
        outcome: DispatchResult,
        evidence: Option<&ExternalResultEvidence>,
    ) -> Result<CommandState, Error> {
        self.refresh(j)?;
        self.unfinished_dispatch(original)?;
        let result = match outcome {
            DispatchResult::Received => "RECEIVED",
            DispatchResult::Rejected => "REJECTED",
            DispatchResult::Unknown => "UNKNOWN",
        };
        let id = original.command.id();
        let mut event = json!({"kind":"RESULT","command_id":id,"result":result});
        if let Some(evidence) = evidence {
            event["observation"] = evidence.record();
        }
        self.append(j, event)?;
        Ok(self.state.commands[id].state)
    }

    /// Read only the RESULT issued directly for this dispatch. Reconciliation never supplies it.
    pub fn external_result_evidence(
        &mut self,
        j: &impl Journal,
        original: &DispatchObservation,
    ) -> Result<ExternalResultEvidence, Error> {
        let binding = original
            .binding()
            .ok_or_else(|| err("BROKER_EXTERNAL_BINDING_MISMATCH"))?;
        let (observed, state) = self.recover_external_dispatch(j, &original.command, binding)?;
        if observed.record != original.record || state != CommandState::Known {
            return Err(err("BROKER_DISPATCH_RELATION"));
        }
        self.state.commands[original.command.id()]
            .external_result
            .clone()
            .ok_or_else(|| err("BROKER_RESULT_EVIDENCE"))
    }

    /// Re-read a dispatch for observation or reconciliation without acquiring send authority.
    pub fn recover_external_dispatch(
        &mut self,
        j: &impl Journal,
        command: &BrokerCommand,
        binding: &ExternalDispatchBinding,
    ) -> Result<(DispatchObservation, CommandState), Error> {
        self.refresh(j)?;
        let entry = self
            .state
            .commands
            .get(command.id())
            .filter(|entry| {
                entry.intent.command == *command && entry.binding.as_ref() == Some(binding)
            })
            .ok_or_else(|| err("BROKER_EXTERNAL_BINDING_MISMATCH"))?;
        let record = self
            .history
            .iter()
            .find(|record| {
                let event = &record.0["event"];
                event["kind"] == "DISPATCHED" && event["command_id"] == command.id()
            })
            .ok_or_else(|| err("BROKER_DISPATCH_MISSING"))?;
        let original = DispatchObservation {
            command: command.clone(),
            record: record.clone(),
            admitted_at: None,
            binding: Some(Box::new(binding.clone())),
        };
        Ok((original, entry.state))
    }

    /// Return a checked prefix of the original log. Zero is the verified empty prefix.
    pub fn journal_prefix(
        &mut self,
        j: &impl Journal,
        sequence: Option<u64>,
    ) -> Result<JournalPrefix, Error> {
        self.refresh(j)?;
        let sequence = sequence.unwrap_or(self.history.len() as u64);
        let fingerprint = match sequence.checked_sub(1) {
            None => "0".repeat(64),
            Some(index) => self
                .history
                .get(usize::try_from(index).map_err(|_| err("BROKER_JOURNAL_PREFIX"))?)
                .ok_or_else(|| err("BROKER_JOURNAL_PREFIX"))?
                .fingerprint()
                .to_owned(),
        };
        Ok(JournalPrefix {
            sequence,
            fingerprint: fingerprint.into_boxed_str(),
        })
    }

    fn current_prefix(&self) -> JournalPrefix {
        JournalPrefix {
            sequence: self.history.len() as u64,
            fingerprint: self.history.last().map_or_else(
                || "0".repeat(64).into_boxed_str(),
                |record| record.fingerprint().into(),
            ),
        }
    }

    /// Compare against the verified history already loaded by `refresh`.
    pub fn contains_prefix(&self, prefix: &JournalPrefix) -> bool {
        if let Some(index) = prefix.sequence.checked_sub(1) {
            usize::try_from(index)
                .ok()
                .and_then(|index| self.history.get(index))
                .is_some_and(|record| prefix.matches_last_record(Some(record)))
        } else {
            prefix.fingerprint() == "0".repeat(64)
        }
    }

    /// Read ACKs after an exact owning prefix, in the order they were committed.
    ///
    /// Only ingress and ACK records may follow the prefix. Each economic ACK is
    /// paired with its first observation, including when it precedes the prefix.
    /// Acknowledged spot fee evidence stays in the source journal and shares the
    /// trade's application, so it does not produce a second economic occurrence.
    pub fn acknowledged_observation_suffix(
        &mut self,
        journal: &impl Journal,
        prefix: &JournalPrefix,
    ) -> Result<Vec<(Fact, ApplicationReceipt)>, Error> {
        self.refresh(journal)?;
        if !self.contains_prefix(prefix) {
            return Err(err("BROKER_JOURNAL_PREFIX"));
        }
        if self.state.conflict {
            return Err(err("BROKER_FACT_CONFLICT"));
        }
        if !self.state.pending.is_empty()
            || self.state.commands.values().any(|entry| {
                matches!(
                    entry.state,
                    CommandState::Durable | CommandState::Unknown | CommandState::Reconciling
                )
            })
        {
            return Err(err("BROKER_RECOVERY_SUFFIX_PENDING"));
        }

        let start = usize::try_from(prefix.sequence).map_err(|_| err("BROKER_JOURNAL_PREFIX"))?;
        let mut acknowledged = Vec::new();
        for record in &self.history[start..] {
            let event = &record.0["event"];
            match text(&event["kind"])? {
                "INGRESS" => (),
                "ACK" => {
                    let receipt = ApplicationReceipt::decode(&event["receipt"])?;
                    let original = self
                        .state
                        .seen
                        .get(&receipt.identity)
                        .ok_or_else(|| err("BROKER_RECEIPT_RELATION"))?;
                    if !receipt.matches(&original.first) {
                        return Err(err("BROKER_RECEIPT_RELATION"));
                    }
                    if original.first.value["kind"] != "SPOT_FEE" {
                        acknowledged.push((original.first.clone(), receipt));
                    }
                }
                _ => return Err(err("BROKER_RECOVERY_SUFFIX_EVENT")),
            }
        }
        Ok(acknowledged)
    }

    /// Return the venue identifier established by an order fact visible at this checked prefix.
    pub fn venue_order_at(
        &self,
        prefix: &JournalPrefix,
        order: &str,
    ) -> Result<Option<&str>, Error> {
        if !self.contains_prefix(prefix) {
            return Err(err("BROKER_JOURNAL_PREFIX"));
        }
        if self.has_order_conflict(order) {
            return Err(err("BROKER_FACT_CONFLICT"));
        }
        Ok(self
            .state
            .order_venues
            .get(order)
            .filter(|(_, first)| *first <= prefix.sequence)
            .map(|(venue, _)| venue.as_str()))
    }

    /// Read the commands and their dispatch positions from the exact checked prefix.
    /// Reject the whole query if it exceeds the consumer's command budget.
    pub fn commands_at(
        &mut self,
        j: &impl Journal,
        prefix: &JournalPrefix,
        limit: usize,
    ) -> Result<Vec<(BrokerCommand, Option<u64>)>, Error> {
        if self.journal_prefix(j, Some(prefix.sequence))? != *prefix {
            return Err(err("BROKER_JOURNAL_PREFIX"));
        }
        let end = usize::try_from(prefix.sequence).map_err(|_| err("BROKER_JOURNAL_PREFIX"))?;
        let mut commands = BTreeMap::new();
        for record in &self.history[..end] {
            let event = &record.0["event"];
            match text(&event["kind"])? {
                "INTENT" => {
                    if commands.len() >= limit {
                        return Err(err("BROKER_COMMAND_LIMIT"));
                    }
                    let command = BrokerCommand::decode(&event["intent"]["command"])?;
                    commands.insert(command.id().to_owned(), (command, None));
                }
                "DISPATCHED" => {
                    let id = text(&event["command_id"])?;
                    commands
                        .get_mut(id)
                        .ok_or_else(|| err("BROKER_DISPATCH_MISSING"))?
                        .1 = Some(record.sequence());
                }
                _ => (),
            }
        }
        Ok(commands.into_values().collect())
    }
    /// Previously confirmed discovery facts for this exact command through the checked prefix.
    pub fn discovery_facts_at(
        &mut self,
        journal: &impl Journal,
        prefix: &JournalPrefix,
        command: &BrokerCommand,
        limit: usize,
    ) -> Result<Vec<Fact>, Error> {
        if self.journal_prefix(journal, Some(prefix.sequence))? != *prefix {
            return Err(err("BROKER_JOURNAL_PREFIX"));
        }
        let mut facts = BTreeMap::<String, Fact>::new();
        for row in &self.history[..prefix.sequence as usize] {
            let event = &row.0["event"];
            if event["kind"] != "DISCOVERY" || event["command_id"] != command.id() {
                continue;
            }
            let discovery = Discovery::decode(&event["discovery"])?;
            if discovery.command != *command {
                return Err(err("BROKER_DISCOVERY_COMMAND"));
            }
            for fact in discovery.facts {
                if let Some(previous) = facts.get(fact.identity()) {
                    if previous.fingerprint() != fact.fingerprint() {
                        return Err(err("BROKER_FACT_CONFLICT"));
                    }
                } else {
                    if facts.len() >= limit {
                        return Err(err("BROKER_DISCOVERY_LIMIT"));
                    }
                    facts.insert(fact.identity().to_owned(), fact);
                }
            }
        }
        Ok(facts.into_values().collect())
    }

    pub fn ingest(&mut self, j: &mut impl Journal, facts: &[Fact]) -> Result<(), Error> {
        self.ingest_observed(j, facts, None)
    }

    pub fn ingest_external(
        &mut self,
        j: &mut impl Journal,
        facts: &[Fact],
        observations: &ExternalFactEvidence,
    ) -> Result<(), Error> {
        self.ingest_observed(j, facts, Some(observations))
    }

    /// A verified batch can outlive the pending queue. On overflow, commit the ordered prefix
    /// that fits and return the overflow so the caller drains it before replaying the originals.
    pub fn ingest_external_prefix(
        &mut self,
        j: &mut impl Journal,
        facts: &[Fact],
        observations: &ExternalFactEvidence,
    ) -> Result<(), Error> {
        match self.ingest_external(j, facts, observations) {
            Err(error) if error.to_string() == "BROKER_INBOUND_OVERFLOW" => {
                self.stage_available_facts(j, facts, observations)?;
                Err(error)
            }
            result => result,
        }
    }

    fn stage_available_facts(
        &mut self,
        j: &mut impl Journal,
        facts: &[Fact],
        observations: &ExternalFactEvidence,
    ) -> Result<(), Error> {
        let mut candidate = self.state.clone();
        let first = candidate.pending.len();
        // Check the entire bounded observation before making any part visible. add_facts
        // also removes duplicates against the owning journal in original order.
        let validation_capacity = first.saturating_add(facts.len());
        if let Err(error) = add_facts(
            &mut candidate,
            &self.scope,
            facts,
            validation_capacity,
            self.history.len() as u64 + 1,
            None,
        ) {
            if error.to_string() == "BROKER_FACT_CONFLICT" {
                self.append(
                    j,
                    json!({"kind":"CONFLICT","attempt":{
                        "kind":"INGRESS","facts":facts.iter().map(Fact::record).collect::<Vec<_>>(),
                        "observations":observations.record()
                    }}),
                )?;
            }
            return Err(error);
        }
        let mut pending = PendingCounts::new(&self.state.pending);
        let end = first
            + candidate.pending[first..]
                .iter()
                .take_while(|fact| pending.try_add(fact, self.capacity))
                .count();
        if end > first {
            self.ingest_external(j, &candidate.pending[first..end], observations)?;
        }
        Ok(())
    }

    fn ingest_observed(
        &mut self,
        j: &mut impl Journal,
        facts: &[Fact],
        observations: Option<&ExternalFactEvidence>,
    ) -> Result<(), Error> {
        let mut event =
            json!({"kind":"INGRESS","facts":facts.iter().map(Fact::record).collect::<Vec<_>>()});
        if let Some(observations) = observations {
            event["observations"] = observations.record();
        }
        match self.append(j, event.clone()) {
            Err(e) if e.to_string() == "BROKER_FACT_CONFLICT" => {
                self.append(j, json!({"kind":"CONFLICT","attempt":event}))?;
                Err(e)
            }
            result => {
                if result.is_err() {
                    self.stream_trusted = false;
                }
                result
            }
        }
    }

    pub fn external_fact_evidence(&self, fact: &Fact) -> Result<&ExternalFactEvidence, Error> {
        if !self.has_observed(fact)? {
            return Err(err("BROKER_EXTERNAL_OBSERVATION_MISSING"));
        }
        self.state
            .seen
            .get(fact.identity())
            .and_then(|observation| observation.external.as_deref())
            .ok_or_else(|| err("BROKER_EXTERNAL_OBSERVATION_MISSING"))
    }

    pub fn external_reconciliation_evidence(&self) -> impl Iterator<Item = &ExternalFactEvidence> {
        self.state.commands.values().flat_map(|entry| {
            [
                entry.discovery_evidence.as_deref(),
                entry.resolution_evidence.as_deref(),
            ]
            .into_iter()
            .flatten()
        })
    }
    pub fn acknowledge(
        &mut self,
        j: &mut impl Journal,
        runtime: &impl RuntimeReader,
        identity: &str,
    ) -> Result<(), Error> {
        self.refresh(j)?;
        let f = self
            .state
            .pending
            .iter()
            .find(|f| f.identity() == identity)
            .ok_or_else(|| err("BROKER_PENDING_MISSING"))?;
        self.validate_spot_fee_receipt_source(f)?;
        let r = runtime
            .application_receipt(f)?
            .ok_or_else(|| err("BROKER_APPLICATION_NOT_READY"))?;
        self.append(j, json!({"kind":"ACK","receipt":r.record()}))
    }
    pub fn reconcile(
        &mut self,
        j: &mut impl Journal,
        discovery: &mut impl DiscoveryPort,
        command_id: &str,
    ) -> Result<(), Error> {
        let command = self.begin_reconciliation(j, command_id)?;
        let d = discovery.discover(&command)?;
        self.record_discovery(j, &command, &d)
    }

    /// Enter the reconciliation safety path before issuing discovery I/O.
    pub fn begin_reconciliation(
        &mut self,
        j: &impl Journal,
        command_id: &str,
    ) -> Result<BrokerCommand, Error> {
        self.refresh(j)?;
        let entry = self
            .state
            .commands
            .get(command_id)
            .ok_or_else(|| err("BROKER_COMMAND_MISSING"))?;
        if !matches!(
            entry.state,
            CommandState::Unknown | CommandState::Known | CommandState::Reconciling
        ) {
            return Err(err("BROKER_DISCOVERY_TRANSITION"));
        }
        // A single command query cannot certify complete account-wide discovery.
        self.discovery_complete = false;
        Ok(entry.intent.command.clone())
    }

    /// Submit observations after the caller verifies them against the actual venue I/O.
    pub fn record_discovery(
        &mut self,
        j: &mut impl Journal,
        command: &BrokerCommand,
        discovery: &Discovery,
    ) -> Result<(), Error> {
        self.record_discovery_observed(j, command, discovery, None)
    }

    pub fn record_external_discovery(
        &mut self,
        j: &mut impl Journal,
        command: &BrokerCommand,
        discovery: &Discovery,
        observations: &ExternalFactEvidence,
    ) -> Result<(), Error> {
        match self.record_discovery_observed(j, command, discovery, Some(observations)) {
            Err(error) if error.to_string() == "BROKER_INBOUND_OVERFLOW" => {
                self.stage_available_facts(j, discovery.facts(), observations)?;
                Err(error)
            }
            result => result,
        }
    }

    fn record_discovery_observed(
        &mut self,
        j: &mut impl Journal,
        command: &BrokerCommand,
        discovery: &Discovery,
        observations: Option<&ExternalFactEvidence>,
    ) -> Result<(), Error> {
        if command != &discovery.command {
            return Err(err("BROKER_DISCOVERY_COMMAND"));
        }
        self.begin_reconciliation(j, command.id())?;
        let mut event =
            json!({"kind":"DISCOVERY","command_id":command.id(),"discovery":discovery.record()});
        if let Some(observations) = observations {
            event["observations"] = observations.record();
        }
        let result = self.append(j, event.clone());
        if result
            .as_ref()
            .is_err_and(|e| e.to_string() == "BROKER_FACT_CONFLICT")
        {
            self.append(j, json!({"kind":"CONFLICT","attempt":event}))?;
        }
        result
    }
    pub fn resolve(
        &mut self,
        j: &mut impl Journal,
        runtime: &impl RuntimeReader,
        discovery: &mut impl DiscoveryPort,
        command_id: &str,
    ) -> Result<(), Error> {
        self.finish_reconciliation(j, runtime, command_id, None, |command| {
            discovery.discover(command)
        })
    }

    /// Compare a fresh, independently verified observation with the original discovery and the
    /// Runtime's actual application receipts before resolving the command.
    pub fn resolve_external_observed(
        &mut self,
        j: &mut impl Journal,
        runtime: &impl RuntimeReader,
        discovery: &Discovery,
        observations: &ExternalFactEvidence,
    ) -> Result<(), Error> {
        self.finish_reconciliation(
            j,
            runtime,
            discovery.command.id(),
            Some(observations),
            |_| Ok(discovery.clone()),
        )
    }

    fn finish_reconciliation(
        &mut self,
        j: &mut impl Journal,
        runtime: &impl RuntimeReader,
        command_id: &str,
        observations: Option<&ExternalFactEvidence>,
        discovery: impl FnOnce(&BrokerCommand) -> Result<Discovery, Error>,
    ) -> Result<(), Error> {
        self.refresh(j)?;
        let e = self
            .state
            .commands
            .get(command_id)
            .ok_or_else(|| err("BROKER_COMMAND_MISSING"))?;
        let old = e
            .discovery
            .as_ref()
            .ok_or_else(|| err("BROKER_DISCOVERY_MISSING"))?;
        let mut receipts = vec![];
        for discovered in &old.facts {
            let f = self
                .confirmed_occurrence(discovered)?
                .ok_or_else(|| err("BROKER_ORIGINAL_OBSERVATION_MISSING"))?;
            self.validate_spot_fee_receipt_source(f)?;
            let receipt = runtime
                .application_receipt(f)?
                .ok_or_else(|| err("BROKER_APPLICATION_NOT_READY"))?;
            if !receipt.matches(f) {
                return Err(err("BROKER_RECEIPT_RELATION"));
            }
            receipts.push(receipt.record());
        }
        let d = discovery(&e.intent.command)?;
        let local = runtime.order_view(&e.intent.command)?;
        let mut event = json!({"kind":"RESOLVE","command_id":command_id,"discovery":d.record(),"local":local.map(|v|v.record()),"receipts":receipts});
        if let Some(observations) = observations {
            event["observations"] = observations.record();
        }
        self.append(j, event)
    }
}

#[cfg(test)]
#[path = "tests/external_dispatch_tests.rs"]
mod external_dispatch_tests;

/// 已恢复的原提交命令、DISPATCHED 和原场所观察。不能由单条 Fact DTO 构造。
pub struct ObservedFact {
    fact: Fact,
    intent: ReadyIntent,
    source: Value,
}

/// Proof that the observed terminal cumulative totals account for every original
/// positive fill. The Runtime still verifies that each named fill was applied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminalClosure {
    record: Value,
    trades: BTreeMap<String, String>,
}
impl TerminalClosure {
    pub fn record(&self) -> &Value {
        &self.record
    }

    pub fn trades(&self) -> &BTreeMap<String, String> {
        &self.trades
    }
}
impl ObservedFact {
    pub fn source(&self) -> &Value {
        &self.source
    }
    pub fn fact(&self) -> &Fact {
        &self.fact
    }
    pub fn intent(&self) -> &ReadyIntent {
        &self.intent
    }
}
impl Broker {
    pub fn has_order_conflict(&self, order: &str) -> bool {
        self.state.order_conflict(Some(order))
    }

    /// Conflicting original observations are retained separately from the
    /// accepted prefix and are never yielded as economically applied facts.
    pub fn conflict_records(&self) -> impl Iterator<Item = &Record> {
        self.history
            .iter()
            .filter(|record| record.0["event"]["kind"] == "CONFLICT")
    }

    /// 返回此 Journal 中第一条原观察的完整内容，并验证同订单的原命令先已派发。
    pub fn observed(&self, identity: &str) -> Result<ObservedFact, Error> {
        let original = self.state.seen.get(identity);
        let order = original.and_then(|original| original.first.order());
        if self.state.observation_conflict(identity, order) {
            return Err(err("BROKER_FACT_CONFLICT"));
        }
        let original = original.ok_or_else(|| err("BROKER_ORIGINAL_OBSERVATION_MISSING"))?;
        let row = original
            .first_sequence
            .checked_sub(1)
            .and_then(|index| usize::try_from(index).ok())
            .and_then(|index| self.history.get(index))
            .filter(|record| record.sequence() == original.first_sequence)
            .ok_or_else(|| err("BROKER_ORIGINAL_OBSERVATION_MISSING"))?;
        // An observation that preceded dispatch remains unowned even if a
        // later command or duplicate observation reuses the same order.
        let entry = order
            .and_then(|order| self.state.submitted.get(order))
            .filter(|(sequence, _)| *sequence < original.first_sequence)
            .and_then(|(_, command)| self.state.commands.get(command.as_str()))
            .filter(|entry| {
                entry.intent.command.operation() == Operation::Submit
                    && Some(entry.intent.command.order()) == order
            })
            .ok_or_else(|| err("BROKER_ORIGINAL_DISPATCH_MISSING"))?;
        Ok(ObservedFact {
            fact: original.first.clone(),
            intent: entry.intent.clone(),
            source: json!({"sequence":row.0["sequence"],"hash":row.0["hash"]}),
        })
    }
    pub fn economic_prefix(
        &self,
        order: &str,
        boundary: u64,
        visible: u64,
    ) -> Result<Value, Error> {
        for row in &self.history {
            let event = &row.0["event"];
            if !matches!(event["kind"].as_str(), Some("DISCOVERY" | "RESOLVE")) {
                continue;
            }
            let d = &event["discovery"];
            if d["command"]["operation"] == "SUBMIT"
                && d["command"]["order"] == order
                && matches!(d["presence"].as_str(), Some("PRESENT" | "ABSENT_PROVEN"))
                && integer(&d["economic_through_ns"], false).is_ok_and(|n| {
                    n >= bigdecimal::num_bigint::BigInt::from(boundary)
                        && n <= bigdecimal::num_bigint::BigInt::from(visible)
                })
            {
                return Ok(json!({"sequence":row.0["sequence"],"hash":row.0["hash"]}));
            }
        }
        Err(err("BROKER_ECONOMIC_PREFIX_UNPROVEN"))
    }
    pub fn observed_trades(&self) -> Result<Vec<ObservedFact>, Error> {
        self.state
            .seen
            .iter()
            .filter(|(k, _)| k.starts_with("EFILL-"))
            .map(|(k, _)| self.observed(k))
            .collect()
    }

    /// Read cumulative terminal totals from the original observation and compare
    /// them with the complete set of observed fills for its dispatched order.
    pub fn terminal_closure(&self, identity: &str) -> Result<TerminalClosure, Error> {
        let proven = self.observed(identity)?;
        let original = &proven.fact.value;
        let terminal = &original["payload"];
        if !matches!(
            original["kind"].as_str(),
            Some("FILLED" | "CANCELLED" | "EXPIRED" | "REJECTED")
        ) || terminal["filled"].is_null()
            || !original["quality"].as_array().is_some_and(Vec::is_empty)
        {
            return Err(err("BROKER_TERMINAL_PREFIX_UNPROVEN"));
        }
        let order = proven.intent.command.order();
        if self.has_order_conflict(order) {
            return Err(err("BROKER_FACT_CONFLICT"));
        }
        let venue = &terminal["venue"];
        let cutoff = integer(&original["ts_event"], false)?;
        let expected_base = decimal(&terminal["filled"])?;
        let expected_quote = decimal(&terminal["filled_quote"])?;
        let mismatch = || err("BROKER_TERMINAL_PREFIX_MISMATCH");
        if self
            .state
            .order_venues
            .get(order)
            .is_some_and(|(known, _)| venue.as_str() != Some(known.as_str()))
        {
            return Err(mismatch());
        }
        let request = proven
            .intent
            .command
            .submit_request()
            .ok_or_else(mismatch)?;
        if request.quantity().is_some() && original["kind"] == "FILLED" {
            return Err(mismatch());
        }
        let submitted = &proven.intent.command.value["request"];
        if (request.quantity().is_some()
            && expected_base > decimal(&submitted["quantity"]["value"])?)
            || (request.quote_budget().is_some()
                && expected_quote > decimal(&submitted["quote_budget"]["amount"])?)
        {
            return Err(mismatch());
        }
        let mut filled_base = bigdecimal::BigDecimal::from(0);
        let mut filled_quote = bigdecimal::BigDecimal::from(0);
        let mut trades = BTreeMap::new();
        for (_, observation) in self.state.seen.iter() {
            let fact = &observation.first;
            if fact.order() != Some(order) {
                continue;
            }
            if matches!(
                fact.value["kind"].as_str(),
                Some("FILLED" | "CANCELLED" | "EXPIRED" | "REJECTED")
            ) && identity != fact.identity()
            {
                return Err(mismatch());
            }
            if fact.value["kind"] != "TRADE" {
                continue;
            }
            let trade = self.observed(fact.identity())?;
            let raw = &trade.fact.value;
            let fill = &raw["payload"]["fill"];
            if trade.intent.command != proven.intent.command
                || &fill["venue_order_id"]["value"] != venue
                || integer(&raw["ts_event"], false)? > cutoff
                || !raw["quality"].as_array().is_some_and(Vec::is_empty)
                || fill["quantity"]["precision"].as_u64()
                    != Some(u64::from(request.fill_quantity_precision()))
            {
                return Err(mismatch());
            }
            let quantity = decimal(&fill["quantity"]["value"])?;
            filled_quote += decimal(&fill["price"]["value"])? * &quantity;
            filled_base += quantity;
            if filled_base > expected_base || filled_quote > expected_quote {
                return Err(mismatch());
            }
            trades.insert(fact.identity().into(), digest(raw));
        }
        if filled_base != expected_base || filled_quote != expected_quote {
            return Err(err("BROKER_TERMINAL_PREFIX_UNPROVEN"));
        }
        Ok(TerminalClosure {
            record: json!({"schema_version":1,"identity":identity,"fingerprint":proven.fact.fingerprint(),
                "scope":original["scope"],"order":order,"venue":venue,"kind":original["kind"],
                "filled":terminal["filled"],"filled_quote":terminal["filled_quote"],
                "source":proven.source}),
            trades,
        })
    }

    /// Read fee evidence from the owning journal. Explicit zero is an empty
    /// list. An absent list leaves the original fill available for reconciliation.
    pub fn spot_trade_fees(&self, fill_identity: &str) -> Result<Vec<Value>, Error> {
        self.spot_trade_fees_at(fill_identity, u64::MAX)
    }

    /// Read the fee evidence available at the economic application time.
    pub fn spot_trade_fees_at(
        &self,
        fill_identity: &str,
        visible_ns: u64,
    ) -> Result<Vec<Value>, Error> {
        let trade = self.observed(fill_identity)?;
        let visible = bigdecimal::num_bigint::BigInt::from(visible_ns);
        if trade.fact.value["kind"] != "TRADE"
            || integer(&trade.fact.value["ts_init"], false)? > visible
            || !trade.fact.value["quality"]
                .as_array()
                .is_some_and(Vec::is_empty)
        {
            return Err(err("BROKER_SPOT_FEE_FILL"));
        }
        let payload = &trade.fact.value["payload"];
        let order = trade.intent.command.order();
        let mut fees = payload.get("spot_fees");
        for (_, observation) in self.state.seen.iter() {
            let fact = &observation.first;
            let record = &fact.value;
            let supplemental = &record["payload"];
            if record["kind"] != "SPOT_FEE"
                || supplemental["fill_identity"] != fill_identity
                || integer(&record["ts_init"], false)? > visible
            {
                continue;
            }
            let related = self.observed(fact.identity())?;
            if related.intent.command != trade.intent.command
                || fact.order() != Some(order)
                || supplemental["venue"] != payload["fill"]["venue_order_id"]["value"]
                || !record["quality"].as_array().is_some_and(Vec::is_empty)
                || fees.is_some_and(|first| first != &supplemental["spot_fees"])
            {
                return Err(err("BROKER_SPOT_FEE_CONFLICT"));
            }
            fees = supplemental.get("spot_fees");
        }
        fees.and_then(Value::as_array)
            .cloned()
            .ok_or_else(|| err("BROKER_SPOT_FEE_UNPROVEN"))
    }

    /// Check a supplemental fee against the original trade receipt already
    /// confirmed in this journal prefix, without appending a fee ACK.
    pub fn check_spot_fee_application(
        &self,
        fact: &Fact,
        receipt: &ApplicationReceipt,
    ) -> Result<(), Error> {
        if fact.value["kind"] != "SPOT_FEE" || !receipt.matches(fact) || !self.has_observed(fact)? {
            return Err(err("BROKER_RECEIPT_RELATION"));
        }
        self.validate_spot_fee_receipt_source(fact)?;
        check_spot_fee_application(&self.state, fact, receipt)
    }

    fn validate_spot_fee_receipt_source(&self, fact: &Fact) -> Result<(), Error> {
        if fact.value["kind"] == "SPOT_FEE" {
            self.spot_trade_fees(id(&fact.value["payload"]["fill_identity"])?)?;
        }
        Ok(())
    }
}

impl Broker {
    pub(crate) fn finite(scope: Scope, capacity: usize, next_open: bool) -> Result<Self, Error> {
        if scope.record()["runtime_kind"] != "BACKTEST" {
            return Err(err("FINITE_BACKTEST_REQUIRED"));
        }
        struct Empty;
        impl Journal for Empty {
            fn records(&self) -> Result<Vec<Record>, Error> {
                Ok(vec![])
            }
            fn append(&mut self, _: &AppendIntent) -> Result<(), Error> {
                Err(err("FINITE_NO_JOURNAL"))
            }
        }
        let mut broker = Self::recover(scope, &Empty, capacity)?;
        broker.finite = true;
        broker.next_open = next_open;
        Ok(broker)
    }
    pub(crate) fn finite_summary(&self) -> Result<Value, Error> {
        if !self.finite
            || !self.ready()
            || !self.state.pending.is_empty()
            || self.state.commands.values().any(|e| {
                matches!(
                    e.state,
                    CommandState::Durable | CommandState::Unknown | CommandState::Reconciling
                )
            })
        {
            return Err(err("BROKER_FINITE_NOT_DRAINED"));
        }
        Ok(
            json!({"scope":self.scope.record(),"events":self.history.len(),"head":self.history.last().map(|r|r.0["hash"].clone()).unwrap_or_else(||json!("0".repeat(64))),"bytes":self.retained_bytes}),
        )
    }
    pub(crate) fn into_finite_records(self) -> Vec<Record> {
        self.history
    }
    pub(crate) fn finite_records(&self) -> &[Record] {
        &self.history
    }
    pub(crate) fn pending_capacity(&self) -> usize {
        self.capacity
    }
    pub(crate) fn scope_record(&self) -> Value {
        self.scope.record()
    }
    pub(crate) fn finite_head(&self) -> (u64, &str) {
        (
            self.history.len() as u64,
            self.history
                .last()
                .map_or(GENESIS_HEAD, Record::fingerprint),
        )
    }
    pub(crate) fn verify_finite_intents(
        &self,
        runtime: &impl FiniteRuntimeReader,
    ) -> Result<(), Error> {
        for record in &self.history {
            let event = &record.0["event"];
            if event["kind"] == "INTENT" {
                verify_finite_intent(event, runtime)?;
            }
        }
        Ok(())
    }
    pub(crate) fn replay_finite_record(
        &mut self,
        record: Record,
        runtime: &impl FiniteRuntimeReader,
    ) -> Result<(), Error> {
        let event = &record.0["event"];
        match event["kind"].as_str() {
            Some("INTENT") => verify_finite_intent(event, runtime)?,
            Some("ACK") => {
                let required = ApplicationReceipt::decode(&event["receipt"])?;
                let original = self
                    .state
                    .seen
                    .get(&required.identity)
                    .ok_or_else(|| err("BROKER_RECEIPT_RELATION"))?;
                self.validate_spot_fee_receipt_source(&original.first)?;
                if runtime.simulation_receipt(&original.first)?.as_ref() != Some(&required) {
                    return Err(err("BROKER_FINITE_REPLAY_RECEIPT"));
                }
            }
            Some("DISPATCHED" | "RESULT" | "INGRESS")
                if event.get("installation").is_none() && event.get("observations").is_none() => {}
            Some("CONFLICT")
                if event.get("attempt").is_none_or(|attempt| {
                    attempt["kind"] == "INGRESS" && attempt.get("observations").is_none()
                }) => {}
            _ => return Err(err("BROKER_FINITE_REPLAY_EVENT")),
        }
        let next_bytes = self
            .retained_bytes
            .checked_add(onlyalpha_json::compact_len(&record.0))
            .filter(|bytes| self.next_open || *bytes <= FINITE_MEMORY_LIMIT)
            .ok_or_else(|| err("BROKER_MEMORY_BUDGET"))?;
        self.history
            .try_reserve(1)
            .map_err(|_| err("BROKER_MEMORY_BUDGET"))?;
        let previous = self
            .history
            .last()
            .map_or(GENESIS_HEAD, Record::fingerprint);
        apply_record(
            &mut self.state,
            &self.scope,
            self.capacity,
            self.history.len() as u64 + 1,
            previous,
            &record.0,
        )?;
        self.history.push(record);
        self.retained_bytes = next_bytes;
        Ok(())
    }
}

fn decode_intent_event(event: &Value) -> Result<ReadyIntent, Error> {
    let intent = ReadyIntent::decode(&event["intent"])?;
    if let Some(at) = event.get("admitted_at") {
        intent.at_admission(at)
    } else {
        Ok(intent)
    }
}

fn verify_finite_intent(event: &Value, runtime: &impl FiniteRuntimeReader) -> Result<(), Error> {
    row(event, &["kind", "intent", "admitted_at"])?;
    let original = decode_intent_event(event)?;
    let receipt = runtime.simulation_replay_intent(&original.command)?.0;
    if original != receipt {
        return Err(err("BROKER_FINITE_REPLAY_INTENT"));
    }
    Ok(())
}
