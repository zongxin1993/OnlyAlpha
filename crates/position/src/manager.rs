use crate::{checkpoint::Retained, model::*};
use bigdecimal::Zero;
use onlyalpha_domain::{
    base::OnlyDomainModel,
    value::{OnlyMoney, OnlyPrice, OnlyQuantity},
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, OnceLock},
};

/// Immutable representation of the exact original Position checkpoint.
/// It contains no execution, Runtime source or Ready authority.
#[derive(Debug)]
pub(crate) struct CachedCheckpoint {
    pub(crate) bytes: Vec<u8>,
    pub(crate) fingerprint: String,
    pub(crate) record: Arc<Value>,
    // 只保存从这份不可变日志重放成功的账户成交关系，绝不缓存标记或估值结果。
    pub(crate) valuation_trades: OnceLock<Arc<Value>>,
}
#[derive(Clone, Debug)]
pub struct Manager {
    pub(crate) config: Value,
    pub(crate) instruments: BTreeMap<String, Instrument>,
    pub(crate) currency: onlyalpha_domain::value::OnlyCurrency,
    pub(crate) clusters: BTreeSet<String>,
    pub(crate) state: State,
    pub(crate) finite: Option<crate::PositionPrefix>,
    pub(crate) minute: Option<onlyalpha_domain::execution_history::ExecutionHistory>,
    pub(crate) checkpoint_cache: OnceLock<Arc<CachedCheckpoint>>,
}
#[cfg(test)]
std::thread_local! {
    // Counts actual complete state JSON construction, not a view call or a grant.
    pub(crate) static FULL_STATE_CONSTRUCTIONS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}
