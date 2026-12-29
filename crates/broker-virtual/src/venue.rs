//! 原命令、场所订单、已经发生的成交与待发布游标。
use crate::{
    config::Config,
    plan::{Plan, base_quantity_precision, err, number, price_record, quantity_record},
    projection::Projection,
};
use bigdecimal::{BigDecimal as D, RoundingMode, Zero};
use onlyalpha_broker::*;
use onlyalpha_domain::{
    base::OnlyDomainModel,
    identifiers::OnlyInstrumentId,
    market::OnlyBar,
    time::OnlyTimestamp,
    value::{OnlyMoney, OnlyPrice},
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone)]
pub(crate) struct Order {
    pub submit: BrokerCommand,
    pub venue: String,
    pub status: &'static str,
    pub plan: Option<Plan>,
    filled: D,
    filled_quote: D,
    held: D,
    reference: D,
    detail: Value,
}
impl Order {
    pub fn view(&self) -> Result<Option<OrderView>, Error> {
        if self.status == "SUBMITTED" {
            return Ok(None);
        }
        let c = self.submit.record();
        let mut value = json!({"scope":c["scope"],"order":self.submit.order(),"client":self.submit.client(),
            "venue":self.venue,"request":c["request"],"filled":self.filled.to_plain_string(),"status":self.status});
        if !c["request"]["quote_budget"].is_null() {
            value["filled_quote"] = json!(self.filled_quote.to_plain_string());
        }
        Ok(Some(OrderView::decode(&value)?))
    }
    pub fn record(&self) -> Value {
        let mut record = json!({"submit":self.submit.record(),"venue":self.venue,"status":self.status,"filled":self.filled.to_plain_string(),
            "held":self.held.to_plain_string(),"reference":self.reference.to_plain_string(),"detail":self.detail,
            "plan":self.plan.as_ref().map(|p|json!({"id":p.id,"steps":p.steps,"accepted_bar":p.accepted_bar,"cursor":p.cursor,"version":p.version}))});
        if !record["submit"]["request"]["quote_budget"].is_null() {
            record["filled_quote"] = json!(self.filled_quote.to_plain_string());
        }
        record
    }
    pub fn open(&self) -> bool {
        matches!(self.status, "ACCEPTED" | "PARTIALLY_FILLED")
    }
    fn remaining(&self, request: &Value) -> Result<D, Error> {
        if request["quote_budget"].is_null() {
            Ok(number(&request["quantity"]["value"])? - &self.filled)
        } else {
            Ok(number(&request["quote_budget"]["amount"])? - &self.filled_quote)
        }
    }
}

#[derive(Clone)]
struct Opening {
    at: i64,
    instrument: OnlyInstrumentId,
    price: OnlyPrice,
    submitted: bool,
}

#[derive(Clone)]
pub(crate) struct State {
    opening: Option<Opening>,
    cumulative_terminals: bool,
    pub now: i64,
    pub bar_sequence: u64,
    last_bar: BTreeMap<String, Value>,
    pub orders: Vec<Order>,
    pub commands: BTreeMap<String, BrokerCommand>,
    pub rejected: BTreeSet<String>,
    due: BTreeMap<(i64, u64), BrokerCommand>,
    pub facts: Vec<Fact>,
    pub stream_at: Vec<i64>,
    pub outbox: BTreeSet<(i64, usize)>,
    pub projection: Projection,
    pub trade_count: u64,
}
impl State {
    pub(crate) fn finite_quiescent(&self) -> bool {
        self.opening.is_none()
            && self.due.is_empty()
            && self.outbox.is_empty()
            && self.orders.iter().all(|o| {
                matches!(
                    o.status,
                    "FILLED" | "CANCELLED" | "REJECTED" | "EXPIRED" | "FAILED"
                )
            })
    }

