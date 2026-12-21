use crate::{
    finite::{Finite, check_order, unfilled_terminal},
    model::*,
};
use bigdecimal::{BigDecimal, Zero};
use onlyalpha_domain::{base::OnlyDomainModel, execution::OnlyOrderSnapshot};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};
#[derive(Clone)]
pub struct Authority {
    config: Value,
    capacity: usize,
    instructions: BTreeMap<String, Arc<Value>>,
    orders: BTreeMap<String, Arc<Value>>,
    issued: u64,
    finite: Option<Finite>,
}
impl Authority {
    pub fn new(config: Value, capacity: usize) -> Result<Self, Error> {
        fields(
            &config,
            &[
                "engine",
                "runtime",
                "account",
                "gateway",
                "generation",
                "runtime_kind",
                "currency",
            ],
        )?;
        for k in OWNER {
            id(&config[k])?;
        }
        fingerprint(&config["generation"])?;
        if !matches!(text(&config["runtime_kind"])?, "BACKTEST" | "SIM" | "LIVE")
            || capacity == 0
            || capacity > 512
        {
            return Err(err("SETTLEMENT_CONFIG"));
        }
        currency(&config["currency"])?;
        Ok(Self {
            config,
            capacity,
            instructions: BTreeMap::new(),
            orders: BTreeMap::new(),
            issued: 0,
            finite: None,
        })
    }

    /// Only for an externally authenticated single-instrument BACKTEST whole-fill model.
    /// Each of the 512 slots covers one outstanding instruction or future whole fill.
    pub fn new_finite_cash(config: Value) -> Result<Self, Error> {
        let mut owner = Self::new(config, 512)?;
        if owner.config["runtime_kind"] != "BACKTEST" {
            return Err(err("SETTLEMENT_FINITE_CASH_CONFIG"));
        }
        owner.finite = Some(Finite::new(&owner.config, &owner.checkpoint())?);
        Ok(owner)
    }

    /// The admitted contract is usable only while this exact order still has
    /// its future whole-fill slot. Both execution and confirmed release consume it.
    pub fn pending_whole_fill(&self, order: &str) -> Result<&Value, Error> {
        let state = self
            .finite
            .as_ref()
            .ok_or_else(|| err("SETTLEMENT_FINITE_CASH_CONFIG"))?;
        let admitted = self
            .orders
            .get(order)
            .ok_or_else(|| err("SETTLEMENT_ORDER_NOT_ADMITTED"))?;
        if !state.future.contains(order) {
            return Err(err("SETTLEMENT_WHOLE_FILL_NOT_PENDING"));
        }
        admitted
            .get("fill_contract")
            .ok_or_else(|| err("SETTLEMENT_FILL_CONTRACT"))
    }

    /// Return the original instruction input. Registration and cold replay
    /// both reject a second instruction for the same trade before indexing it.
    pub fn finite_trade(&self, trade: &str) -> Result<&Value, Error> {
        let finite = self
            .finite
            .as_ref()
            .ok_or_else(|| err("SETTLEMENT_FINITE_CASH_CONFIG"))?;
        finite
            .trades
            .get(trade)
            .and_then(|id| self.instructions.get(id))
            .map(|row| &row["instruction"]["input"])
            .filter(|input| input["trade"] == trade)
            .ok_or_else(|| err("SETTLEMENT_FINITE_TRADE_PROOF"))
    }

    /// Execution must supply the authenticated Order owner snapshot from the
    /// same candidate. Neither a cancel request nor a missing fill is proof.
    pub fn release_unfilled(&mut self, snapshot: &OnlyOrderSnapshot) -> Result<(), Error> {
        let finite = self
            .finite
            .as_mut()
            .ok_or_else(|| err("SETTLEMENT_FINITE_CASH_CONFIG"))?;
        let order = self
            .orders
            .get(snapshot.order_id().value())
            .ok_or_else(|| err("SETTLEMENT_ORDER_NOT_ADMITTED"))?;
        finite.release(snapshot, order)
    }