impl Manager {
    pub fn new(config: Value) -> Result<Self, Error> {
        if onlyalpha_json::compact_len(&config) > 16384 {
            return Err(err("POSITION_CONFIG_BOUND"));
        }
        let mut shape = config.clone();
        if config["schema_version"] == 3 {
            shape["schema_version"] = json!(1);
        }
        if config["schema_version"] == 2 {
            shape["schema_version"] = json!(1);
            if let Some(t) = shape
                .as_object_mut()
                .and_then(|r| r.remove("funding_rules"))
            {
                fingerprint(&t["source_cut_sha256"])?;
                fingerprint(&t["market_binding"])?;
            }
        }
        let r = row(
            &shape,
            &[
                "engine",
                "runtime",
                "account",
                "gateway",
                "generation",
                "currency",
                "clusters",
                "instruments",
            ],
        )?;
        for k in ["engine", "runtime", "account", "gateway", "generation"] {
            id(&r[k])?;
        }
        let currency = currency(&r["currency"])?;
        let mut clusters = BTreeSet::new();
        let list = r["clusters"]
            .as_array()
            .filter(|a| !a.is_empty() && a.len() <= 32)
            .ok_or_else(|| err("POSITION_CLUSTERS_BOUND"))?;
        for c in list {
            if !clusters.insert(id(c)?) {
                return Err(err("POSITION_DUPLICATE_CLUSTER"));
            }
        }
        let list = r["instruments"]
            .as_array()
            .filter(|a| !a.is_empty() && a.len() <= 32)
            .ok_or_else(|| err("POSITION_INSTRUMENTS_BOUND"))?;
        let mut instruments = BTreeMap::new();
        for v in list {
            let (key, spec) = instrument(v)?;
            if instruments.insert(key, spec).is_some() {
                return Err(err("POSITION_DUPLICATE_INSTRUMENT"));
            }
        }
        Ok(Self {
            config,
            instruments,
            currency,
            clusters,
            state: State::default(),
            finite: None,
            minute: None,
            checkpoint_cache: OnceLock::new(),
        })
    }
    pub(crate) fn spec(&self, i: &str) -> Result<&Instrument, Error> {
        self.instruments
            .get(i)
            .ok_or_else(|| err("POSITION_UNKNOWN_INSTRUMENT"))
    }
    pub(crate) fn cluster_id(&self, v: &Value) -> Result<String, Error> {
        let c = id(v)?;
        if !self.clusters.contains(&c) {
            return Err(err("POSITION_CLUSTER_SCOPE"));
        }
        Ok(c)
    }
    pub(crate) fn blocked(&self, i: &str) -> bool {
        self.state.stale.contains_key(i)
            || self
                .state
                .brokers
                .get(i)
                .is_some_and(|v| v["blocking"] == true)
    }
    fn reservations_for(&self, instrument: &str) -> impl Iterator<Item = &Reservation> {
        self.state
            .reservations
            .values()
            .map(std::ops::Deref::deref)
            .filter(move |r| r.instrument == instrument)
    }
    pub(crate) fn holds(&self, i: &str, c: Option<&str>, local: bool) -> Decimal {
        self.state
            .reservations
            .live()
            .filter(|r| {
                r.instrument == i && c.is_none_or(|c| r.cluster == c) && (!local || r.local())
            })
            .fold(Decimal::zero(), |n, r| n + &r.remaining)
    }
    pub(crate) fn restrictions(&self, i: &str) -> Result<Decimal, Error> {
        let mut q = Decimal::zero();
        for r in self
            .state
            .restrictions
            .values()
            .filter(|r| r["instrument"] == i)
        {
            let from = time(&r["from"])?;
            let until = if r["until"].is_null() {
                None
            } else {
                Some(time(&r["until"])?)
            };
            if from <= self.state.now && until.is_none_or(|t| self.state.now < t) {
                q += nonnegative(&r["quantity"])?;
            }
        }
        Ok(q)
    }
    pub(crate) fn account_available(&self, i: &str) -> Result<Decimal, Error> {
        if self.blocked(i) {
            return Ok(Decimal::zero());
        }
        let Some(b) = self.state.accounts.get(i) else {
            return Ok(Decimal::zero());
        };
        // Satisfy both independent constraints. Known ACK holds constrain local
        // tradable inventory but are already reflected in the Broker cap.
        let mut value =
            (&b.settled - self.restrictions(i)? - self.holds(i, None, false)).max(Decimal::zero());
        if let Some(broker) = self.state.brokers.get(i) {
            let cap = (nonnegative(&broker["snapshot"]["available"])? - self.holds(i, None, true))
                .max(Decimal::zero());
            value = value.min(cap);
        }
        Ok(value)
    }
    pub(crate) fn cluster_available(&self, c: &str, i: &str) -> Result<Decimal, Error> {
        let Some(b) = self.state.allocations.get(&(c.into(), i.into())) else {
            return Ok(Decimal::zero());
        };
        Ok((&b.settled - self.holds(i, Some(c), false))
            .max(Decimal::zero())
            .min(self.account_available(i)?))
    }
    pub fn account(&self, i: &str) -> Result<Value, Error> {
        let s = self.spec(i)?;
        self.state
            .accounts
            .get(i)
            .ok_or_else(|| err("POSITION_NOT_FOUND"))?
            .record(s, self.account_available(i)?, self.blocked(i))
    }
    pub fn cluster(&self, c: &str, i: &str) -> Result<Value, Error> {
        if !self.clusters.contains(c) {
            return Err(err("POSITION_CLUSTER_SCOPE"));
        }
        let s = self.spec(i)?;
        self.state
            .allocations
            .get(&(c.into(), i.into()))
            .ok_or_else(|| err("POSITION_ALLOCATION_NOT_FOUND"))?
            .record(s, self.cluster_available(c, i)?, self.blocked(i))
    }
    pub fn unallocated(&self, i: &str) -> Result<Option<Value>, Error> {
        let s = self.spec(i)?;
        self.state
            .allocations
            .get(&(String::new(), i.into()))
            .map(|b| b.record(s, Decimal::zero(), self.blocked(i)))
            .transpose()
    }
    pub fn reservation(&self, o: &str) -> Result<Value, Error> {
        self.state
            .reservations
            .get(o)
            .map(|r| r.record())
            .ok_or_else(|| err("POSITION_RESERVATION_NOT_FOUND"))
    }
    /// 与完整状态中的预留顺序和剩余量表示一致，保留已确认、待释放和零余额项。
    pub fn reservation_remainders(
        &self,
        instrument: &str,
    ) -> Result<impl Iterator<Item = (&str, String)>, Error> {
        self.spec(instrument)?;
        Ok(self
            .reservations_for(instrument)
            .map(|r| (r.cluster.as_str(), number(&r.remaining))))
    }
    fn current_exposure_rows(&self) -> (Vec<Value>, Vec<Value>) {
        let accounts: Vec<_> = self
            .state
            .accounts
            .keys()
            .map(|i| json!({"instrument":i,"snapshot":self.account(i).expect("validated state")}))
            .collect();
        let allocations:Vec<_>=self.state.allocations.iter().map(|((c,i),b)|json!({"cluster":if c.is_empty(){Value::Null}else{json!(c)},"instrument":i,"snapshot":b.record(&self.instruments[i],if c.is_empty(){Decimal::zero()}else{self.cluster_available(c,i).expect("validated state")},self.blocked(i)).expect("validated state")})).collect();
        (accounts, allocations)
    }
    /// Current owned books only, with the same availability and blocking rules
    /// as state(). This value is no source, admission or recovery authority.
    pub fn current_exposure(&self) -> Value {
        let (accounts, allocations) = self.current_exposure_rows();
        json!({"accounts":accounts,"allocations":allocations})
    }
    pub(crate) fn state_fields(&self) -> Value {
        let (accounts, allocations) = self.current_exposure_rows();
        json!({
            "sequence":self.state.sequence,
            "now":if self.state.sequence == 0 {Value::Null} else {json!(self.state.now.to_string())},
            "accounts":accounts, "allocations":allocations,
            "history":null, "reservations":null, "commands":null, "receipts":null,
            "restrictions":self.state.restrictions, "brokers":self.state.brokers,
            "stale":self.state.stale,
            "watermarks":self.state.watermarks.iter().map(|(i,(s,t,id))|json!([i,s,t.to_string(),id])).collect::<Vec<_>>()
        })
    }
    pub fn state(&self) -> Value {
        #[cfg(test)]
        FULL_STATE_CONSTRUCTIONS.with(|count| count.set(count.get() + 1));
        let mut state = self.state_fields();
        state["history"] = Value::Array(
            self.state
                .history
                .iter()
                .map(|row| (**row).clone())
                .collect(),
        );
        state["reservations"] = Value::Array(
            self.state
                .reservations
                .values()
                .map(|r| r.record())
                .collect(),
        );
        state["receipts"] = self.state.receipts.record();
        state["commands"] = self.state.commands.record();
        state
    }
    /// 仅用于已冻结的单标的现货或永续分钟回放，保留原成交及资金费规则。
    pub fn new_minute_replay(config: Value) -> Result<Self, Error> {
        let mut owner = Self::new(config)?;
        if !matches!(owner.config["schema_version"].as_u64(), Some(2 | 3))
            || owner.instruments.len() != 1
            || owner.clusters.len() != 1
        {
            return Err(err("POSITION_MINUTE_CONFIGURATION"));
        }
        owner.minute = Some(onlyalpha_domain::execution_history::ExecutionHistory::new(
            "POSITION",
            &owner.config,
        ));
        Ok(owner)
    }
    /// New-risk admission only. Existing accepted observations and close processing must continue.
    pub fn admit_new_risk(&self) -> Result<(), Error> {
        if self.finite.is_some() {
            return self.check_finite_capacity();
        }
        if let Some(history) = &self.minute {
            if self.state.allocations.len() > 256
                || self.state.reservations.len() > 512
                || self.state.commands.len() != history.len()
            {
                return Err(err("POSITION_CAPACITY"));
            }
            return Ok(());
        }
        if self.state.journal.len() >= MAX_JOURNAL
            || onlyalpha_json::measure(&self.state.journal, MAX_JOURNAL_BYTES).is_err()
            || self.state.allocations.len() + self.state.history.len() > 256
            || self.state.reservations.len() > 512
            || onlyalpha_json::measure(&self.state(), 8 * 1024 * 1024).is_err()
        {
            return Err(err("POSITION_CAPACITY"));
        }
        if self.checkpoint()?.0.len() > MAX_CHECKPOINT {
            return Err(err("POSITION_CAPACITY"));
        }
        Ok(())
    }
    pub fn apply(&mut self, command: &Value) -> Result<Outcome, Error> {
        if self.finite.is_some() {
            crate::finite::check_item(command)?;
        } else if onlyalpha_json::compact_len(command) > 16384 {
            return Err(err("POSITION_COMMAND_BOUND"));
        }
        let r = row(
            command,
            &[
                "engine",
                "runtime",
                "account",
                "gateway",
                "generation",
                "command_id",
                "cause",
                "time",
                "op",
                "payload",
            ],
        )?;
        for k in ["engine", "runtime", "account", "gateway", "generation"] {
            if r[k] != self.config[k] {
                return Err(err("POSITION_CONTEXT_MISMATCH"));
            }
        }
        let command_id = id(&r["command_id"])?;
        fingerprint(&r["cause"])?;
        let at = time(&r["time"])?;
        let op = text(&r["op"])?;
        if op == "TRADE"
            && self.config.get("funding_rules").is_some()
            && (r["payload"]["schema_version"] != 3
                || r["payload"]["trade_evidence"] != self.trade_input_digest(command)?)
        {
            return Err(err("POSITION_TRADE_EVIDENCE_CONFLICT"));
        }
        let signature = hash(command);
        if let Some(previous) = self.state.commands.get(&command_id) {
            return Ok(Outcome {
                status: if previous == &signature {
                    Status::Duplicate
                } else {
                    Status::Conflict
                },
                fact: None,
            });
        }
        if self.state.sequence != 0 && !matches!(op, "TRADE" | "BROKER") && at < self.state.now {
            return Err(err("POSITION_LOCAL_TIME_REGRESSION"));
        }
        let mut candidate = Self {
            config: self.config.clone(),
            instruments: self.instruments.clone(),
            currency: self.currency.clone(),
            clusters: self.clusters.clone(),
            state: self.state.clone(),
            finite: self.finite.clone(),
            minute: self.minute.clone(),
            // Every successful command records a new immutable journal state.
            // Failure leaves the receiver and its existing memo untouched.
            checkpoint_cache: OnceLock::new(),
        };
        candidate.state.now = if self.state.sequence == 0 {
            at.clone()
        } else {
            candidate.state.now.max(at.clone())
        };
        let (status, details) = match op {
            "TRADE" => candidate.trade(&r["payload"], &at)?,
            "RESERVE" | "STAGE" | "RELEASE" => candidate.reserve_command(op, &r["payload"], &at)?,
            "BROKER" => candidate.reconcile(&r["payload"], &at)?,
            "RESTRICTION" | "REMOVE_RESTRICTION" | "SETTLE" | "TICK" => {
                candidate.administration(op, &r["payload"], &at)?
            }
            _ => return Err(err("POSITION_OPERATION_INVALID")),
        };
        if status == Status::Conflict {
            return Ok(Outcome { status, fact: None });
        }
        if status == Status::Duplicate {
            // A successful duplicate response binds this new command forever,
            // but changes no economics, business time or source fact occurrence.
            candidate.state = self.state.clone();
        }
        candidate.state.sequence = next_version(candidate.state.sequence)?;
        candidate
            .state
            .commands
            .bind(command_id.clone(), signature.clone())?;
        candidate.validate()?;
        let fact = json!({"schema_version":1,"config":self.config,"sequence":candidate.state.sequence,"command_id":command_id,"cause":r["cause"],"input_fingerprint":signature,"outcome":if status==Status::Stale{"STALE_OBSERVED"}else{"APPLIED"},"details":details,"realized_pnl":details.get("realized_pnl").cloned().unwrap_or(Value::Null)});
        if let Some(prefix) = &mut candidate.finite {
            prefix.append(
                command,
                &fact,
                status == Status::Applied,
                candidate.state.sequence,
            )?;
            candidate.check_finite_capacity()?;
        } else if let Some(history) = &mut candidate.minute {
            history.try_push(Arc::new(command.clone()), None, candidate.state.sequence)?;
        } else {
            candidate.state.journal.push(command.clone());
        }
        *self = candidate;
        Ok(Outcome {
            status,
            fact: if status == Status::Duplicate {
                None
            } else {
                Some(fact)
            },
        })
    }
    fn trade(&mut self, v: &Value, at: &num_bigint::BigInt) -> Result<(Status, Value), Error> {
        let version = uint(&v["schema_version"])?;
        let mut fields = vec![
            "instrument",
            "cluster",
            "order",
            "trade",
            "venue_trade",
            "execution",
            "sequence",
            "side",
            "position_side",
            "position_mode",
            "price",
            "quantity",
            "fee",
            "bucket",
            "terminal_fill",
        ];
        match version {
            1 => (),
            2 => fields.push("price_precision"),
            4 if self.config["schema_version"] == 3 => {
                fields.extend([
                    "price_precision",
                    "base_fee",
                    "quote_principal",
                    "settlement_reference",
                ]);
            }
            3 if self.config.get("funding_rules").is_some() => fields.extend([
                "economic_time",
                "trade_evidence",
                "broker_record_digest",
                "rebates",
            ]),
            _ => return Err(err("POSITION_TRADE_SCHEMA")),
        }
        let r = row_version(v, &fields, version)?;
        if version == 3 {
            fingerprint(&r["broker_record_digest"])?;
            nonnegative(&r["rebates"])?;
        }
        if version == 3 && time(&r["economic_time"])? > *at {
            return Err(err("POSITION_ECONOMIC_TIME"));
        }
        let i = id(&r["instrument"])?;
        let spec = self.spec(&i)?.clone();
        let c = if r["cluster"].is_null() {
            String::new()
        } else {
            self.cluster_id(&r["cluster"])?
        };
        let order = id(&r["order"])?;
        let trade = id(&r["trade"])?;
        let short = r["position_side"] == "SHORT";
        if (r["position_side"] != "LONG" && !(version == 3 && short))
            || r["position_mode"] != "NETTING"
        {
            return Err(err("POSITION_UNSUPPORTED_MODE"));
        }
        let side = text(&r["side"])?;
        if !matches!(side, "BUY" | "SELL") {
            return Err(err("POSITION_SIDE"));
        }
        let price = if matches!(version, 2 | 4) {
            let price = positive(&r["price"])?;
            let precision = u8::try_from(uint(&r["price_precision"])?)
                .map_err(|_| err("POSITION_PRECISION"))?;
            OnlyPrice::new(price.to_string().parse()?, precision)?;
            price
        } else {
            spec.price(&r["price"])?
        };
        let gross_quantity = spec.quantity(&r["quantity"])?;
        let gross_notional = &price * &gross_quantity;
        let quantity = if version == 4 {
            fingerprint(&r["settlement_reference"])?;
            let base_fee = nonnegative(&r["base_fee"])?;
            if positive(&r["quote_principal"])? != gross_notional {
                return Err(err("POSITION_SPOT_QUOTE_PRINCIPAL"));
            }
            let net = if side == "BUY" {
                gross_quantity - base_fee
            } else {
                gross_quantity + base_fee
            };
            if net <= Decimal::zero() {
                return Err(err("POSITION_SPOT_NET_QUANTITY"));
            }
            OnlyQuantity::new(net.normalized().to_plain_string().parse()?, spec.qp)?;
            net
        } else {
            gross_quantity
        };
        let fee = nonnegative(&r["fee"])?;
        OnlyMoney::new(fee.to_string().parse()?, self.currency.clone())?;
        let terminal = boolean(&r["terminal_fill"])?;
        if self.finite.is_some() && (!terminal || c.is_empty()) {
            return Err(err("POSITION_FINITE_WHOLE_FILL_REQUIRED"));
        }
        let settled = match text(&r["bucket"])? {
            "SETTLED" => true,
            "UNSETTLED" => false,
            _ => return Err(err("POSITION_BUCKET")),
        };
        let seq = uint(&r["sequence"])?;
        let signature = hash(&json!([v, at.to_string()]));
        let mut aliases = vec![format!("trade:{trade}")];
        for field in ["venue_trade", "execution"] {
            if !r[field].is_null() {
                aliases.push(format!("{field}:{}", id(&r[field])?));
            }
        }
        for alias in &aliases {
            if let Some(old) = self.state.receipts.get(alias) {
                return Ok((
                    if old == &signature {
                        Status::Duplicate
                    } else {
                        Status::Conflict
                    },
                    Value::Null,
                ));
            }
        }
        let position = (seq, at.clone(), trade);
        if self
            .state
            .watermarks
            .get(&i)
            .is_some_and(|head| &position <= head)
        {
            self.state.stale.insert(
                i.clone(),
                json!({"input":v,"at":at.to_string(),"reason":"UNAPPLIED_STALE_TRADE"}),
            );
            for alias in aliases {
                self.state.receipts.bind(alias, signature.clone())?;
            }
            return Ok((
                Status::Stale,
                json!({"instrument":i,"reason":"UNAPPLIED_STALE_TRADE"}),
            ));
        }
        let key = (c.clone(), i.clone());
        let mut allocation = self.state.allocations.get(&key).cloned();
        let mut account = self.state.accounts.get(&i).cloned();
        let mut realized = Decimal::zero();
        let mut released = Decimal::zero();
        if (side == "BUY") != short {
            for (b, owner) in [
                (
                    &mut account,
                    json!(["ACCOUNT", self.config["runtime"], self.config["account"], i]),
                ),
                (
                    &mut allocation,
                    if c.is_empty() {
                        json!([
                            "UNALLOCATED",
                            self.config["runtime"],
                            self.config["account"],
                            i
                        ])
                    } else {
                        json!([
                            "CLUSTER",
                            self.config["runtime"],
                            self.config["account"],
                            i,
                            c
                        ])
                    },
                ),
            ] {
                if b.as_ref().is_none_or(|b| b.qty.is_zero()) {
                    let cycle = b.as_ref().map_or(Ok(1), |b| next_version(b.cycle))?;
                    if let Some(previous) = b.as_ref() {
                        self.state.history.push(Retained::new(json!({"owner":owner,"snapshot":previous.record(&spec,Decimal::zero(),false)?})));
                    }
                    let mut opened = Book::new(&owner, cycle, at);
                    opened.short = short;
                    *b = Some(opened);
                }
                let b = b.as_mut().ok_or_else(|| err("POSITION_STATE"))?;
                if b.short != short {
                    return Err(err("POSITION_NETTING_SIDE_CONFLICT"));
                }
                b.qty += &quantity;
                b.cost += &gross_notional;
                if settled {
                    b.settled += &quantity;
                }
            }
        } else {
            if c.is_empty()
                || self
                    .state
                    .allocations
                    .get(&(String::new(), i.clone()))
                    .is_some_and(|u| !u.qty.is_zero())
            {
                return Err(err("POSITION_UNALLOCATED_CLOSE_UNSUPPORTED"));
            }
            let a = allocation
                .as_mut()
                .ok_or_else(|| err("POSITION_ALLOCATION_REQUIRED"))?;
            let b = account.as_mut().ok_or_else(|| err("POSITION_REQUIRED"))?;
            let reservation = self
                .state
                .reservations
                .get_mut(&order)
                .ok_or_else(|| err("POSITION_CLOSE_RESERVATION_REQUIRED"))?
                .edit();
            if a.short != short
                || b.short != short
                || reservation.cluster != c
                || reservation.instrument != i
                || quantity > reservation.remaining
                || (self.finite.is_some() && quantity != reservation.remaining)
                || quantity > a.settled
                || quantity > b.settled
            {
                return Err(err("POSITION_CLOSE_SCOPE_OR_QUANTITY"));
            }
            released = release_cost(&a.cost, &a.qty, &quantity, spec.qp)?;
            let mut exact_delta = (&gross_notional - &released) * &spec.multiplier;
            if short {
                exact_delta = -exact_delta;
            }
            let target = (&a.realized_exact + &exact_delta).with_scale_round(
                i64::from(self.currency.precision()),
                bigdecimal::RoundingMode::HalfEven,
            );
            realized = target - &a.realized;
            for b in [a, b] {
                b.realized_exact += &exact_delta;
                b.qty -= &quantity;
                b.settled -= &quantity;
                b.cost -= &released;
                b.realized += &realized;
                if b.qty.is_zero() {
                    if !b.cost.is_zero() {
                        return Err(err("POSITION_FINAL_COST_NONZERO"));
                    }
                    b.closed = Some(at.clone());
                }
            }
            reservation.remaining -= &quantity;
            reservation.consumed += &quantity;
            reservation.version = next_version(reservation.version)?;
            if terminal {
                reservation.released += &reservation.remaining;
                reservation.remaining = Decimal::zero();
                reservation.state = if reservation.released.is_zero() {
                    "CONSUMED"
                } else {
                    "RELEASED"
                }
                .into();
                if reservation.state == "RELEASED" {
                    reservation.stage = "RELEASED".into();
                }
            } else if reservation.remaining.is_zero() {
                return Err(err("POSITION_NONTERMINAL_FILL_EXHAUSTS_RESERVATION"));
            } else {
                reservation.state = "PARTIALLY_CONSUMED".into();
            }
        }
        let mut account = account.ok_or_else(|| err("POSITION_REQUIRED"))?;
        let mut allocation = allocation.ok_or_else(|| err("POSITION_ALLOCATION_REQUIRED"))?;
        for b in [&mut account, &mut allocation] {
            b.fees += &fee;
            b.updated = at.clone();
            b.version = next_version(b.version)?;
        }
        self.state.accounts.insert(i.clone(), account);
        self.state.allocations.insert(key, allocation);
        self.state.watermarks.insert(i.clone(), position);
        for alias in aliases {
            self.state.receipts.bind(alias, signature.clone())?;
        }
        Ok((
            Status::Applied,
            json!({"instrument":i,"cluster":if c.is_empty(){Value::Null}else{json!(c)},"order":order,"released_cost":number(&released),"realized_pnl":rounded(&realized,self.currency.precision()),"account":self.account(&i)?}),
        ))
    }
    fn administration(
        &mut self,
        op: &str,
        v: &Value,
        at: &num_bigint::BigInt,
    ) -> Result<(Status, Value), Error> {
        match op {
            "TICK" => {
                row(v, &[])?;
            }
            "RESTRICTION" => {
                let r = row(
                    v,
                    &[
                        "instrument",
                        "id",
                        "quantity",
                        "kind",
                        "source",
                        "from",
                        "until",
                        "reason",
                    ],
                )?;
                let i = id(&r["instrument"])?;
                let spec = self.spec(&i)?;
                spec.quantity(&r["quantity"])?;
                let rid = id(&r["id"])?;
                id(&r["kind"])?;
                id(&r["source"])?;
                text(&r["reason"])?;
                let from = time(&r["from"])?;
                if !r["until"].is_null() && time(&r["until"])? <= from {
                    return Err(err("POSITION_RESTRICTION_INTERVAL"));
                }
                if let Some(old) = self.state.restrictions.get(&rid) {
                    return Ok((
                        if old == v {
                            Status::Duplicate
                        } else {
                            Status::Conflict
                        },
                        Value::Null,
                    ));
                }
                self.state.restrictions.insert(rid, v.clone());
            }
            "REMOVE_RESTRICTION" => {
                let r = row(v, &["instrument", "id"])?;
                let i = id(&r["instrument"])?;
                self.spec(&i)?;
                let rid = id(&r["id"])?;
                let old = self
                    .state
                    .restrictions
                    .get(&rid)
                    .ok_or_else(|| err("POSITION_RESTRICTION_MISSING"))?;
                if old["instrument"] != i {
                    return Err(err("POSITION_RESTRICTION_SCOPE"));
                }
                self.state.restrictions.remove(&rid);
            }
            "SETTLE" => {
                let r = row(v, &["instrument", "trading_day", "source", "buckets"])?;
                let i = id(&r["instrument"])?;
                self.spec(&i)?;
                id(&r["source"])?;
                let day = text(&r["trading_day"])?;
                onlyalpha_domain::time::OnlyTradingDay::from_record(
                    &json!({"schema_version":1,"value":day}),
                )?;
                let source_key = format!("settlement:{}", hash(&json!([i, r["source"], day])));
                let source_signature = hash(v);
                if let Some(previous) = self.state.receipts.get(&source_key) {
                    return Ok((
                        if previous == &source_signature {
                            Status::Duplicate
                        } else {
                            Status::Conflict
                        },
                        Value::Null,
                    ));
                }
                let buckets = r["buckets"]
                    .as_array()
                    .filter(|b| !b.is_empty())
                    .ok_or_else(|| err("POSITION_SETTLEMENT_BUCKETS"))?;
                let mut seen = BTreeSet::new();
                let mut total = Decimal::zero();
                for value in buckets {
                    let b = row(value, &["cluster", "quantity"])?;
                    let c = if b["cluster"].is_null() {
                        String::new()
                    } else {
                        self.cluster_id(&b["cluster"])?
                    };
                    if !seen.insert(c.clone()) {
                        return Err(err("POSITION_SETTLEMENT_DUPLICATE_OWNER"));
                    }
                    let q = self.spec(&i)?.quantity(&b["quantity"])?;
                    let allocation = self
                        .state
                        .allocations
                        .get_mut(&(c, i.clone()))
                        .ok_or_else(|| err("POSITION_SETTLEMENT_ALLOCATION"))?;
                    if q > &allocation.qty - &allocation.settled {
                        return Err(err("POSITION_SETTLEMENT_EXCESS"));
                    }
                    allocation.settled += &q;
                    allocation.version = next_version(allocation.version)?;
                    allocation.updated = at.clone();
                    total += q;
                }
                let account = self
                    .state
                    .accounts
                    .get_mut(&i)
                    .ok_or_else(|| err("POSITION_REQUIRED"))?;
                account.settled += total;
                account.updated = at.clone();
                account.version = next_version(account.version)?;
                self.state.receipts.bind(source_key, source_signature)?;
            }
            _ => return Err(err("POSITION_OPERATION")),
        }
        Ok((Status::Applied, json!({"operation":op})))
    }
    pub(crate) fn validate(&self) -> Result<(), Error> {
        for (i, a) in &self.state.accounts {
            let mut quantity = Decimal::zero();
            let mut settled = Decimal::zero();
            let mut cost = Decimal::zero();
            for ((_, instrument), b) in &self.state.allocations {
                if instrument != i {
                    continue;
                }
                for d in [
                    &b.qty,
                    &b.settled,
                    &b.cost,
                    &b.realized,
                    &b.realized_exact,
                    &b.fees,
                ] {
                    bounded(d, false)?;
                }
                if b.qty < Decimal::zero()
                    || b.settled < Decimal::zero()
                    || b.settled > b.qty
                    || b.cost < Decimal::zero()
                    || (b.qty.is_zero() && !b.cost.is_zero())
                    || (!b.qty.is_zero() && b.short != a.short)
                {
                    return Err(err("POSITION_ALLOCATION_INVARIANT"));
                }
                quantity += &b.qty;
                settled += &b.settled;
                cost += &b.cost;
            }
            if quantity != a.qty || settled != a.settled || cost != a.cost {
                return Err(err("POSITION_CONSERVATION"));
            }
            for d in [
                &a.qty,
                &a.settled,
                &a.cost,
                &a.realized,
                &a.realized_exact,
                &a.fees,
            ] {
                bounded(d, false)?;
            }
            self.account(i)?;
        }
        if !self.state.reservations.conserved() {
            return Err(err("POSITION_RESERVATION_CONSERVATION"));
        }
        for ((c, i), b) in &self.state.allocations {
            if self.holds(i, Some(c), false) > b.settled {
                return Err(err("POSITION_HOLD_EXCEEDS_SETTLED"));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "tests/current_exposure_tests.rs"]
mod current_exposure_tests;