    pub fn new(cash: &OnlyMoney, config: &Config) -> Result<Self, Error> {
        Ok(Self {
            opening: None,
            cumulative_terminals: config.linear_perpetual || config.cash_spot,
            now: 0,
            bar_sequence: 0,
            last_bar: BTreeMap::new(),
            orders: Vec::new(),
            commands: BTreeMap::new(),
            rejected: BTreeSet::new(),
            due: BTreeMap::new(),
            facts: Vec::new(),
            stream_at: Vec::new(),
            outbox: BTreeSet::new(),
            projection: Projection::new(cash, config.linear_perpetual)?,
            trade_count: 0,
        })
    }
    pub fn order(&self, id: &str) -> Option<usize> {
        self.orders.iter().position(|o| o.submit.order() == id)
    }
    pub fn receive(
        &mut self,
        cfg: &Config,
        c: &BrokerCommand,
        ready: bool,
    ) -> Result<DispatchResult, Error> {
        let result = self.queue(cfg, c, ready)?;
        if result == DispatchResult::Rejected {
            self.commands.insert(c.id().into(), c.clone());
            self.rejected.insert(c.id().into());
        }
        Ok(result)
    }

    // Runtime 与 Execution 校验 MARK 正文、准入序号和触发原因。场所另核对命令
    // 形状与自己已成交的净仓，不能用普通策略的 reason_code 触发即时成交。
    fn valid_reduction(&self, request: &Value, suffix: &str) -> bool {
        let metadata = &request["metadata"];
        let nonempty = |key: &str| metadata[key].as_str().is_some_and(|s| !s.trim().is_empty());
        let liquidation = match metadata["onlyalpha_reduction"].as_str() {
            Some("LIQUIDATION") => true,
            Some("ADL") if nonempty("adl_event_id") => false,
            _ => return false,
        };
        suffix
            .parse::<u64>()
            .is_ok_and(|n| n != 0 && n.to_string() == suffix)
            && metadata
                .as_object()
                .is_some_and(|fields| fields.len() == if liquidation { 3 } else { 4 })
            && nonempty("mark_fact_id")
            && request["order_type"] == "LIMIT"
            && request["time_in_force"] == "GTC"
            && request["offset"] == "CLOSE"
            && request["execution_intent"]["position_effect"] == "CLOSE"
            && request["execution_intent"]["exposure_constraint"] == "REDUCE_ONLY"
            && !self.orders.iter().any(|order| {
                (order.open() || order.status == "SUBMITTED")
                    && order.submit.record()["request"]["instrument_id"] == request["instrument_id"]
            })
            && self.projection.matches_reduction(request, liquidation)
    }