    /// Resource admission before external submission. Quantity precision is the owning Instrument's.
    /// A positive canonical Fill consumes at least one quantum; total remaining quanta bound future slots.
    pub fn admit_order(
        &mut self,
        scope_value: Value,
        order: &str,
        side: &str,
        quantity: &str,
        precision: u8,
    ) -> Result<(), Error> {
        self.admit_with_contract(scope_value, order, side, quantity, precision, None)
    }
    /// Explicit BACKTEST whole-fill model. This value does not authenticate a
    /// producer; the owning Runtime must pin/rederive its immutable manifest.
    pub fn admit_whole_fill_order(
        &mut self,
        scope_value: Value,
        order: &str,
        side: &str,
        quantity: &str,
        precision: u8,
        contract: &Value,
    ) -> Result<(), Error> {
        if self.config["runtime_kind"] != "BACKTEST" {
            return Err(err("SETTLEMENT_WHOLE_FILL_RUNTIME"));
        }
        validate_whole_fill_contract(contract)?;
        self.admit_with_contract(
            scope_value,
            order,
            side,
            quantity,
            precision,
            Some(contract),
        )
    }
    /// Reserve an exact number of future settlement instruction slots for a finite
    /// BACKTEST fill model. The Runtime verifies the provenance of the pinned model.
    pub fn admit_fill_quantum_order(
        &mut self,
        scope_value: Value,
        order: &str,
        side: &str,
        quantity: &str,
        precision: u8,
        contract: &Value,
    ) -> Result<(), Error> {
        if self.config["runtime_kind"] != "BACKTEST" {
            return Err(err("SETTLEMENT_FILL_QUANTUM_RUNTIME"));
        }
        validate_fill_quantum_contract(contract, precision)?;
        self.admit_with_contract(
            scope_value,
            order,
            side,
            quantity,
            precision,
            Some(contract),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn admit_with_contract(
        &mut self,
        scope_value: Value,
        order: &str,
        side: &str,
        quantity: &str,
        precision: u8,
        contract: Option<&Value>,
    ) -> Result<(), Error> {
        scope(&scope_value)?;
        id(&json!(order))?;
        if OWNER.iter().any(|k| self.config[k] != scope_value[k]) || !matches!(side, "BUY" | "SELL")
        {
            return Err(err("SETTLEMENT_ORDER_OWNER"));
        }
        let q = number(&json!(quantity))?;
        let amount = json!(q.normalized().to_plain_string());
        let total = units(&amount, precision)?;
        if total == 0 {
            return Err(err("SETTLEMENT_ORDER_QUANTITY"));
        }
        let limit = fill_limit(contract, precision)?;
        if self.finite.is_some() && !matches!(limit, FillLimit::Whole) {
            return Err(err("SETTLEMENT_FINITE_CASH_MODEL"));
        }
        if let FillLimit::Quantum(quantum) = limit
            && total % quantum != 0
        {
            return Err(err("SETTLEMENT_FILL_QUANTUM_ORDER"));
        }
        let ordinal = match self.orders.get(order) {
            Some(original) => uint(&original["ordinal"])?,
            None => self
                .issued
                .checked_add(1)
                .ok_or_else(|| err("SETTLEMENT_SEQUENCE_EXHAUSTED"))?,
        };
        let mut value = json!({"ordinal":ordinal,"order":order,"scope":scope_value,"side":side,"quantity":amount,"precision":precision});
        if let Some(contract) = contract {
            value["fill_contract"] = contract.clone();
        }
        if let Some(old) = self.orders.get(order) {
            return if old.as_ref() == &value {
                Ok(())
            } else {
                Err(err("SETTLEMENT_ORDER_BINDING_CONFLICT"))
            };
        }
        let value = Arc::new(value);
        if let Some(finite) = &mut self.finite {
            finite.admit(order, value.clone(), self.capacity, !self.orders.is_empty())?;
            self.orders.insert(order.into(), value);
            self.issued = ordinal;
            return Ok(());
        }
        bounded(&value, 2048)?;
        if self.orders.len() >= self.capacity {
            return Err(err("SETTLEMENT_ADMISSION_CAPACITY"));
        }
        let mut candidate = self.clone();
        candidate.orders.insert(order.into(), value);
        candidate.issued = ordinal;
        candidate.check_budget()?;
        candidate.check_size()?;
        *self = candidate;
        Ok(())
    }
    fn check_budget(&self) -> Result<(), Error> {
        let mut slots = self.instructions.len() as u64;
        for (id, order) in &self.orders {
            let precision = u8::try_from(uint(&order["precision"])?)
                .map_err(|_| err("SETTLEMENT_QUANTITY_PRECISION"))?;
            let limit = fill_limit(order.get("fill_contract"), precision)?;
            let mut remaining = units(&order["quantity"], precision)?;
            let mut count = 0_u64;
            for item in self
                .instructions
                .values()
                .filter(|v| v["instruction"]["input"]["order"] == *id)
            {
                count += 1;
                let fill = units(&item["instruction"]["input"]["quantity"], precision)?;
                if let FillLimit::Quantum(quantum) = limit
                    && (fill == 0 || fill % quantum != 0)
                {
                    return Err(err("SETTLEMENT_FILL_QUANTUM_QUANTITY"));
                }
                remaining = remaining
                    .checked_sub(fill)
                    .ok_or_else(|| err("SETTLEMENT_ORDER_OVERFILL"))?;
            }
            let future_slots = match limit {
                FillLimit::PrecisionUnit => remaining,
                FillLimit::Whole if count == 0 => 1,
                FillLimit::Whole if count == 1 && remaining == 0 => 0,
                FillLimit::Whole => return Err(err("SETTLEMENT_WHOLE_FILL_COUNT")),
                FillLimit::Quantum(quantum) => {
                    if remaining % quantum != 0 {
                        return Err(err("SETTLEMENT_FILL_QUANTUM_ORDER"));
                    }
                    remaining / quantum
                }
            };
            slots = slots
                .checked_add(future_slots)
                .ok_or_else(|| err("SETTLEMENT_ADMISSION_CAPACITY"))?;
            if slots > self.capacity as u64 {
                return Err(err("SETTLEMENT_ADMISSION_CAPACITY"));
            }
        }
        Ok(())
    }
    fn check_original_sources(&self, input: &Value) -> Result<(), Error> {
        for old in self.instructions.values() {
            let prior = &old["instruction"]["input"];
            if prior["trade"] == input["trade"]
                || prior["provenance"]["reference"] == input["provenance"]["reference"]
                || prior["provenance"]["instruction"] == input["provenance"]["instruction"]
            {
                return Err(err("SETTLEMENT_TRADE_OR_SOURCE_CONFLICT"));
            }
            if prior["policy"]["id"] == input["policy"]["id"]
                && prior["policy"]["version"] == input["policy"]["version"]
                && prior["policy"] != input["policy"]
            {
                return Err(err("SETTLEMENT_POLICY_VERSION_CONFLICT"));
            }
            if prior["calendar"]["calendar_id"] == input["calendar"]["calendar_id"]
                && prior["calendar"]["calendar_version"] == input["calendar"]["calendar_version"]
                && prior["calendar"] != input["calendar"]
            {
                return Err(err("SETTLEMENT_CALENDAR_VERSION_CONFLICT"));
            }
        }
        Ok(())
    }

    pub fn register(&mut self, instruction: &Instruction) -> Result<(), Error> {
        let input = &instruction.value["input"];
        if OWNER.iter().any(|k| self.config[k] != input["scope"][k])
            || self.config["currency"] != input["currency"]
        {
            return Err(err("SETTLEMENT_OWNER_CONTEXT"));
        }
        if let Some(old) = self.instructions.get(instruction.id()) {
            if old["instruction"] != instruction.value {
                return Err(err("SETTLEMENT_INSTRUCTION_CONFLICT"));
            }
            return Ok(());
        }
        if self.finite.is_none() {
            self.check_original_sources(input)?;
        }

        let order = self
            .orders
            .get(text(&input["order"])?)
            .ok_or_else(|| err("SETTLEMENT_ORDER_NOT_ADMITTED"))?;
        if order["scope"] != input["scope"] || order["side"] != input["side"] {
            return Err(err("SETTLEMENT_ORDER_BINDING_CONFLICT"));
        }
        let precision = u8::try_from(uint(&order["precision"])?)
            .map_err(|_| err("SETTLEMENT_QUANTITY_PRECISION"))?;
        let quantity = units(&input["quantity"], precision)?;
        if quantity == 0 {
            return Err(err("SETTLEMENT_QUANTITY"));
        }
        match fill_limit(order.get("fill_contract"), precision)? {
            FillLimit::Whole
                if quantity != units(&order["quantity"], precision)?
                    || self.finite.is_none()
                        && self
                            .instructions
                            .values()
                            .any(|v| v["instruction"]["input"]["order"] == input["order"]) =>
            {
                return Err(err("SETTLEMENT_WHOLE_FILL_QUANTITY_OR_COUNT"));
            }
            FillLimit::Quantum(quantum) if quantity % quantum != 0 => {
                return Err(err("SETTLEMENT_FILL_QUANTUM_QUANTITY"));
            }
            _ => {}
        }
        if self.finite.is_none() && self.instructions.len() >= self.capacity {
            return Err(err("SETTLEMENT_ADMISSION_CAPACITY"));
        }
        let mut flags = json!({});
        for k in AXES {
            flags[k] =
                json!(day(&instruction.value["schedule"][k])? <= day(&input["trading_day"])?);
        }
        let status = status(&flags);
        let state = json!({"instruction":instruction.value,"flags":flags,"status":status,"version":1,"through":input["trading_day"],"time":input["time"],"maturities":[]});
        // Reserve the largest possible receipt before installing this fact. Dates and
        // timestamps each have a 256-byte input bound; versions cannot exceed seven.
        // Every subset of these six immutable transitions is smaller than this shape.
        let max_time: onlyalpha_json::Number = "9".repeat(256).parse().expect("integer spelling");
        let request = json!({"instruction":instruction.id(),"through":"9".repeat(256),"time":max_time,"expected_version":6});
        let transitions = AXES
            .iter()
            .map(|k| json!({"kind":k,"effective_on":instruction.value["schedule"][k]}))
            .collect::<Vec<_>>();
        bounded(&request, 1024)?;
        bounded(
            &maturity_body(&state, &request, json!(transitions), true, true)?,
            4096 - 80,
        )?;
        let state = Arc::new(state);
        if let Some(finite) = &mut self.finite {
            finite.register(instruction.id(), state.clone(), &self.instructions)?;
            self.instructions.insert(instruction.id().into(), state);
            return Ok(());
        }
        let mut candidate = self.clone();
        candidate
            .instructions
            .insert(instruction.id().into(), state);
        candidate.check_budget()?;
        candidate.check_size()?;
        *self = candidate;
        Ok(())
    }
    pub fn snapshot(&self, instruction: &str) -> Result<Value, Error> {
        self.instructions
            .get(instruction)
            .map(|s| s.as_ref().clone())
            .ok_or_else(|| err("SETTLEMENT_INSTRUCTION_UNKNOWN"))
    }
    pub fn snapshots(&self) -> Vec<Value> {
        self.instructions
            .values()
            .map(|s| s.as_ref().clone())
            .collect()
    }
    pub fn sequence_head(&self) -> u64 {
        self.instructions
            .values()
            .map(|s| s["version"].as_u64().expect("version") - 1)
            .sum()
    }
    pub fn due(&self, through: &str) -> Result<Vec<Value>, Error> {
        let end = day(&json!(through))?;
        let mut rows = vec![];
        let mut visit = |id: &str, s: &Value| -> Result<(), Error> {
            for k in AXES {
                let effective = &s["instruction"]["schedule"][k];
                if s["flags"][k] == false && day(effective)? <= end {
                    rows.push(json!({"instruction":id,"transition":k,"effective_on":effective,"version":s["version"],"before_hash":digest(s),"scope":s["instruction"]["input"]["scope"]}));
                }
            }
            Ok(())
        };
        if let Some(finite) = &self.finite {
            for id in &finite.pending {
                visit(id, &self.instructions[id])?;
            }
        } else {
            for (id, s) in &self.instructions {
                visit(id, s)?;
            }
        }
        rows.sort_by_key(|r| {
            (
                r["effective_on"].as_str().unwrap().to_owned(),
                r["instruction"].as_str().unwrap().to_owned(),
                r["transition"].as_str().unwrap().to_owned(),
            )
        });
        Ok(rows)
    }
    pub fn mature(
        &mut self,
        id: &str,
        through: &str,
        at: Value,
        expected_version: u64,
    ) -> Result<Maturity, Error> {
        let end = day(&json!(through))?;
        let t = time(&at)?;
        let at = t.to_record()["unix_nanos"].clone();
        let request = json!({"instruction":id,"through":through,"time":at,"expected_version":expected_version});
        let old = self
            .instructions
            .get(id)
            .map(Arc::as_ref)
            .ok_or_else(|| err("SETTLEMENT_INSTRUCTION_UNKNOWN"))?;
        for item in old["maturities"].as_array().expect("maturities") {
            if item["request"] == request {
                return Ok(Maturity {
                    value: item["result"].clone(),
                });
            }
        }
        if old["version"] != expected_version
            || end < day(&old["through"])?
            || t < time(&old["time"])?
        {
            return Err(err("SETTLEMENT_MATURITY_PRECONDITION"));
        }
        let mut state = old.clone();
        let mut transitions = vec![];
        for k in AXES {
            let effective = &old["instruction"]["schedule"][k];
            if old["flags"][k] == false && day(effective)? <= end {
                state["flags"][k] = json!(true);
                transitions.push(json!({"kind":k,"effective_on":effective}));
            }
        }
        if transitions.is_empty() {
            return Err(err("SETTLEMENT_NO_DUE_TRANSITION"));
        }
        let asset = old["flags"]["asset_trade_available"] == false
            && state["flags"]["asset_trade_available"] == true
            && old["instruction"]["input"]["side"] == "BUY";
        let cash = old["flags"]["cash_withdrawable"] == false
            && state["flags"]["cash_withdrawable"] == true;
        let body = maturity_body(old, &request, json!(transitions), asset, cash)?;
        bounded(&request, 1024)?;
        bounded(&body, 4096 - 80)?;
        let mut result = body.clone();
        result["id"] = json!(format!("SMAT-{}", digest(&body)));
        state["status"] = json!(status(&state["flags"]));
        state["version"] = json!(expected_version + 1);
        state["through"] = json!(through);
        state["time"] = at;
        state["maturities"]
            .as_array_mut()
            .expect("array")
            .push(json!({"request":request,"result":result}));
        let state = Arc::new(state);
        if let Some(finite) = &mut self.finite {
            finite.mature(id, &state, self.instructions.len())?;
            self.instructions.insert(id.into(), state);
            return Ok(Maturity { value: result });
        }
        bounded(&state, STATE_BYTES)?;
        let mut candidate = self.clone();
        candidate.instructions.insert(id.into(), state);
        candidate.check_budget()?;
        candidate.check_size()?;
        *self = candidate;
        Ok(Maturity { value: result })
    }
    fn check_size(&self) -> Result<(), Error> {
        if onlyalpha_json::compact_len(&self.checkpoint()) > CHECKPOINT_BYTES {
            return Err(err("SETTLEMENT_CHECKPOINT_BOUND"));
        }
        Ok(())
    }
    pub fn checkpoint(&self) -> Value {
        let version = if self
            .orders
            .values()
            .any(|v| v.get("fill_contract").is_some())
        {
            2
        } else {
            1
        };
        let orders = self
            .orders
            .iter()
            .map(|(k, v)| (k, v.as_ref()))
            .collect::<BTreeMap<_, _>>();
        let instructions = self
            .instructions
            .iter()
            .map(|(k, v)| (k, v.as_ref()))
            .collect::<BTreeMap<_, _>>();
        json!({"schema_version":version,"config":self.config,"capacity":self.capacity,"orders":orders,"instructions":instructions})
    }

    pub fn restore(&mut self, v: &Value, expected: &str) -> Result<(), Error> {
        self.restore_inner(v, expected, None)
    }

    /// For a verified finite cash composition, replay the exact Order inventory
    /// along with the original Settlement checkpoint. The latter has no field
    /// for unused orders. Without Order evidence `restore` keeps them reserved.
    pub fn restore_with_orders<'a>(
        &mut self,
        v: &Value,
        expected: &str,
        orders: impl IntoIterator<Item = &'a OnlyOrderSnapshot>,
    ) -> Result<(), Error> {
        if self.finite.is_none() {
            return Err(err("SETTLEMENT_FINITE_CASH_CONFIG"));
        }
        let originals = v["orders"]
            .as_object()
            .ok_or_else(|| err("SETTLEMENT_CHECKPOINT_ORDERS"))?;
        let mut inventory = BTreeMap::new();
        for order in orders {
            let id = order.order_id().value();
            if !originals.contains_key(id) || inventory.insert(id, order).is_some() {
                return Err(err("SETTLEMENT_CHECKPOINT_ORDER_COVERAGE"));
            }
        }
        self.restore_inner(v, expected, Some(inventory))
    }

    fn restore_inner(
        &mut self,
        v: &Value,
        expected: &str,
        inventory: Option<BTreeMap<&str, &OnlyOrderSnapshot>>,
    ) -> Result<(), Error> {
        if self.finite.is_none() {
            bounded(v, CHECKPOINT_BYTES)?;
        }
        fields(
            v,
            &[
                "schema_version",
                "config",
                "capacity",
                "orders",
                "instructions",
            ],
        )?;
        if !matches!(v["schema_version"].as_u64(), Some(1 | 2))
            || v["config"] != self.config
            || v["capacity"] != self.capacity
        {
            return Err(err("SETTLEMENT_CHECKPOINT_CONTEXT"));
        }
        if self.finite.is_some() {
            Finite::check_checkpoint(v)?;
        }
        if digest(v) != expected {
            return Err(err("SETTLEMENT_CHECKPOINT_CONTEXT"));
        }
        let rows = v["instructions"]
            .as_object()
            .filter(|r| self.finite.is_some() || r.len() <= self.capacity)
            .ok_or_else(|| err("SETTLEMENT_CHECKPOINT_INSTRUCTIONS"))?;
        let orders = v["orders"]
            .as_object()
            .filter(|r| self.finite.is_some() || r.len() <= self.capacity)
            .ok_or_else(|| err("SETTLEMENT_CHECKPOINT_ORDERS"))?;
        let mut by_order = BTreeMap::<&str, Vec<(&String, &Value)>>::new();
        for (id, state) in rows {
            let order = text(&state["instruction"]["input"]["order"])?;
            if !orders.contains_key(order) {
                return Err(err("SETTLEMENT_CHECKPOINT_INSTRUCTION"));
            }
            by_order.entry(order).or_default().push((id, state));
        }
        let mut terminals = BTreeMap::new();
        if let Some(inventory) = inventory {
            if inventory.len() != orders.len() {
                return Err(err("SETTLEMENT_CHECKPOINT_ORDER_COVERAGE"));
            }
            for (id, snapshot) in inventory {
                let order = orders
                    .get(id)
                    .ok_or_else(|| err("SETTLEMENT_CHECKPOINT_ORDER_COVERAGE"))?;
                check_order(snapshot, order)?;
                // Only the authenticated whole-fill path has this one-to-one
                // relation. A pending order has no settlement instruction yet.
                let consistent = match by_order.get(id).map(Vec::as_slice) {
                    None => snapshot.filled_quantity().value().is_zero(),
                    Some([(_, state)]) => {
                        snapshot.status().as_str() == "FILLED"
                            && snapshot.fill_count() == &bigdecimal::num_bigint::BigInt::from(1)
                            && snapshot.last_trade_id().as_ref().is_some_and(|trade| {
                                state["instruction"]["input"]["trade"] == trade.value()
                            })
                    }
                    Some(_) => false,
                };
                if !consistent {
                    return Err(err("SETTLEMENT_CHECKPOINT_ORDER_FILL"));
                }
                if unfilled_terminal(snapshot) {
                    terminals.insert(id, snapshot);
                }
            }
        }
        if !self.instructions.is_empty() || !self.orders.is_empty() {
            let matches = self.finite.as_ref().is_none_or(|finite| {
                finite.released.len() == terminals.len()
                    && terminals.iter().all(|(id, snapshot)| {
                        finite.released.get(*id) == Some(&digest(&snapshot.to_record()))
                    })
            });
            return if matches && self.checkpoint() == *v {
                Ok(())
            } else {
                Err(err("SETTLEMENT_RESTORE_FRESH_ONLY"))
            };
        }
        let mut ordered = Vec::new();
        for (key, value) in orders {
            let mut order_fields =
                vec!["ordinal", "order", "scope", "side", "quantity", "precision"];
            if value.get("fill_contract").is_some() {
                if v["schema_version"] != 2 {
                    return Err(err("SETTLEMENT_CHECKPOINT_WHOLE_FILL_SCHEMA"));
                }
                order_fields.push("fill_contract");
            }
            fields(value, &order_fields)?;
            if value["order"] != *key {
                return Err(err("SETTLEMENT_CHECKPOINT_ORDER_ID"));
            }
            ordered.push((uint(&value["ordinal"])?, key, value));
        }
        ordered.sort_by_key(|row| row.0);
        let mut fresh = if self.finite.is_some() {
            Self::new_finite_cash(self.config.clone())?
        } else {
            Self::new(self.config.clone(), self.capacity)?
        };
        // Replay complete preceding orders before later admissions. Remaining-quantity slots only decrease.
        for (ordinal, key, value) in ordered {
            if Some(ordinal) != fresh.issued.checked_add(1) {
                return Err(err("SETTLEMENT_CHECKPOINT_ORDER_SEQUENCE"));
            }
            let precision = u8::try_from(uint(&value["precision"])?)
                .map_err(|_| err("SETTLEMENT_QUANTITY_PRECISION"))?;
            let scope_value = value["scope"].clone();
            let side = text(&value["side"])?;
            let quantity = text(&value["quantity"])?;
            match value.get("fill_contract") {
                Some(contract) if contract["kind"] == "BACKTEST_FILL_QUANTUM" => {
                    fresh.admit_fill_quantum_order(
                        scope_value,
                        key,
                        side,
                        quantity,
                        precision,
                        contract,
                    )?;
                }
                Some(contract) => {
                    fresh.admit_whole_fill_order(
                        scope_value,
                        key,
                        side,
                        quantity,
                        precision,
                        contract,
                    )?;
                }
                None => fresh.admit_order(scope_value, key, side, quantity, precision)?,
            }
            if fresh.orders[key].as_ref() != value {
                return Err(err("SETTLEMENT_CHECKPOINT_ORDER_CANONICAL"));
            }
            if let Some(snapshot) = terminals.get(key.as_str()) {
                fresh.release_unfilled(snapshot)?;
            }
            for (id, state) in by_order.remove(key.as_str()).unwrap_or_default() {
                let instruction = compile(state["instruction"]["input"].clone())?;
                if instruction.id() != id || instruction.value != state["instruction"] {
                    return Err(err("SETTLEMENT_CHECKPOINT_INSTRUCTION"));
                }
                fresh.register(&instruction)?;
                let events = state["maturities"]
                    .as_array()
                    .filter(|a| a.len() <= 6)
                    .ok_or_else(|| err("SETTLEMENT_CHECKPOINT_MATURITIES"))?;
                for e in events {
                    let q = &e["request"];
                    let effect = fresh.mature(
                        id,
                        text(&q["through"])?,
                        q["time"].clone(),
                        uint(&q["expected_version"])?,
                    )?;
                    if effect.value != e["result"] {
                        return Err(err("SETTLEMENT_CHECKPOINT_MATURITY"));
                    }
                }
            }
        }
        if fresh.checkpoint() != *v {
            return Err(err("SETTLEMENT_CHECKPOINT_NONCANONICAL"));
        }
        *self = fresh;
        Ok(())
    }
}
fn status(flags: &Value) -> &'static str {
    if AXES.iter().all(|k| flags[k] == true) {
        "COMPLETED"
    } else if AXES.iter().any(|k| flags[k] == true) {
        "PARTIALLY_EFFECTIVE"
    } else {
        "PENDING"
    }
}

