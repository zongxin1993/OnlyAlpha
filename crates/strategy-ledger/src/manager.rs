use crate::model::*;
use bigdecimal::Zero;
use onlyalpha_domain::execution_history::{
    CommandJournal, ExecutionHistory, HistoryError, ReceiptIndex,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn history_error(error: HistoryError) -> Error {
    Error(format!("LEDGER_HISTORY_{error:?}"))
}

#[cfg(test)]
std::thread_local! {
    pub(crate) static STATE_CONSTRUCTIONS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    pub(crate) static RECOVERY_COMMAND_APPLICATIONS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}
// One immutable representation bundle for this exact accepted Ledger state.
// It is data only and never establishes a Runtime source or Ready proof.
pub(crate) struct CachedCheckpoint {
    pub(crate) bytes: Vec<u8>,
    pub(crate) fingerprint: String,
    pub(crate) record: std::sync::Arc<Value>,
}

#[derive(Clone)]
pub struct Manager {
    pub(crate) config: Value,
    pub(crate) precision: u8,
    pub(crate) ledgers: BTreeMap<String, Ledger>,
    pub(crate) receipts: ReceiptIndex<String>,
    pub(crate) aliases: ReceiptIndex<String>,
    // Observed attribution includes reservations and non-booked stale Fill observations.
    pub(crate) orders: ReceiptIndex<String>,
    // Only booked Trades establish the relation used by fee adjustments.
    pub(crate) trades: ReceiptIndex<String, (String, String)>,
    pub(crate) allocation_owners: ReceiptIndex<String, Value>,
    pub(crate) journal: CommandJournal,
    pub(crate) timeline: LedgerRows,
    pub(crate) sequence: u64,
    pub(crate) now: Option<num_bigint::BigInt>,
    pub(crate) trading_day: Option<String>,
    pub(crate) day_index: Option<u64>,
    pub(crate) checkpoint_cache: std::sync::OnceLock<std::sync::Arc<CachedCheckpoint>>,
}
impl Manager {
    pub fn new_finite_cash(config: Value) -> Result<Self, Error> {
        if config["schema_version"] != 1 {
            return Err(err("LEDGER_FINITE_CASH_CONTEXT"));
        }
        Self::segmented(config, "LEDGER_FINITE_CASH_CONTEXT")
    }

    /// 仅由已绑定冻结分钟输入的单簇现货或永续回放装配方选择。
    pub fn new_minute_replay(config: Value) -> Result<Self, Error> {
        if (config["schema_version"] != 2 && config["schema_version"] != 3)
            || config.get("position_configuration").is_none()
        {
            return Err(err("LEDGER_MINUTE_CONTEXT"));
        }
        Self::segmented(config, "LEDGER_MINUTE_CONTEXT")
    }

    fn segmented(config: Value, context: &'static str) -> Result<Self, Error> {
        let mut owner = Self::new(config)?;
        if owner.config["runtime_kind"] != "BACKTEST" || owner.ledgers.len() != 1 {
            return Err(err(context));
        }
        owner.journal =
            CommandJournal::Segmented(ExecutionHistory::new("STRATEGY_LEDGER", &owner.config));
        Ok(owner)
    }
    pub fn new(mut config: Value) -> Result<Self, Error> {
        let mut shape = config.clone();
        let perpetual = config["schema_version"] == 2;
        let spot = config["schema_version"] == 3;
        if spot {
            fingerprint(&config["position_configuration"])?;
        }
        if perpetual || spot {
            shape["schema_version"] = json!(1);
            if let Some(p) = shape
                .as_object_mut()
                .and_then(|r| r.remove("position_configuration"))
            {
                fingerprint(&p)?;
            }
        }
        let c = row(
            &shape,
            &[
                "engine",
                "runtime",
                "account",
                "generation",
                "runtime_kind",
                "currency",
                "account_initial_cash",
                "capitals",
            ],
        )?;
        for f in ["engine", "runtime", "account", "generation"] {
            id(&c[f])?;
        }
        if ((perpetual || spot) && c["runtime_kind"] != "BACKTEST")
            || !matches!(text(&c["runtime_kind"])?, "BACKTEST" | "SIM" | "LIVE")
        {
            return Err(err("LEDGER_RUNTIME_KIND"));
        }
        let currency = onlyalpha_domain::value::OnlyCurrency::from_record(&c["currency"])?;
        use onlyalpha_domain::base::OnlyDomainModel;
        if currency.to_record() != c["currency"] {
            return Err(err("LEDGER_CURRENCY_NONCANONICAL"));
        }
        let p = currency.precision();
        let initial = nonnegative(&c["account_initial_cash"], p)?;
        let capitals = c["capitals"]
            .as_object()
            .filter(|a| !a.is_empty() && a.len() <= 64)
            .ok_or_else(|| err("LEDGER_CAPITALS"))?;
        let mut ledgers = BTreeMap::new();
        let mut normalized = serde_json::Map::new();
        let mut sum = Decimal::zero();
        for (cluster, amount) in capitals {
            id(&json!(cluster))?;
            let amount = nonnegative(amount, p)?;
            sum += &amount;
            normalized.insert(cluster.clone(), json!(formatted(&amount, p)));
            let mut ledger = Ledger::new(amount, p);
            if perpetual {
                ledger.funding = Some(Decimal::zero());
            }
            ledgers.insert(cluster.clone(), ledger);
        }
        if sum != initial {
            return Err(err("LEDGER_CAPITAL_SUM"));
        }
        config["account_initial_cash"] = json!(formatted(&initial, p));
        config["capitals"] = Value::Object(normalized);
        Ok(Self {
            config,
            precision: p,
            ledgers,
            receipts: ReceiptIndex::default(),
            aliases: ReceiptIndex::default(),
            orders: ReceiptIndex::default(),
            trades: ReceiptIndex::default(),
            allocation_owners: ReceiptIndex::default(),
            journal: CommandJournal::Continuous(Vec::new()),
            timeline: LedgerRows::default(),
            sequence: 0,
            now: None,
            trading_day: None,
            day_index: None,
            checkpoint_cache: std::sync::OnceLock::new(),
        })
    }
    pub fn snapshot(&self, cluster: &str) -> Result<Value, Error> {
        let ledger = self
            .ledgers
            .get(cluster)
            .ok_or_else(|| err("LEDGER_SCOPE"))?;
        let mut v = ledger.snapshot(self.precision);
        self.marker_spot_valuation(ledger, &mut v);
        for f in ["engine", "runtime", "account", "generation", "currency"] {
            v[f] = self.config[f].clone();
        }
        v["cluster"] = json!(cluster);
        v["runtime_sequence"] = json!(self.sequence);
        v["trading_day"] = json!(self.trading_day);
        v["day_index"] = json!(self.day_index);
        Ok(v)
    }
    pub fn equity_occurrences(&self) -> impl Iterator<Item = &Value> {
        self.timeline.iter().map(std::sync::Arc::as_ref)
    }
    /// Detached current lines and economic versions for every configured Cluster.
    /// This data-only query omits history; it supplies no Ready/source proof.
    pub fn valuation_view(&self) -> Value {
        Value::Object(
            self.ledgers
                .iter()
                .map(|(cluster, ledger)| {
                    let lines = ledger
                        .lines
                        .iter()
                        .map(|(instrument, line)| (instrument.clone(), line.record(self.precision)))
                        .collect::<serde_json::Map<_, _>>();
                    (
                        cluster.clone(),
                        json!({"lines":lines,"economic_version":ledger.economic_version}),
                    )
                })
                .collect(),
        )
    }
    pub fn state(&self) -> Value {
        #[cfg(test)]
        STATE_CONSTRUCTIONS.with(|count| count.set(count.get() + 1));
        let ledgers = self
            .ledgers
            .iter()
            .map(|(cluster, ledger)| {
                let mut record = ledger.record(self.precision);
                self.marker_spot_valuation(ledger, &mut record["snapshot"]);
                (cluster.clone(), record)
            })
            .collect::<BTreeMap<_, _>>();
        let mut state = json!({
            "schema_version":1,"config":self.config,"ledgers":ledgers,
            "trades":self.trades.iter().collect::<BTreeMap<_,_>>(),
            "timeline":self.timeline.iter().map(std::sync::Arc::as_ref).collect::<Vec<_>>(),
            "allocation_owners":self.allocation_owners.iter().collect::<BTreeMap<_,_>>(),
            "sequence":self.sequence,"time":self.now.as_ref().map(|n|n.to_string().parse::<onlyalpha_json::Number>().expect("integer")),
            "trading_day":self.trading_day,"day_index":self.day_index
        });
        state["receipts"] = self.receipts.record();
        state["aliases"] = self.aliases.record();
        state["orders"] = self.orders.record();
        state
    }
    fn marker_spot_valuation(&self, ledger: &Ledger, snapshot: &mut Value) {
        if self.config["schema_version"] != 3 {
            return;
        }
        let unpriced_fee = ledger
            .fee_entries
            .iter()
            .filter_map(|row| row["asset_fees"].as_array())
            .flatten()
            .any(|fee| fee["amount"]["currency"] != self.config["currency"]);
        if unpriced_fee {
            snapshot["valuation_status"] = json!("UNAVAILABLE");
            for key in [
                "equity",
                "net_pnl",
                "fees",
                "simple_return",
                "high_water_mark",
                "drawdown",
                "maximum_drawdown",
            ] {
                snapshot[key] = Value::Null;
            }
        }
    }
    /// 仅由绑定的 Position 和冻结的来源原件推导资金费流水。
    pub fn apply_funding(
        &mut self,
        input: &Value,
        effect: &onlyalpha_position::FundingEffect,
    ) -> Result<Outcome, Error> {
        let flow = effect.record();
        if input["op"] != "FUNDING"
            || self.config["position_configuration"] != effect.position_configuration()
            || self.config["account"] != flow["account"]
            || input["cluster"] != flow["cluster"]
            || self.config["schema_version"] != 2
        {
            return Err(err("LEDGER_FUNDING_PRODUCER_SCOPE"));
        }
        let mut command = input.clone();
        command["payload"] = json!({"schema_version":1,"cashflow":flow["cashflow"],"source_fact":flow["source_fact"],"amount":flow["amount"],"funding_source":effect.reference(),"trade_lineage":effect.ledger_lineage()});
        let original = self
            .journal
            .iter()
            .find(|c| c["op"] == "FUNDING" && c["payload"]["cashflow"] == flow["cashflow"])
            .cloned();
        if let Some(original) = original {
            let mut retained = original.as_ref().clone();
            retained["command_id"] = command["command_id"].clone();
            if retained != command {
                return Err(err("LEDGER_FUNDING_IDENTITY_CONFLICT"));
            }
            return self.apply_inner(&command);
        }
        let mut lineage = BTreeMap::new();
        for original in self.journal.iter() {
            let p = &original["payload"];
            if original["op"] != "TRADE" {
                continue;
            }
            let trade = text(&p["trade"])?;
            if let Some((cluster, order)) = self.trades.get(trade) {
                if original["cluster"] != *cluster || p["order"] != *order {
                    return Err(err("LEDGER_FUNDING_SOURCE_RELATION"));
                }
                lineage.entry(trade.to_owned()).or_insert_with(||json!({"cluster":original["cluster"],"order":p["order"],"execution":p["execution"],"venue_trade":p["venue_trade"],"sequence":p["source_sequence"],"cause":original["cause"],"time":original["time"],"allocation_evidence":p["allocation_evidence"],"trade_evidence":p["trade_evidence"]}));
            } else if p["instrument"] == flow["instrument"] {
                return Err(err("LEDGER_FUNDING_SOURCE_RELATION"));
            }
        }
        if lineage.len() != self.trades.len()
            || effect.ledger_lineage() != hash(&serde_json::to_value(lineage)?)
        {
            return Err(err("LEDGER_FUNDING_SOURCE_RELATION"));
        }
        self.apply_inner(&command)
    }
    /// 显式永续 TRADE 的原输入身份只由实际已应用的 Position 成交签发。
    pub fn apply_position_trade(
        &mut self,
        input: &Value,
        original: &onlyalpha_position::TradeEvidence,
    ) -> Result<Outcome, Error> {
        let evidence = original
            .verify_projection(&self.config, input, true)
            .map_err(|e| Error(e.0))?;
        let mut command = input.clone();
        if command["payload"]
            .get("trade_evidence")
            .is_some_and(|old| old != evidence)
        {
            return Err(err("LEDGER_TRADE_EVIDENCE_CONFLICT"));
        }
        command["payload"]["trade_evidence"] = json!(evidence);
        self.apply_inner(&command)
    }
    pub fn apply(&mut self, input: &Value) -> Result<Outcome, Error> {
        if self.config["schema_version"] == 2 && input["op"] == "TRADE" {
            return Err(err("LEDGER_TRADE_PRODUCER_REQUIRED"));
        }
        if input["op"] == "FUNDING" {
            return Err(err("LEDGER_FUNDING_PRODUCER_REQUIRED"));
        }
        self.apply_inner(input)
    }
    fn apply_inner(&mut self, input: &Value) -> Result<Outcome, Error> {
        #[cfg(test)]
        RECOVERY_COMMAND_APPLICATIONS.with(|count| count.set(count.get() + 1));
        if onlyalpha_json::compact_len(input) > 65536 {
            return Err(err("LEDGER_COMMAND_BOUND"));
        }
        let r = row(
            input,
            &[
                "engine",
                "runtime",
                "account",
                "generation",
                "cluster",
                "command_id",
                "cause",
                "time",
                "runtime_sequence",
                "trading_day",
                "day_index",
                "op",
                "payload",
            ],
        )?;
        for f in ["engine", "runtime", "account", "generation"] {
            if r[f] != self.config[f] {
                return Err(err("LEDGER_CONTEXT_CONFLICT"));
            }
        }
        let cluster = id(&r["cluster"])?;
        if !self.ledgers.contains_key(&cluster) {
            return Err(err("LEDGER_SCOPE"));
        }
        let cid = id(&r["command_id"])?;
        fingerprint(&r["cause"])?;
        let t = time(&r["time"])?;
        let seq = uint(&r["runtime_sequence"])?;
        day(&r["trading_day"])?;
        let di = uint(&r["day_index"])?;
        let op = text(&r["op"])?;
        if op == "TRADE"
            && (self.config["schema_version"] == 2) != r["payload"].get("trade_evidence").is_some()
        {
            return Err(err("LEDGER_TRADE_EVIDENCE_PROFILE"));
        }
        if op == "TRADE"
            && (self.config["schema_version"] == 3) != r["payload"].get("spot_settlement").is_some()
        {
            return Err(err("LEDGER_SPOT_TRADE_PROFILE"));
        }
        let mut cmd = input.clone();
        cmd["payload"] = normalize(op, &r["payload"], self.precision)?;
        let h = hash(&cmd);
        if let Some(old) = self.receipts.get(&cid) {
            return Ok(outcome(if old == &h {
                Status::Duplicate
            } else {
                Status::Conflict
            }));
        }
        let admission = !self.journal.is_segmented() && matches!(op, "RESERVE" | "ACTIVATE");
        if admission
            && (self.journal.len() >= MAX_COMMANDS
                || self
                    .journal
                    .iter()
                    .map(|v| onlyalpha_json::compact_len(v))
                    .sum::<usize>()
                    + onlyalpha_json::compact_len(&cmd)
                    > 8 * 1024 * 1024)
        {
            return Err(err("LEDGER_JOURNAL_BOUND"));
        }
        let p = &cmd["payload"];
        let fields: &[(&str, &str)] = match op {
            "RESERVE" => &[("reservation", "reservation"), ("reserved_order", "order")],
            "TRADE" => &[
                ("trade", "trade"),
                ("execution", "execution"),
                ("venue_trade", "venue_trade"),
                ("fee_instruction", "fee_instruction"),
            ],
            "FEE" => &[
                ("fee_instruction", "fee_instruction"),
                ("source_fact", "source_fact"),
            ],
            "CASH_FLOW" | "FUNDING" => &[("cashflow", "cashflow"), ("source_fact", "source_fact")],
            "VALUATION" => &[("valuation", "valuation")],
            "SETTLEMENT" => &[("settlement", "instruction")],
            _ => &[],
        };
        let aliases = fields
            .iter()
            .map(|(family, f)| Ok(key(family, text(&p[*f])?)))
            .collect::<Result<Vec<_>, Error>>()?;
        let mut semantic = cmd.clone();
        semantic
            .as_object_mut()
            .expect("record")
            .remove("command_id");
        let sh = hash(&semantic);
        let known = aliases
            .iter()
            .filter_map(|k| self.aliases.get(k))
            .collect::<Vec<_>>();
        if known.iter().any(|old| *old != &sh)
            || (!known.is_empty() && known.len() != aliases.len())
        {
            return Ok(outcome(Status::Conflict));
        }
        if matches!(op, "TRADE" | "RESERVE" | "FEE")
            && self
                .orders
                .get(text(&p["order"])?)
                .is_some_and(|c| c != &cluster)
        {
            return Ok(outcome(Status::Conflict));
        }
        if op == "FEE" {
            let relation = self.trades.get(text(&p["trade"])?);
            if !relation.is_some_and(|(owner, order)| owner == &cluster && p["order"] == *order) {
                return Err(err("LEDGER_FEE_SOURCE_RELATION"));
            }
        }
        let duplicate = !known.is_empty();
        let mut candidate = self.clone();
        let status = if duplicate {
            Status::Duplicate
        } else {
            if seq <= self.sequence {
                return Err(err("LEDGER_RUNTIME_SEQUENCE"));
            }
            if self.day_index.is_some_and(|old| di < old)
                || (self.day_index == Some(di)
                    && self.trading_day.as_ref() != Some(&text(&r["trading_day"])?.to_owned()))
            {
                return Err(err("LEDGER_CALENDAR_REGRESSION_OR_CONFLICT"));
            }
            if self.day_index.is_some_and(|old| di > old)
                && self
                    .trading_day
                    .as_deref()
                    .is_some_and(|old| text(&r["trading_day"]).is_ok_and(|new| new <= old))
            {
                return Err(err("LEDGER_CALENDAR_REGRESSION_OR_CONFLICT"));
            }
            if self.day_index != Some(di) {
                for l in candidate.ledgers.values_mut() {
                    l.day_start = l.equity();
                    l.day_external = l.external.clone();
                    l.day_flow_occurred = false;
                }
                candidate.day_index = Some(di);
                candidate.trading_day = Some(text(&r["trading_day"])?.into());
            }
            if op != "TRADE" && self.now.as_ref().is_some_and(|old| t < *old) {
                return Err(err("LEDGER_TIME_REGRESSION"));
            }
            let status = candidate.transition(&cluster, op, p, &t, seq)?;
            if status == Status::Duplicate {
                candidate = self.clone();
            } else {
                candidate.sequence = seq;
                candidate.now = Some(
                    candidate
                        .now
                        .as_ref()
                        .map_or(t.clone(), |old| old.max(&t).clone()),
                );
                let l = candidate.ledgers.get_mut(&cluster).expect("scope");
                l.refresh();
                l.validate()?;
                if self.journal.is_segmented()
                    && matches!(op, "TRADE" | "RELEASE")
                    && let Some(rid) = p["reservation"].as_str()
                {
                    l.archive_terminal(rid).map_err(history_error)?;
                }
                let snap = candidate.snapshot(&cluster)?;
                candidate.timeline.push(std::sync::Arc::new(json!({"sequence":seq,"cluster":cluster,"time":input["time"],"cause":input["cause"],"snapshot":snap,"status":format!("{status:?}")})));
            }
            status
        };
        // A terminal redelivery may have reset candidate from self above.
        // Every retained receipt/journal append changes its canonical bytes.
        let _ = candidate.checkpoint_cache.take();
        candidate.receipts.bind(cid, h).map_err(history_error)?;
        for a in aliases {
            candidate
                .aliases
                .bind(a, sh.clone())
                .map_err(history_error)?;
        }
        // 重送只新增回执。原序号留在完整命令中，段内水位只跟随实际发生的账本事件。
        let event_sequence = (status != Status::Duplicate).then_some(seq);
        candidate
            .journal
            .try_push(std::sync::Arc::new(cmd), event_sequence, candidate.sequence)
            .map_err(history_error)?;
        if admission && candidate.aliases.len() > 16384 {
            return Err(err("LEDGER_ALIAS_BOUND"));
        }
        // Reuse the owning checkpoint encoder/bound, so every accepted state is recoverable.
        if admission {
            for l in candidate.ledgers.values() {
                l.validate_admission()?;
            }
            if candidate.checkpoint()?.0.len() > MAX_CHECKPOINT {
                return Err(err("LEDGER_CHECKPOINT_BOUND"));
            }
        }
        let fact = if status == Status::Duplicate {
            None
        } else {
            Some(
                json!({"schema_version":1,"runtime_sequence":seq,"cause":input["cause"],"op":op,"snapshot":candidate.snapshot(&cluster)?}),
            )
        };
        *self = candidate;
        Ok(Outcome { status, fact })
    }
    fn transition(
        &mut self,
        c: &str,
        op: &str,
        p: &Value,
        t: &num_bigint::BigInt,
        sequence: u64,
    ) -> Result<Status, Error> {
        let precision = self.precision;
        if op == "TRADE" {
            let identity = id(&p["after"]["identity"])?;
            let owner = json!([c, p["instrument"], p["after"]["cycle"]]);
            if self
                .allocation_owners
                .get(&identity)
                .is_some_and(|old| old != &owner)
            {
                return Err(err("LEDGER_ALLOCATION_OWNER_CONFLICT"));
            }
            self.allocation_owners
                .bind(identity, owner)
                .map_err(history_error)?;
        }
        let l = self.ledgers.get_mut(c).expect("scope");
        if l.lifecycle == "CLOSED" {
            return Err(err("LEDGER_CLOSED"));
        }
        match op {
            "ACTIVATE" => {
                if l.lifecycle != "CREATED" {
                    return Err(err("LEDGER_ACTIVATION_STATE"));
                }
                l.lifecycle = "ACTIVE".into();
            }
            "CLOSE" => {
                if l.reserved() != Decimal::zero()
                    || l.lines
                        .values()
                        .any(|v| v.allocation.quantity != Decimal::zero())
                {
                    return Err(err("LEDGER_CLOSE_NOT_FLAT"));
                }
                l.lifecycle = "CLOSED".into();
            }
            "RESERVE" => {
                if !l.ready() {
                    return Err(err("LEDGER_RESERVE_BLOCKED"));
                }
                let amount = nonnegative(&p["amount"], precision)?;
                if (l.funding.is_none() && amount.is_zero()) || amount > l.available() {
                    return Err(err("LEDGER_INSUFFICIENT_CASH"));
                }
                let rid = id(&p["reservation"])?;
                let order = id(&p["order"])?;
                if l.reservation(&rid).is_some() || self.orders.get(&order).is_some() {
                    return Err(err("LEDGER_RESERVATION_CONFLICT"));
                }
                l.reservations.insert(
                    rid,
                    Reservation {
                        order: order.clone(),
                        original: amount.clone(),
                        consumed: Decimal::zero(),
                        remaining: amount.clone(),
                        released: Decimal::zero(),
                        sent: false,
                        acknowledged: false,
                        unknown: false,
                        cancel_pending: false,
                        terminal_outcome: None,
                    },
                );
                self.orders.bind(order, c.into()).map_err(history_error)?;
                l.entry(op, -amount, false, p, sequence, precision);
            }
            "STAGE" | "RELEASE" => {
                let rid = text(&p["reservation"])?;
                let r = l
                    .reservation(rid)
                    .ok_or_else(|| err("LEDGER_RESERVATION_UNKNOWN"))?;
                if op == "STAGE" {
                    if r.terminal_outcome.is_some()
                        || (l.funding.is_none() && r.remaining.is_zero())
                    {
                        return Err(err("LEDGER_RESERVATION_TERMINAL"));
                    }
                    let r = l.reservation_mut(rid)?;
                    match text(&p["stage"])? {
                        "SENT_TO_BROKER" => {
                            if r.sent {
                                return Err(err("LEDGER_STAGE_REGRESSION"));
                            }
                            r.sent = true;
                        }
                        "SUBMIT_UNKNOWN" => {
                            r.sent = true;
                            r.unknown = true;
                        }
                        "BROKER_ACKNOWLEDGED" => {
                            r.sent = true;
                            r.acknowledged = true;
                            r.unknown = false;
                        }
                        "CANCEL_REQUESTED" => {
                            if !r.sent {
                                return Err(err("LEDGER_CANCEL_BEFORE_SEND"));
                            }
                            r.cancel_pending = true;
                        }
                        _ => return Err(err("LEDGER_STAGE")),
                    }
                } else {
                    let observed = text(&p["outcome"])?;
                    if let Some(old) = &r.terminal_outcome {
                        return if old == observed {
                            Ok(Status::Duplicate)
                        } else {
                            Err(err("LEDGER_TERMINAL_CONFLICT"))
                        };
                    }
                    let r = l.reservation_mut(rid)?;
                    if observed == "UNKNOWN" {
                        r.sent = true;
                        r.unknown = true;
                        r.cancel_pending = true;
                    } else {
                        if !(matches!(
                            observed,
                            "NOT_SENT" | "CANCELLED" | "REJECTED" | "EXPIRED" | "FAILED"
                        ) || self.config["schema_version"] == 3 && observed == "FILLED")
                            || (observed == "NOT_SENT" && r.sent)
                        {
                            return Err(err("LEDGER_RELEASE_UNPROVEN"));
                        }
                        let released = r.remaining.clone();
                        r.released += &released;
                        r.remaining = Decimal::zero();
                        r.unknown = false;
                        r.cancel_pending = false;
                        r.terminal_outcome = Some(observed.into());
                        l.entry("RELEASE", released, false, p, sequence, precision);
                    }
                }
            }
            "FUNDING" => {
                let accrued = l
                    .funding
                    .as_mut()
                    .ok_or_else(|| err("LEDGER_FUNDING_CONFIGURATION"))?;
                let amount = money(&p["amount"], precision)?;
                *accrued += &amount;
                l.cash += &amount;
                l.economic_version += 1;
                l.entry(op, amount, true, p, sequence, precision);
            }
            "CASH_FLOW" => {
                let amount = money(&p["amount"], precision)?;
                if amount < Decimal::zero() && (!l.ready() || -amount.clone() > l.available()) {
                    return Err(err("LEDGER_WITHDRAWAL_BLOCKED"));
                }
                l.cash += &amount;
                l.external += &amount;
                l.external_occurred = true;
                l.day_flow_occurred = true;
                l.economic_version += 1;
                l.entry(op, amount, true, p, sequence, precision);
            }
            "FEE" => {
                let fee =
                    nonnegative(&p["charges"], precision)? - nonnegative(&p["rebates"], precision)?;
                l.cash -= &fee;
                l.fees += &fee;
                l.economic_version += 1;
                l.fee_entries.push(std::sync::Arc::new(p.clone()));
                l.entry(op, -fee, true, p, sequence, precision);
            }
            "TRADE" => {
                if l.lifecycle != "ACTIVE" {
                    return Err(err("LEDGER_TRADE_LIFECYCLE"));
                }
                let source = uint(&p["source_sequence"])?;
                if l.trade_sequence.is_some_and(|s| source <= s)
                    || self.now.as_ref().is_some_and(|old| t < old)
                {
                    l.flags.insert("STALE_TRADE".into());
                    // Observation proves ownership even when economics require reconciliation.
                    self.orders
                        .bind(id(&p["order"])?, c.into())
                        .map_err(history_error)?;
                    return Ok(Status::Stale);
                }
                if self.config["schema_version"] == 3 {
                    let quote_fee = p["spot_fees"]
                        .as_array()
                        .expect("validated spot fees")
                        .iter()
                        .filter(|fee| fee["amount"]["currency"] == self.config["currency"])
                        .try_fold(Decimal::zero(), |sum, fee| {
                            Ok::<_, Error>(sum + nonnegative(&fee["amount"]["amount"], precision)?)
                        })?;
                    if quote_fee != nonnegative(&p["charges"], precision)? {
                        return Err(err("LEDGER_SPOT_FEE_AMOUNT"));
                    }
                }
                l.trade(p, precision, sequence)?;
                self.orders
                    .bind(id(&p["order"])?, c.into())
                    .map_err(history_error)?;
                self.trades
                    .bind(id(&p["trade"])?, (c.into(), id(&p["order"])?))
                    .map_err(history_error)?;
            }
            "SETTLEMENT" => {
                let line = l
                    .lines
                    .get_mut(&instrument(&p["instrument"])?)
                    .ok_or_else(|| err("LEDGER_SETTLEMENT_ALLOCATION_UNKNOWN"))?;
                if line.allocation.record(precision) != p["before"]
                    || line.allocation.evidence != text(&p["before_evidence"])?
                {
                    return Err(err("LEDGER_SETTLEMENT_BEFORE_CONFLICT"));
                }
                let next = uint(&p["before"]["version"])?
                    .checked_add(1)
                    .ok_or_else(|| err("LEDGER_SETTLEMENT_VERSION"))?;
                let mut unchanged = p["after"].clone();
                unchanged["version"] = p["before"]["version"].clone();
                if unchanged != p["before"] || p["after"]["version"] != next {
                    return Err(err("LEDGER_SETTLEMENT_ECONOMIC_CHANGE"));
                }
                line.allocation.version = next;
                line.allocation.evidence = text(&p["allocation_evidence"])?.into();
            }
            "VALUATION" => l.valuation(p, precision)?,
            _ => return Err(err("LEDGER_OP_UNSUPPORTED")),
        }
        Ok(Status::Applied)
    }
}

#[cfg(test)]
mod valuation_view_work_tests {
    use super::*;
    #[test]
    fn current_valuation_view_is_detached_complete_and_does_not_construct_historical_state() {
        let mut manager=Manager::new(json!({"schema_version":1,"engine":"e","runtime":"r","account":"a","generation":"g","runtime_kind":"BACKTEST","currency":{"schema_version":1,"code":"USD","precision":2,"currency_type":"FIAT"},"account_initial_cash":"2000.00","capitals":{"c1":"1000.00","c2":"1000.00"}})).unwrap();
        for n in 1..=16_u64 {
            let cluster = if n % 2 == 0 { "c2" } else { "c1" };
            let command = json!({"schema_version":1,"engine":"e","runtime":"r","account":"a","generation":"g","cluster":cluster,"command_id":format!("cash-{n}"),"cause":"a".repeat(64),"time":n,"runtime_sequence":n,"trading_day":"2026-10-19","day_index":1,"op":"CASH_FLOW","payload":{"schema_version":1,"cashflow":format!("flow-{n}"),"source_fact":format!("source-{n}"),"amount":"1.00"}});
            manager.apply(&command).unwrap();
        }
        let state = manager.state();
        let original = manager.checkpoint().unwrap();
        let expected=Value::Object(state["ledgers"].as_object().unwrap().iter().map(|(cluster,ledger)|(cluster.clone(),json!({"lines":ledger["lines"],"economic_version":ledger["snapshot"]["economic_version"]}))).collect());
        STATE_CONSTRUCTIONS.with(|count| count.set(0));
        let mut view = manager.valuation_view();
        assert_eq!(
            STATE_CONSTRUCTIONS.with(std::cell::Cell::get),
            0,
            "valuation-only data must not create full timeline/receipt/history DTOs"
        );
        assert_eq!(view, expected);
        assert_eq!(view.as_object().unwrap().len(), 2);
        assert_eq!(view["c1"]["economic_version"], 8);
        assert_eq!(view["c2"]["economic_version"], 8);
        view["c1"]["lines"] = json!({"detached":"mutated"});
        assert_eq!(
            manager.checkpoint().unwrap(),
            original,
            "a returned current view cannot mutate canonical owner state or bytes"
        );
    }
}