    fn queue(
        &mut self,
        cfg: &Config,
        c: &BrokerCommand,
        ready_at_dispatch: bool,
    ) -> Result<DispatchResult, Error> {
        let raw = c.record();
        let request = &raw["request"];
        for old in self.commands.values() {
            if old.same_request_id(c) {
                return Err(err("VIRTUAL_REQUEST_CONFLICT"));
            }
            if (old.order() == c.order()
                && (c.operation() == Operation::Submit || old.client() != c.client()))
                || (old.client() == c.client() && old.order() != c.order())
            {
                return Err(err("VIRTUAL_ORDER_CONFLICT"));
            }
        }
        if !ready_at_dispatch {
            return Ok(DispatchResult::Rejected);
        }
        let marked = request["metadata"].get("onlyalpha_reduction").is_some();
        let system = request["request_id"]["value"]
            .as_str()
            .and_then(|id| id.strip_prefix("SYSTEM-REDUCE-"));
        if (marked || system.is_some())
            && (!cfg.controlled_cross
                || c.operation() != Operation::Submit
                || !system.is_some_and(|suffix| self.valid_reduction(request, suffix)))
        {
            return Ok(DispatchResult::Rejected);
        }
        let delay = match c.operation() {
            Operation::Submit => {
                let quote = !request["quote_budget"].is_null();
                if !matches!(request["order_type"].as_str(), Some("MARKET" | "LIMIT"))
                    || !matches!(request["time_in_force"].as_str(), Some("DAY" | "GTC"))
                    || request["execution_intent"]["position_mode"] != "NETTING"
                    || request["execution_intent"]["close_scope"] != "ANY"
                    || (quote && !cfg.cash_spot)
                    || (cfg.linear_perpetual
                        && request["execution_intent"]["position_effect"] == "CLOSE"
                        && request["execution_intent"]["exposure_constraint"] != "REDUCE_ONLY")
                {
                    return Ok(DispatchResult::Rejected);
                }
                if cfg.next_open.is_some() {
                    let eligible = self.opening.as_mut().filter(|opening| {
                        !opening.submitted
                            && opening.at == self.now
                            && opening.instrument.to_record() == request["instrument_id"]
                            && request["order_type"] == "MARKET"
                            && request["execution_intent"]["position_side"] == "LONG"
                            && matches!(
                                (
                                    request["side"].as_str(),
                                    request["execution_intent"]["position_effect"].as_str()
                                ),
                                (Some("BUY"), Some("OPEN")) | (Some("SELL"), Some("CLOSE"))
                            )
                    });
                    let Some(opening) = eligible else {
                        return Ok(DispatchResult::Rejected);
                    };
                    opening.submitted = true;
                }
                self.orders.push(Order {
                    submit: c.clone(),
                    venue: format!("virtual-order-{:08}", self.orders.len() + 1),
                    status: "SUBMITTED",
                    plan: None,
                    filled: D::zero(),
                    filled_quote: D::zero(),
                    held: D::zero(),
                    reference: D::zero(),
                    detail: Value::Null,
                });
                cfg.submit_ns
            }
            Operation::Cancel => {
                let Some(i) = self.order(c.order()) else {
                    return Ok(DispatchResult::Rejected);
                };
                if self.orders[i].submit.client() != c.client() {
                    return Err(err("VIRTUAL_CANCEL_OWNER"));
                }
                if !self.orders[i].open() && self.orders[i].status != "SUBMITTED" {
                    return Ok(DispatchResult::Rejected);
                }
                cfg.cancel_ns
            }
        };
        let at = self
            .now
            .checked_add(delay)
            .ok_or_else(|| err("VIRTUAL_TIME_OVERFLOW"))?;
        self.commands.insert(c.id().into(), c.clone());
        self.due.insert((at, self.commands.len() as u64), c.clone());
        if cfg.next_open.is_some()
            || (cfg.controlled_cross && (marked || c.operation() == Operation::Cancel))
        {
            self.advance(cfg, self.now)?;
        }
        Ok(DispatchResult::Received)
    }
    fn emit(
        &mut self,
        c: &BrokerCommand,
        kind: &str,
        payload: Value,
        delay: i64,
    ) -> Result<(), Error> {
        let seq = self.facts.len() + 1;
        let at = self
            .now
            .checked_add(delay)
            .ok_or_else(|| err("VIRTUAL_TIME_OVERFLOW"))?;
        let fact = Fact::decode(
            &json!({"scope":c.scope().record(),"session":"virtual-rust","source_sequence":seq,
            "update_id":format!("virtual-update-{seq:08}"),"correlation":c.order(),
            "causation":if kind=="TRADE"{c.order()}else{c.id()},"ts_event":self.now,"ts_init":self.now,"kind":kind,
            "payload":payload,"quality":[]}),
        )?;
        self.outbox.insert((at, self.facts.len()));
        self.facts.push(fact);
        self.stream_at.push(at);
        Ok(())
    }
    fn terminal(
        &mut self,
        i: usize,
        c: &BrokerCommand,
        status: &'static str,
        detail: Value,
    ) -> Result<(), Error> {
        let o = &mut self.orders[i];
        if o.open() {
            let req = &o.submit.record()["request"];
            self.projection.release(req, &o.held, &o.remaining(req)?)?;
            o.held = D::zero();
            if let Some(plan) = &mut o.plan {
                plan.version += 1;
            }
        }
        o.status = status;
        o.detail = detail.clone();
        let reason = if status == "REJECTED" {
            detail.to_string()
        } else {
            "".into()
        };
        let mut payload = json!({"order":c.order(),"venue":o.venue,"reason":reason});
        if self.cumulative_terminals {
            payload["filled"] = json!(o.filled.normalized().to_plain_string());
            payload["filled_quote"] = json!(o.filled_quote.normalized().to_plain_string());
            if status == "REJECTED" {
                payload["venue"] = Value::Null;
            }
        }
        self.emit(c, status, payload, 0)
    }
    fn accept(
        &mut self,
        i: usize,
        cfg: &Config,
        c: &BrokerCommand,
        eligible_at: i64,
    ) -> Result<(), Error> {
        let control = cfg
            .controls
            .get(&(i as u64 + 1))
            .cloned()
            .unwrap_or(Value::Null);
        if control["action"] == "REJECT_BEFORE_ACCEPTED" {
            return self.terminal(i, c, "REJECTED", control);
        }
        let req = &c.record()["request"];
        let reference = if req["order_type"] == "LIMIT" {
            Some(&req["price"])
        } else {
            self.projection
                .marks
                .get(&onlyalpha_json::compact_text(&req["instrument_id"]))
        };
        let Some(reference) = reference else {
            return self.terminal(i, c, "REJECTED", json!("MARKET_REFERENCE_MISSING"));
        };
        let immediate_fill = if let Some(model) = &cfg.next_open {
            let open = &self
                .opening
                .as_ref()
                .ok_or_else(|| err("VIRTUAL_OPEN_MISSING"))?
                .price;
            Some((open.to_record(), model.price(open, &req["side"])?))
        } else if cfg.controlled_cross && req["metadata"].get("onlyalpha_reduction").is_some() {
            Some((reference.clone(), reference.clone()))
        } else {
            None
        };
        let price = match &immediate_fill {
            Some((_, execution)) => number(&execution["value"])?,
            None => number(&reference["value"])?,
        };
        if price <= D::zero() {
            return self.terminal(i, c, "REJECTED", json!("NONPOSITIVE_REFERENCE"));
        }
        let venue = self.orders[i].venue.clone();
        let plan = match Plan::new(&cfg.fill, c, &venue, self.bar_sequence, eligible_at) {
            Ok(p) => p,
            Err(e) => return self.terminal(i, c, "REJECTED", json!(e.to_string())),
        };
        let qty = if req["quote_budget"].is_null() {
            number(&req["quantity"]["value"])?
        } else {
            D::zero()
        };
        let side = &req["execution_intent"]["position_side"];
        if req["execution_intent"]["position_effect"] == "OPEN"
            && self.orders.iter().filter(|o| o.open()).any(|o| {
                let r = &o.submit.record()["request"];
                r["instrument_id"] == req["instrument_id"]
                    && r["execution_intent"]["position_side"] != *side
            })
        {
            return self.terminal(i, c, "REJECTED", json!("NETTING_POSITION_CONFLICT"));
        }
        let Some(held) = self.projection.reserve(req, &price, &qty) else {
            return self.terminal(i, c, "REJECTED", json!("INSUFFICIENT_VENUE_CAPACITY"));
        };
        let o = &mut self.orders[i];
        o.held = held;
        o.reference = price;
        o.plan = Some(plan);
        o.status = "ACCEPTED";
        self.emit(c, "ACCEPTED", json!({"order":c.order(),"venue":venue}), 0)?;
        if let Some((reference, price)) = immediate_fill {
            self.fill_at(i, cfg, &qty, &reference, price)?;
        } else if control["action"] == "ACCEPT_THEN_EXPIRE" {
            self.terminal(i, c, "EXPIRED", control)?;
        }
        Ok(())
    }
    pub fn advance_reference(&mut self, cfg: &Config, input: &Value) -> Result<(), Error> {
        let at = input[1].as_i64().ok_or_else(|| err("VIRTUAL_REFERENCE"))?;
        if !cfg.controlled_cross || at <= self.now || *input != json!(["REFERENCE", at]) {
            return Err(err("VIRTUAL_REFERENCE"));
        }
        self.now = at;
        Ok(())
    }
    pub fn advance(&mut self, cfg: &Config, now: i64) -> Result<(), Error> {
        if now < self.now {
            return Err(err("VIRTUAL_CLOCK_REGRESSION"));
        }
        // deadline 决定出队顺序，接受/撤单观察记录显式 Clock 此次推进后的时刻。
        self.now = now;
        while let Some((&(due, _), _)) = self.due.first_key_value() {
            if due > now {
                break;
            }
            let (_, c) = self.due.pop_first().expect("pending");
            let i = self
                .order(c.order())
                .ok_or_else(|| err("VIRTUAL_ORDER_MISSING"))?;
            match c.operation() {
                Operation::Submit if self.orders[i].status == "SUBMITTED" => {
                    self.accept(i, cfg, &c, due)?
                }
                Operation::Cancel
                    if self.orders[i].open() || self.orders[i].status == "SUBMITTED" =>
                {
                    self.terminal(i, &c, "CANCELLED", Value::Null)?
                }
                _ => (),
            }
        }
        Ok(())
    }
    pub fn open(
        &mut self,
        cfg: &Config,
        seq: u64,
        at: i64,
        instrument: &OnlyInstrumentId,
        price: &OnlyPrice,
    ) -> Result<(), Error> {
        if cfg.next_open.is_none()
            || self.opening.is_some()
            || self.bar_sequence.checked_add(1) != Some(seq)
            || price.value().is_zero()
            || price.value().is_negative()
            || self
                .last_bar
                .values()
                .any(|bar| bar["bar_type"]["instrument_id"] != instrument.to_record())
        {
            return Err(err("VIRTUAL_OPEN_INPUT"));
        }
        self.advance(cfg, at)?;
        self.projection.marks.insert(
            onlyalpha_json::compact_text(&instrument.to_record()),
            price.to_record(),
        );
        self.opening = Some(Opening {
            at,
            instrument: instrument.clone(),
            price: price.clone(),
            submitted: false,
        });
        Ok(())
    }
    pub fn bar(&mut self, cfg: &Config, seq: u64, bar: &OnlyBar) -> Result<(), Error> {
        if cfg.next_open.is_some() {
            let opening = self
                .opening
                .as_ref()
                .ok_or_else(|| err("VIRTUAL_OPEN_MISSING"))?;
            if &opening.instrument != bar.instrument_id()
                || opening.price.to_record() != bar.open().to_record()
                || OnlyTimestamp::from_datetime(*bar.bar_start()).unix_nanos() != &opening.at.into()
            {
                return Err(err("VIRTUAL_OPEN_CLOSE_CONFLICT"));
            }
        }
        let record = bar.to_record();
        let instrument = bar.instrument_id().to_record();
        let key = onlyalpha_json::compact_text(&record["bar_type"]);
        if seq
            != self
                .bar_sequence
                .checked_add(1)
                .ok_or_else(|| err("VIRTUAL_BAR_SEQUENCE"))?
            || !bar.is_closed()
            || record["revision"] != 0
            || self.last_bar.get(&key).is_some_and(|prev| {
                OnlyBar::from_record(prev).is_ok_and(|p| bar.bar_end() <= p.bar_end())
            })
        {
            return Err(err("VIRTUAL_BAR_SEQUENCE"));
        }
        for k in ["open", "low", "high", "close"] {
            if number(&record[k]["value"])? <= D::zero() {
                return Err(err("VIRTUAL_BAR_PRICE"));
            }
        }
        let now = OnlyTimestamp::from_datetime(*bar.ts_init())
            .unix_nanos()
            .to_string()
            .parse()
            .map_err(|_| err("VIRTUAL_BAR_TIME"))?;
        let bar_start = i64::try_from(OnlyTimestamp::from_datetime(*bar.bar_start()).unix_nanos())
            .map_err(|_| err("VIRTUAL_BAR_TIME"))?;
        self.advance(cfg, now)?;
        self.bar_sequence = seq;
        self.last_bar.insert(key, record.clone());
        self.projection.marks.insert(
            onlyalpha_json::compact_text(&instrument),
            record["close"].clone(),
        );
        if self.opening.take().is_some() {
            return Ok(());
        }
        for i in 0..self.orders.len() {
            if !self.orders[i].open() {
                continue;
            }
            let req = &self.orders[i].submit.record()["request"];
            if req["instrument_id"] != instrument {
                continue;
            }
            let plan = self.orders[i].plan.as_ref().expect("open order has plan");
            // A whole OHLC interval is only executable for orders already eligible
            // at its opening. The resulting simulated fact is born at observation.
            if (cfg.cash_spot || cfg.linear_perpetual) && plan.eligible_at > bar_start {
                continue;
            }
            let reference = if req["order_type"] == "MARKET" {
                &record["open"]
            } else {
                let limit = number(&req["price"]["value"])?;
                if (req["side"] == "BUY" && number(&record["low"]["value"])? > limit)
                    || (req["side"] == "SELL" && number(&record["high"]["value"])? < limit)
                {
                    continue;
                }
                &req["price"]
            };
            loop {
                if !self.orders[i].open() {
                    break;
                }
                let p = self.orders[i].plan.as_ref().expect("open order has plan");
                let Some((offset, q)) = p.steps.get(p.cursor) else {
                    break;
                };
                if *offset > seq - p.accepted_bar {
                    break;
                }
                let quantity = number(&json!(q))?;
                self.fill(i, cfg, &quantity, reference)?;
                if cfg.fill["dispatch_mode"] == "ONE_PER_BAR" {
                    break;
                }
            }
        }
        Ok(())
    }
    fn fill(&mut self, i: usize, cfg: &Config, q: &D, reference: &Value) -> Result<(), Error> {
        let o = &mut self.orders[i];
        let c = o.submit.clone();
        let req = &c.record()["request"];
        let base = number(&reference["value"])?;
        let mut price = base.clone();
        let mut p = reference["precision"].as_i64().expect("validated");
        if let Some(offset) = &cfg.offset {
            price = if req["side"] == "BUY" {
                &base + offset
            } else {
                &base - offset
            };
            if price <= D::zero() {
                return Err(err("VIRTUAL_SLIPPAGE_NONPOSITIVE"));
            }
            p = p.max(8);
            if req["order_type"] == "LIMIT" {
                price = if req["side"] == "BUY" {
                    price.min(base)
                } else {
                    price.max(base)
                };
            }
        }
        if !req["quote_budget"].is_null() {
            let remaining = o.remaining(req)?;
            let precision = base_quantity_precision(req)?;
            let affordable = (&remaining / &price).with_scale_round(precision, RoundingMode::Down);
            let quantity = q.min(&affordable);
            if quantity.is_zero() {
                return self.terminal(i, &c, "EXPIRED", Value::Null);
            }
            let spent = quantity * &price;
            let quote_precision = req["quote_budget"]["currency"]["precision"]
                .as_i64()
                .ok_or_else(|| err("VIRTUAL_QUOTE_FILL_PRECISION"))?;
            if spent > remaining || spent.with_scale(quote_precision) != spent {
                return Err(err("VIRTUAL_QUOTE_FILL_PRECISION"));
            }
            return self.fill_at(i, cfg, quantity, reference, price_record(&price, p)?);
        }
        self.fill_at(i, cfg, q, reference, price_record(&price, p)?)
    }
    fn fill_at(
        &mut self,
        i: usize,
        cfg: &Config,
        q: &D,
        reference: &Value,
        price: Value,
    ) -> Result<(), Error> {
        let o = &mut self.orders[i];
        let c = o.submit.clone();
        let req = &c.record()["request"];
        let quantity = quantity_record(q, base_quantity_precision(req)?)?;
        let quote_order = !req["quote_budget"].is_null();
        let spent = number(&price["value"])? * q;
        let left = o.remaining(req)? - if quote_order { &spent } else { q };
        let remaining_hold = self.projection.remaining_hold(req, &o.reference, &left);
        let n = self.trade_count + 1;
        let trade = format!("virtual-trade-{n:08}");
        self.projection
            .fill(req, q, &price, &(&o.held - &remaining_hold), &trade)?;
        o.filled += q;
        o.filled_quote += spent;
        o.held = remaining_hold;
        o.status = if left.is_zero() {
            "FILLED"
        } else {
            "PARTIALLY_FILLED"
        };
        let plan = o.plan.as_mut().expect("open order");
        plan.cursor += 1;
        plan.version += 1;
        self.trade_count = n;
        let id = |value: String| json!({"schema_version":1,"value":value});
        let time = json!({"schema_version":1,"unix_nanos":self.now});
        let fill = json!({"schema_version":1,"order_id":id(c.order().into()),"venue_order_id":id(o.venue.clone()),
            "trade_id":id(trade),"venue_trade_id":id(format!("virtual-venue-trade-{n:08}")),
            "quantity":quantity,"price":price,"reference_price":reference,"ts_event":time,"ts_init":time,"liquidity_side":"TAKER",
            "external_event_id":format!("virtual-fill-{n:08}"),"external_sequence":self.facts.len()+1,"metadata":{}});
        let expired = quote_order && o.status != "FILLED" && plan.cursor == plan.steps.len();
        let mut payload = json!({"order":c.order(),"fill":fill});
        if cfg.cash_spot {
            payload["spot_fees"] = json!([]);
        }
        self.emit(&c, "TRADE", payload, cfg.fill_ns)?;
        if expired {
            self.terminal(i, &c, "EXPIRED", Value::Null)?;
        }
        Ok(())
    }
    pub fn pending_actions(&self) -> Vec<Value> {
        self.due
            .iter()
            .map(|((at, serial), c)| json!({"due":at,"serial":serial,"command":c.id()}))
            .collect()
    }
}