fn maturity_body(
    old: &Value,
    request: &Value,
    transitions: Value,
    asset: bool,
    cash: bool,
) -> Result<Value, Error> {
    let input = &old["instruction"]["input"];
    let p = currency(&input["currency"])?;
    let credit = external(
        old["instruction"]["cash_flow"]
            .as_str()
            .expect("cash")
            .parse::<BigDecimal>(),
    )?
    .max(BigDecimal::zero());
    let id = &request["instruction"];
    let through = &request["through"];
    let at = &request["time"];
    let expected_version = uint(&request["expected_version"])?;
    let body = json!({"schema_version":1,"instruction":id,"scope":input["scope"],"order":input["order"],"trade":input["trade"],"position":input["position"],"position_cycle":input["position_cycle"],"allocation":input["allocation"],"allocation_cycle":input["allocation_cycle"],"currency":input["currency"],"before_version":expected_version,"after_version":expected_version+1,"before_hash":digest(old),"through":through,"time":at,"transitions":transitions,"asset_quantity":if asset{input["quantity"].clone()}else{json!("0")},"cash_amount":if cash{json!(credit.with_scale(i64::from(p)).to_plain_string())}else{money(&json!("0"),p)?}});
    Ok(body)
}

fn validate_whole_fill_contract(contract: &Value) -> Result<(), Error> {
    bounded(contract, 1024)?;
    fields(
        contract,
        &[
            "schema_version",
            "kind",
            "maximum_fill_count",
            "model_fingerprint",
            "model",
            "fee_estimate_assumptions_fingerprint",
        ],
    )?;
    let model = &contract["model"];
    fields(
        model,
        &[
            "schema_version",
            "kind",
            "runtime_kind",
            "maximum_fill_count",
            "configuration_fingerprint",
            "policy_fingerprint",
        ],
    )?;
    if contract["schema_version"] != 1
        || contract["kind"] != "BACKTEST_WHOLE_FILL"
        || contract["maximum_fill_count"] != 1
        || model["schema_version"] != 1
        || model["kind"] != "GUARANTEED_WHOLE_FILL"
        || model["runtime_kind"] != "BACKTEST"
        || model["maximum_fill_count"] != 1
        || contract["model_fingerprint"] != digest(model)
    {
        return Err(err("SETTLEMENT_WHOLE_FILL_CONTRACT"));
    }
    fingerprint(&model["configuration_fingerprint"])?;
    fingerprint(&model["policy_fingerprint"])?;
    fingerprint(&contract["model_fingerprint"])?;
    fingerprint(&contract["fee_estimate_assumptions_fingerprint"])?;
    Ok(())
}

#[derive(Clone, Copy)]
enum FillLimit {
    PrecisionUnit,
    Whole,
    Quantum(u64),
}

fn fill_limit(contract: Option<&Value>, precision: u8) -> Result<FillLimit, Error> {
    match contract {
        None => Ok(FillLimit::PrecisionUnit),
        Some(contract) if contract["kind"] == "BACKTEST_WHOLE_FILL" => Ok(FillLimit::Whole),
        Some(contract) if contract["kind"] == "BACKTEST_FILL_QUANTUM" => Ok(FillLimit::Quantum(
            quantum_units(&contract["model"]["minimum_fill_quantity"], precision)?,
        )),
        Some(_) => Err(err("SETTLEMENT_FILL_CONTRACT_KIND")),
    }
}

fn quantum_units(value: &Value, precision: u8) -> Result<u64, Error> {
    let amount = number(value)?;
    if amount.is_zero() || value.as_str() != Some(amount.normalized().to_plain_string().as_str()) {
        return Err(err("SETTLEMENT_FILL_QUANTUM_QUANTITY"));
    }
    units(value, precision)
}

fn validate_fill_quantum_contract(contract: &Value, precision: u8) -> Result<(), Error> {
    bounded(contract, 1024)?;
    fields(
        contract,
        &[
            "schema_version",
            "kind",
            "model_fingerprint",
            "model",
            "fee_estimate_assumptions_fingerprint",
        ],
    )?;
    let model = &contract["model"];
    fields(
        model,
        &[
            "schema_version",
            "kind",
            "runtime_kind",
            "minimum_fill_quantity",
            "configuration_fingerprint",
            "policy_fingerprint",
        ],
    )?;
    if contract["schema_version"] != 1
        || contract["kind"] != "BACKTEST_FILL_QUANTUM"
        || model["schema_version"] != 1
        || model["kind"] != "GUARANTEED_FILL_QUANTUM"
        || model["runtime_kind"] != "BACKTEST"
        || contract["model_fingerprint"] != digest(model)
    {
        return Err(err("SETTLEMENT_FILL_QUANTUM_CONTRACT"));
    }
    fingerprint(&model["configuration_fingerprint"])?;
    fingerprint(&model["policy_fingerprint"])?;
    fingerprint(&contract["model_fingerprint"])?;
    fingerprint(&contract["fee_estimate_assumptions_fingerprint"])?;
    quantum_units(&model["minimum_fill_quantity"], precision)?;
    Ok(())
}

#[cfg(test)]
#[path = "tests/authority_fill_quantum.rs"]
mod fill_quantum_tests;

#[cfg(test)]
#[path = "tests/finite_cash.rs"]
mod finite_cash_tests;
