use crate::model::*;
use bigdecimal::{BigDecimal, Zero};
use num_bigint::BigInt;
use onlyalpha_domain::{
    base::OnlyDomainModel,
    execution_history::{CommandJournal, ExecutionHistory, ReceiptIndex},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    sync::{Arc, OnceLock},
};

#[derive(Clone, Debug)]
pub struct Effect {
    original: Arc<Value>,
    config: Arc<Value>,
    capacity: usize,
    before: String,
    after: String,
}

fn replay_command(row: &Value) -> Value {
    let mut command = row["command"].clone();
    if command["action"] == "RESERVE" {
        command["reservation"] = Value::Null;
    }
    command
}

impl Effect {
    /// Replayable producer input, bound to the entire before/after history.
    pub fn replay_input(&self) -> Value {
        let mut replay = json!({"schema_version":1,"capacity":self.capacity,"before_hash":self.before,"after_hash":self.after});
        replay["config"] = self.config.as_ref().clone();
        replay["command"] = replay_command(&self.original);
        replay
    }
    pub fn record(&self) -> Value {
        self.original["result"].clone()
    }
}
const PAGE_ROWS: usize = 512;

#[derive(Clone)]
pub struct Manager {
    config: Arc<Value>,
    capacity: usize,
    observation_capacity: Option<usize>,
    states: BTreeMap<String, Arc<Value>>,
    records: CommandJournal,
    instructions: ReceiptIndex<String, usize>,
    sources: ReceiptIndex<String, usize>,
    lifecycle_count: usize,
    maintenance_count: usize,
    // 只由本实例已接受的记录派生，恢复时从空历史重建。
    prefix: Sha256,
    // 同一历史头在派生回执和账户复核时会反复读取。只缓存本实例从原件算出的摘要。
    checkpoint_hash: OnceLock<String>,
    record_bytes: usize,
    record_nodes: usize,
}
impl Manager {
    pub fn new(config: Value, capacity: usize) -> Result<Self, Error> {
        bounded(&config, 2048)?;
        let mut keys = vec![
            "engine",
            "runtime",
            "account",
            "gateway",
            "generation",
            "runtime_kind",
            "currency",
        ];
        let observation_capacity = if let Some(v) = config.get("observation_capacity") {
            keys.push("observation_capacity");
            let limit =
                usize::try_from(uint(v)?).map_err(|_| err("MARGIN_OBSERVATION_CAPACITY"))?;
            if limit == 0 || limit > capacity || config["runtime_kind"] != "BACKTEST" {
                return Err(err("MARGIN_OBSERVATION_CAPACITY"));
            }
            Some(limit)
        } else {
            None
        };
        if let Some(limit) = config.get("model_notional_limit") {
            if observation_capacity.is_none() || (!limit.is_null() && number(limit)?.is_zero()) {
                return Err(err("MARGIN_MODEL_LIMIT"));
            }
            keys.push("model_notional_limit");
        }
        if let Some(profile) = config.get("entry_profile") {
            keys.push("entry_profile");
            if observation_capacity.is_none()
                || config["runtime_kind"] != "BACKTEST"
                || profile.as_str() != Some("LINEAR_NETTING_CROSS")
            {
                return Err(err("MARGIN_ENTRY_PROFILE"));
            }
        }
        let records = if let Some(pin) = config.get("minute_input_pin") {
            keys.push("minute_input_pin");
            fingerprint(pin)?;
            if capacity != PAGE_ROWS
                || observation_capacity != Some(PAGE_ROWS)
                || config.get("entry_profile").is_none()
                || config.get("model_notional_limit").is_none()
            {
                return Err(err("MARGIN_MINUTE_CONFIGURATION"));
            }
            CommandJournal::Segmented(ExecutionHistory::new("MARGIN", &config))
        } else {
            CommandJournal::Continuous(Vec::new())
        };
        fields(&config, &keys)?;
        for k in OWNER {
            id(&config[k])?;
        }
        fingerprint(&config["generation"])?;
        if !matches!(text(&config["runtime_kind"])?, "BACKTEST" | "SIM" | "LIVE")
            || capacity == 0
            || capacity > 512
            || currency(&config["currency"])? > 18
        {
            return Err(err("MARGIN_CONFIG"));
        }
        // 规范键序下，capacity、config 和只追加的 records 位于 schema_version、states 之前。
        let head = onlyalpha_json::compact_bytes(
            &json!({"capacity":capacity, "config":config, "records":[]}),
        );
        let prefix = Sha256::new_with_prefix(head.strip_suffix(b"]}").expect("empty records"));
        Ok(Self {
            config: Arc::new(config),
            capacity,
            observation_capacity,
            states: BTreeMap::new(),
            records,
            instructions: ReceiptIndex::default(),
            sources: ReceiptIndex::default(),
            lifecycle_count: 0,
            maintenance_count: 0,
            prefix,
            checkpoint_hash: OnceLock::new(),
            record_bytes: 0,
            record_nodes: 0,
        })
    }
    /// 只读观测已有历史；到达上界的实例继续处理既有订单的成交及终态。
    pub fn observation_capacity_reached(&self) -> bool {
        !self.records.is_segmented()
            && self
                .observation_capacity
                .is_some_and(|limit| self.maintenance_count >= limit)
    }
    /// 使用同一 instrument 实际已开仓数量和冻结的模型上界核对标记名义。
    pub fn covers_open_notional(
        &self,
        instrument: &str,
        marked_unit_notional: &str,
    ) -> Result<bool, Error> {
        if marked_unit_notional.len() > 256 {
            return Err(err("MARGIN_MARK_EXPOSURE"));
        }
        let unit: BigDecimal = external(marked_unit_notional.parse())?;
        let (_, scale) = unit.as_bigint_and_exponent();
        if unit <= BigDecimal::zero() || !(-128..=36).contains(&scale) {
            return Err(err("MARGIN_MARK_EXPOSURE"));
        }
        let limit = &self.config["model_notional_limit"];
        if limit.is_null() {
            return Ok(true);
        }
        let mut quantity = BigDecimal::zero();
        for state in self
            .states
            .values()
            .filter(|s| s["scope"]["instrument"] == instrument)
        {
            quantity += number(&state["open"])?;
        }
        Ok(quantity * unit <= number(limit)?)
    }
    pub fn snapshot(&self, id: &str) -> Result<Value, Error> {
        self.states
            .get(id)
            .map(|s| s.as_ref().clone())
            .ok_or_else(|| err("MARGIN_RESERVATION_UNKNOWN"))
    }
    pub fn snapshots(&self) -> Vec<Value> {
        self.states.values().map(|s| s.as_ref().clone()).collect()
    }
    pub fn release_quote(&self, id: &str, quantity: &str) -> Result<Value, Error> {
        let state = self.snapshot(id)?;
        let p = currency(&self.config["currency"])?;
        let precision = u8::try_from(uint(&state["quantity_precision"])?)
            .map_err(|_| err("MARGIN_QUANTITY_PRECISION"))?;
        let part = units(&json!(quantity), precision)?;
        let whole = units(&state["open"], precision)?;
        if part == 0 || part > whole {
            return Err(err("MARGIN_RELEASE_QUANTITY"));
        }
        Ok(
            json!({"amount":proportional(&number(&state["occupied"])?,part,whole,p)?.to_plain_string(),"maintenance":proportional(&number(&state["maintenance"])?,part,whole,p)?.to_plain_string(),"version":state["version"],"before_hash":digest(&state)}),
        )
    }
    fn entry_profile(&self) -> bool {
        self.config.get("entry_profile").is_some()
    }
    // 当前 Mark 可改变维护额，不能改变已占用的入场证明。
    fn entry_pool_supports(
        &self,
        command: &Value,
        amount: &BigDecimal,
        maintenance: &BigDecimal,
    ) -> Result<bool, Error> {
        let mut occupied = amount.clone();
        let mut entry_maintenance = maintenance.clone();
        for state in self.states.values().filter(|s| same_entry_pool(s, command)) {
            occupied += number(&state["occupied"])?;
            entry_maintenance += number(&state["entry_maintenance"])?;
        }
        Ok(entry_maintenance <= occupied)
    }
    fn checkpoint_version(&self) -> u8 {
        if self.records.is_segmented() {
            3
        } else if self.observation_capacity.is_some() {
            2
        } else {
            1
        }
    }
    /// 验证已有管理器是否属于同一完整配置和容量。
    pub fn matches_context(&self, config: &Value, capacity: usize) -> bool {
        self.config.as_ref() == config && self.capacity == capacity
    }
    /// 返回与 digest(&self.checkpoint()) 一致的完整检查点摘要。
    pub fn checkpoint_digest(&self) -> String {
        self.checkpoint_hash
            .get_or_init(|| self.compute_checkpoint_digest())
            .clone()
    }
    fn compute_checkpoint_digest(&self) -> String {
        let mut hash = self.prefix.clone();
        let mut tail = json!({"schema_version":self.checkpoint_version()});
        tail["states"] = self.state_record();
        let tail = onlyalpha_json::compact_bytes(&tail);
        if self.records.is_segmented() && !self.records.is_empty() {
            hash.update(b"]");
        }
        hash.update(b"],");
        hash.update(tail.strip_prefix(b"{").expect("checkpoint suffix"));
        onlyalpha_domain::execution_history::digest_hex(&hash.finalize())
    }
    fn state_record(&self) -> Value {
        Value::Object(
            self.states
                .iter()
                .map(|(key, state)| (key.clone(), state.as_ref().clone()))
                .collect(),
        )
    }
    fn empty_history_checkpoint(&self) -> Value {
        let mut checkpoint = json!({"schema_version":self.checkpoint_version(),"capacity":self.capacity,"records":[]});
        checkpoint["config"] = self.config.as_ref().clone();
        checkpoint["states"] = self.state_record();
        checkpoint
    }
    /// 按原始入账顺序借用已验证的保证金指令及结果，包括此前各页。
    pub fn records(&self) -> impl Iterator<Item = &Value> {
        self.records.iter().map(Arc::as_ref)
    }
    pub fn checkpoint(&self) -> Value {
        let mut checkpoint = self.empty_history_checkpoint();
        let mut rows = self.records().cloned();
        checkpoint["records"] = if self.records.is_segmented() {
            Value::Array(
                (0..self.records.len().div_ceil(PAGE_ROWS))
                    .map(|_| Value::Array(rows.by_ref().take(PAGE_ROWS).collect()))
                    .collect(),
            )
        } else {
            Value::Array(rows.collect())
        };
        checkpoint
    }
    fn append_record(&mut self, record: Arc<Value>) -> Result<(), Error> {
        // 按最终检查点的实际深度、页节点和分隔符计量。翻页只切分原件，不重置经济历史。
        let index = self.records.len();
        let paged = self.records.is_segmented();
        let start = paged && index.is_multiple_of(PAGE_ROWS);
        if (!paged && index >= 4096) || (start && index / PAGE_ROWS >= 4096) {
            return Err(err("MARGIN_ARRAY_BOUND"));
        }
        self.record_nodes = checked_nodes(
            &record,
            if paged { 3 } else { 2 },
            self.record_nodes + usize::from(start),
        )?;
        let command = &record["command"];
        self.instructions
            .bind(id(&command["id"])?.to_owned(), index)
            .map_err(|_| err("MARGIN_INSTRUCTION_CONFLICT"))?;
        self.sources
            .bind(id(&command["source_ref"])?.to_owned(), index)
            .map_err(|_| err("MARGIN_SOURCE_ALIAS"))?;
        match command["action"].as_str() {
            Some("MARK_MAINTENANCE") => self.maintenance_count += 1,
            Some("MARK_UNAVAILABLE" | "MARK_OUTSIDE_MODEL") => (),
            _ => self.lifecycle_count += 1,
        }
        let bytes = onlyalpha_json::compact_bytes(&record);
        if index != 0 {
            self.prefix
                .update(if start { b"],[".as_slice() } else { b"," });
            self.record_bytes += 1;
        } else if start {
            self.prefix.update(b"[");
        }
        self.prefix.update(&bytes);
        self.record_bytes += bytes.len() + if start { 2 } else { 0 };
        self.records
            .try_push(record, None, (index + 1) as u64)
            .map_err(|_| err("MARGIN_CHECKPOINT_RECORDS"))?;
        self.check_budget()?;
        bounded_with_prefix(
            &self.empty_history_checkpoint(),
            33554432,
            self.record_nodes,
            self.record_bytes,
        )
    }
    pub fn apply(&mut self, input: &Value) -> Result<Effect, Error> {
        bounded(input, 8192)?;
        let mut keys = vec![
            "schema_version",
            "id",
            "scope",
            "reservation",
            "source_order",
            "source_trade",
            "source_ref",
            "source_fingerprint",
            "mode",
            "isolation",
            "position_side",
            "action",
            "quantity",
            "quantity_precision",
            "amount",
            "maintenance",
            "time",
            "expected_version",
            "before_hash",
        ];
        let action = text(&input["action"])?;
        let observation = matches!(
            action,
            "MARK_MAINTENANCE" | "MARK_UNAVAILABLE" | "MARK_OUTSIDE_MODEL"
        );
        let domain_proof = observation && self.config.get("model_notional_limit").is_some();
        if domain_proof {
            keys.push("marked_unit_notional");
        }
        fields(input, &keys)?;
        if action == "MARK_OUTSIDE_MODEL" && !domain_proof {
            return Err(err("MARGIN_MARK_DOMAIN"));
        }
        if input["schema_version"] != if observation { 2 } else { 1 }
            || (observation
                && (self.observation_capacity.is_none()
                    || input["scope"]["runtime_kind"] != "BACKTEST"
                    || input["mode"] != "CROSS"))
        {
            return Err(err("MARGIN_SCHEMA"));
        }
        if self.entry_profile() && input["mode"] != "CROSS" {
            return Err(err("MARGIN_ENTRY_PROFILE"));
        }
        scope(&input["scope"])?;
        bounded(&input["scope"], 2048)?;
        for k in OWNER {
            if self.config[k] != input["scope"][k] {
                return Err(err("MARGIN_OWNER"));
            }
        }
        let _: onlyalpha_domain::identifiers::OnlyInstrumentId =
            external(text(&input["scope"]["instrument"])?.parse())?;
        for k in ["id", "source_order", "source_ref"] {
            id(&input[k])?;
        }
        fingerprint(&input["source_fingerprint"])?;
        if !matches!(
            action,
            "RESERVE"
                | "OCCUPY"
                | "RELEASE_RESERVED"
                | "RELEASE_OCCUPIED"
                | "MARK_MAINTENANCE"
                | "MARK_UNAVAILABLE"
                | "MARK_OUTSIDE_MODEL"
        ) {
            return Err(err("MARGIN_ACTION"));
        }
        if !matches!(text(&input["mode"])?, "CROSS" | "ISOLATED")
            || !matches!(text(&input["position_side"])?, "LONG" | "SHORT")
        {
            return Err(err("MARGIN_MODE_OR_SIDE"));
        }
        if input["mode"] == "CROSS" {
            if !input["isolation"].is_null() {
                return Err(err("MARGIN_ISOLATION"));
            }
        } else {
            id(&input["isolation"])?;
        }
        if matches!(action, "OCCUPY" | "RELEASE_OCCUPIED") {
            id(&input["source_trade"])?;
        } else if !input["source_trade"].is_null() {
            return Err(err("MARGIN_TRADE_FAMILY"));
        }
        let p = currency(&self.config["currency"])?;
        let precision = u8::try_from(uint(&input["quantity_precision"])?)
            .map_err(|_| err("MARGIN_QUANTITY_PRECISION"))?;
        let mut command = input.clone();
        command["amount"] = money(&input["amount"], p)?;
        if action == "MARK_OUTSIDE_MODEL" {
            if !input["maintenance"].is_null() {
                return Err(err("MARGIN_MARK_DOMAIN"));
            }
        } else {
            command["maintenance"] = money(&input["maintenance"], p)?;
        }
        command["quantity"] = json!(number(&input["quantity"])?.normalized().to_plain_string());
        let quanta = units(&command["quantity"], precision)?;
        let at = time(&input["time"])?;
        command["time"] = at.to_record()["unix_nanos"].clone();
        if action == "RESERVE" {
            if !input["reservation"].is_null() {
                return Err(err("MARGIN_RESERVE_ID"));
            }
            command["reservation"] = json!(format!(
                "MRES-{}",
                digest(
                    &json!({"scope":input["scope"],"order":input["source_order"],"currency":self.config["currency"],"mode":input["mode"],"isolation":input["isolation"],"position_side":input["position_side"]})
                )
            ));
        } else {
            id(&input["reservation"])?;
        }
        if let Some(&index) = self.instructions.get(id(&command["id"])?) {
            let row = &self.records[index];
            if row["command"] != command {
                return Err(err("MARGIN_INSTRUCTION_CONFLICT"));
            }
            let mut prior = Self::new(self.config.as_ref().clone(), self.capacity)?;
            for entry in self.records.iter().take(index) {
                prior.replay_row(entry)?;
            }
            return prior.apply(&replay_command(row));
        }
        if matches!(action, "RESERVE" | "MARK_MAINTENANCE") && self.observation_capacity_reached() {
            return Err(err("MARGIN_OBSERVATION_HISTORY_LIMIT"));
        }
        if action == "RESERVE"
            && self
                .states
                .values()
                .any(|s| s.get("observation_gap").is_some())
        {
            return Err(err("MARGIN_MAINTENANCE_UNAVAILABLE"));
        }
        let key = text(&command["reservation"])?;
        let old = self
            .states
            .get(key)
            .map(Arc::as_ref)
            .unwrap_or(&Value::Null);
        let expected = uint(&input["expected_version"])?;
        if expected != old["version"].as_u64().unwrap_or(0)
            || command["before_hash"]
                != if old.is_null() {
                    Value::Null
                } else {
                    json!(digest(old))
                }
        {
            return Err(err("MARGIN_BEFORE_PROOF"));
        }
        if !old.is_null() && at < time(&old["time"])? {
            return Err(err("MARGIN_TIME_REGRESSION"));
        }
        if self.sources.get(id(&command["source_ref"])?).is_some() {
            return Err(err("MARGIN_SOURCE_ALIAS"));
        }
        if !command["source_trade"].is_null() {
            for row in self.records.iter() {
                let c = &row["command"];
                if c["source_trade"] == command["source_trade"]
                    && (c["action"] != command["action"]
                        || c["source_order"] != command["source_order"]
                        || c["scope"]["cluster"] != command["scope"]["cluster"]
                        || c["scope"]["revision"] != command["scope"]["revision"]
                        || c["scope"]["instrument"] != command["scope"]["instrument"]
                        || c["mode"] != command["mode"]
                        || c["isolation"] != command["isolation"]
                        || c["position_side"] != command["position_side"]
                        || c["reservation"] == command["reservation"]
                        || action != "RELEASE_OCCUPIED")
                {
                    return Err(err("MARGIN_TRADE_ALIAS"));
                }
            }
        }
        let amount = number(&command["amount"])?;
        // The model supplies no numeric requirement outside its domain. Retain only the prior witness.
        let maintenance = if action == "MARK_OUTSIDE_MODEL" {
            number(&old["maintenance"])?
        } else {
            number(&command["maintenance"])?
        };
        let mut state = old.clone();
        if action == "RESERVE" {
            if !old.is_null()
                || quanta == 0
                || amount == BigDecimal::zero()
                || maintenance != BigDecimal::zero()
                || self
                    .states
                    .values()
                    .any(|s| s["order"] == command["source_order"])
            {
                return Err(err("MARGIN_RESERVE"));
            }
            state = json!({"schema_version":1,"id":key,"scope":command["scope"],"order":command["source_order"],"currency":self.config["currency"],"mode":command["mode"],"isolation":command["isolation"],"position_side":command["position_side"],"quantity_precision":precision,"quantity":command["quantity"],"unfilled":command["quantity"],"open":"0","closed":"0","cancelled":"0","original":command["amount"],"reserved":command["amount"],"occupied":money(&json!("0"),p)?,"released":money(&json!("0"),p)?,"maintenance":money(&json!("0"),p)?,"reserved_released":false,"version":1,"created_at":command["time"],"time":command["time"]});
            if self.entry_profile() {
                state["schema_version"] = json!(2);
                state["entry_maintenance"] = money(&json!("0"), p)?;
            }
        } else {
            if old.is_null() {
                return Err(err("MARGIN_RESERVATION_UNKNOWN"));
            }
            for k in [
                "scope",
                "mode",
                "isolation",
                "position_side",
                "quantity_precision",
            ] {
                if old[k] != command[k] {
                    return Err(err("MARGIN_RESERVATION_CONTEXT"));
                }
            }
            let quantity = number(&command["quantity"])?;
            if action != "RELEASE_OCCUPIED" && old["order"] != command["source_order"] {
                return Err(err("MARGIN_ORDER_OWNER"));
            }
            match action {
                "OCCUPY" => {
                    if old["reserved_released"] == true
                        || quanta == 0
                        || quantity > number(&old["unfilled"])?
                        || amount > number(&old["reserved"])?
                        || if self.entry_profile() {
                            !self.entry_pool_supports(&command, &amount, &maintenance)?
                        } else {
                            maintenance > amount
                        }
                    {
                        return Err(err("MARGIN_OCCUPY"));
                    }
                    if self.entry_profile() {
                        set_money(
                            &mut state,
                            "entry_maintenance",
                            number(&old["entry_maintenance"])? + &maintenance,
                            p,
                        );
                    }
                    set_number(
                        &mut state,
                        "unfilled",
                        number(&old["unfilled"])? - &quantity,
                    );
                    set_number(&mut state, "open", number(&old["open"])? + quantity);
                    set_money(
                        &mut state,
                        "reserved",
                        number(&old["reserved"])? - &amount,
                        p,
                    );
                    set_money(
                        &mut state,
                        "occupied",
                        number(&old["occupied"])? + amount,
                        p,
                    );
                    set_money(
                        &mut state,
                        "maintenance",
                        number(&old["maintenance"])? + maintenance,
                        p,
                    );
                }
                "MARK_MAINTENANCE" | "MARK_UNAVAILABLE" | "MARK_OUTSIDE_MODEL" => {
                    if quanta == 0 || quantity != number(&old["open"])? || !amount.is_zero() {
                        return Err(err("MARGIN_MARK_EXPOSURE"));
                    }
                    if domain_proof
                        && self.covers_open_notional(
                            text(&command["scope"]["instrument"])?,
                            text(&command["marked_unit_notional"])?,
                        )? == (action == "MARK_OUTSIDE_MODEL")
                    {
                        return Err(err("MARGIN_MARK_DOMAIN"));
                    }
                    if action == "MARK_MAINTENANCE" {
                        state
                            .as_object_mut()
                            .expect("reservation")
                            .remove("observation_gap");
                        set_money(&mut state, "maintenance", maintenance, p);
                    } else {
                        if old.get("observation_gap").is_some()
                            || (action == "MARK_UNAVAILABLE"
                                && (!self.observation_capacity_reached()
                                    || maintenance == number(&old["maintenance"])?))
                        {
                            return Err(err("MARGIN_UNAVAILABLE_PRECONDITION"));
                        }
                        state["observation_gap"] = json!({"kind":action,"source_ref":command["source_ref"],"time":command["time"],"source_fingerprint":command["source_fingerprint"]});
                    }
                }
                "RELEASE_RESERVED" => {
                    if old["reserved_released"] == true
                        || quantity != number(&old["unfilled"])?
                        || amount != number(&old["reserved"])?
                        || maintenance != BigDecimal::zero()
                    {
                        return Err(err("MARGIN_RESERVED_RELEASE"));
                    }
                    set_number(
                        &mut state,
                        "cancelled",
                        number(&old["cancelled"])? + quantity,
                    );
                    state["unfilled"] = json!("0");
                    set_money(&mut state, "reserved", BigDecimal::zero(), p);
                    set_money(
                        &mut state,
                        "released",
                        number(&old["released"])? + amount,
                        p,
                    );
                    state["reserved_released"] = json!(true);
                }
                "RELEASE_OCCUPIED" => {
                    let whole = units(&old["open"], precision)?;
                    if quanta == 0
                        || quanta > whole
                        || command["source_order"] == old["order"]
                        || amount != proportional(&number(&old["occupied"])?, quanta, whole, p)?
                        || maintenance
                            != proportional(&number(&old["maintenance"])?, quanta, whole, p)?
                    {
                        return Err(err("MARGIN_OCCUPIED_RELEASE"));
                    }
                    set_number(&mut state, "open", number(&old["open"])? - &quantity);
                    set_number(&mut state, "closed", number(&old["closed"])? + quantity);
                    set_money(
                        &mut state,
                        "occupied",
                        number(&old["occupied"])? - &amount,
                        p,
                    );
                    set_money(
                        &mut state,
                        "released",
                        number(&old["released"])? + amount,
                        p,
                    );
                    set_money(
                        &mut state,
                        "maintenance",
                        number(&old["maintenance"])? - maintenance,
                        p,
                    );
                    if self.entry_profile() {
                        let entry = number(&old["entry_maintenance"])?;
                        let remaining = &entry - proportional(&entry, quanta, whole, p)?;
                        set_money(&mut state, "entry_maintenance", remaining, p);
                        if quanta == whole {
                            state
                                .as_object_mut()
                                .expect("reservation")
                                .remove("observation_gap");
                        }
                    }
                }
                _ => return Err(err("MARGIN_ACTION")),
            }
            state["version"] = json!(
                expected
                    .checked_add(1)
                    .ok_or_else(|| err("MARGIN_VERSION"))?
            );
            state["time"] = command["time"].clone();
        }
        if number(&state["original"])?
            != number(&state["reserved"])?
                + number(&state["occupied"])?
                + number(&state["released"])?
            || number(&state["quantity"])?
                != number(&state["unfilled"])?
                    + number(&state["open"])?
                    + number(&state["closed"])?
                    + number(&state["cancelled"])?
        {
            return Err(err("MARGIN_CONSERVATION"));
        }
        state["status"] = json!(if number(&state["unfilled"])? == BigDecimal::zero()
            && number(&state["open"])? == BigDecimal::zero()
            && number(&state["reserved"])? == BigDecimal::zero()
            && number(&state["occupied"])? == BigDecimal::zero()
        {
            "CLOSED"
        } else if number(&state["released"])? > BigDecimal::zero() {
            "PARTIALLY_RELEASED"
        } else if number(&state["occupied"])? > BigDecimal::zero() {
            "OCCUPIED"
        } else {
            "RESERVED"
        });
        bounded(&state, 8192)?;
        let before_projection = projection(old);
        let after_projection = projection(&state);
        let mut result = json!({"schema_version":1,"instruction":command["id"],"before_hash":command["before_hash"],"source_ref":command["source_ref"],"source_fingerprint":command["source_fingerprint"]});
        result["after"] = state.clone();
        result["projection_before"] = before_projection;
        result["projection_after"] = after_projection;
        result["id"] = json!(format!("MAPL-{}", digest(&result)));
        let mut candidate = self.clone();
        candidate.checkpoint_hash = OnceLock::new();
        candidate.states.insert(key.into(), Arc::new(state));
        let mut record = json!({});
        record["command"] = command;
        record["result"] = result;
        bounded(&record, 32768)?;
        let original = Arc::new(record);
        candidate.append_record(Arc::clone(&original))?;
        let effect = Effect {
            original,
            config: Arc::clone(&self.config),
            capacity: self.capacity,
            before: self.checkpoint_digest(),
            after: candidate.checkpoint_digest(),
        };
        *self = candidate;
        Ok(effect)
    }
    fn check_budget(&self) -> Result<(), Error> {
        let mut budget = self.lifecycle_count as u64;
        for state in self.states.values() {
            let p = u8::try_from(uint(&state["quantity_precision"])?)
                .map_err(|_| err("MARGIN_QUANTITY_PRECISION"))?;
            let remaining = units(&state["unfilled"], p)?
                .checked_mul(2)
                .and_then(|v| v.checked_add(units(&state["open"], p).ok()?))
                .and_then(|v| v.checked_add(u64::from(state["reserved_released"] == false)))
                .ok_or_else(|| err("MARGIN_ADMISSION_CAPACITY"))?;
            budget = budget
                .checked_add(remaining)
                .ok_or_else(|| err("MARGIN_ADMISSION_CAPACITY"))?;
            if budget > self.capacity as u64 {
                return Err(err("MARGIN_ADMISSION_CAPACITY"));
            }
        }
        Ok(())
    }
    fn replay_row(&mut self, row: &Value) -> Result<(), Error> {
        fields(row, &["command", "result"])?;
        let input = replay_command(row);
        if self.instructions.get(id(&input["id"])?).is_some()
            || self.apply(&input)?.record() != row["result"]
        {
            return Err(err("MARGIN_CHECKPOINT_RESULT"));
        }
        Ok(())
    }
    pub fn restore(&mut self, v: &Value, expected: &str) -> Result<(), Error> {
        bounded(v, 33554432)?;
        fields(
            v,
            &["schema_version", "config", "capacity", "states", "records"],
        )?;
        if v["schema_version"] != self.checkpoint_version()
            || v["config"] != *self.config
            || v["capacity"] != self.capacity
            || digest(v) != expected
        {
            return Err(err("MARGIN_CHECKPOINT_CONTEXT"));
        }
        if !self.records.is_empty() || !self.states.is_empty() {
            return if self.checkpoint() == *v {
                Ok(())
            } else {
                Err(err("MARGIN_RESTORE_FRESH_ONLY"))
            };
        }
        let rows = v["records"]
            .as_array()
            .ok_or_else(|| err("MARGIN_CHECKPOINT_RECORDS"))?;
        let mut fresh = Self::new(self.config.as_ref().clone(), self.capacity)?;
        if self.records.is_segmented() {
            for (i, page) in rows.iter().enumerate() {
                let entries = page
                    .as_array()
                    .filter(|a| {
                        (1..=PAGE_ROWS).contains(&a.len())
                            && (i + 1 == rows.len() || a.len() == PAGE_ROWS)
                    })
                    .ok_or_else(|| err("MARGIN_CHECKPOINT_RECORDS"))?;
                for row in entries {
                    fresh.replay_row(row)?;
                }
            }
        } else {
            if rows.len()
                > self
                    .observation_capacity
                    .map_or(self.capacity, |observations| {
                        2 * self.capacity + 2 * observations
                    })
            {
                return Err(err("MARGIN_CHECKPOINT_RECORDS"));
            }
            for row in rows {
                fresh.replay_row(row)?;
            }
        }
        if fresh.checkpoint() != *v || fresh.checkpoint_digest() != expected {
            return Err(err("MARGIN_CHECKPOINT_NONCANONICAL"));
        }
        *self = fresh;
        Ok(())
    }
}
fn set_number(v: &mut Value, k: &str, n: BigDecimal) {
    v[k] = json!(n.normalized().to_plain_string());
}
fn set_money(v: &mut Value, k: &str, n: BigDecimal, p: u8) {
    v[k] = json!(n.with_scale(i64::from(p)).to_plain_string());
}
fn same_entry_pool(state: &Value, command: &Value) -> bool {
    ["mode", "isolation", "position_side"]
        .iter()
        .all(|key| state[*key] == command[*key])
        && OWNER
            .into_iter()
            .chain(["cluster", "revision", "instrument"])
            .all(|key| state["scope"][key] == command["scope"][key])
}
fn projection(state: &Value) -> Value {
    if state.is_null() {
        return Value::Null;
    }
    let mut result = json!({});
    for k in [
        "schema_version",
        "id",
        "scope",
        "order",
        "currency",
        "mode",
        "isolation",
        "position_side",
        "original",
        "reserved",
        "occupied",
        "released",
        "maintenance",
        "version",
    ] {
        result[k] = state[k].clone();
    }
    if let Some(entry) = state.get("entry_maintenance") {
        result["entry_maintenance"] = entry.clone();
    }
    if let Some(gap) = state.get("observation_gap") {
        result["observation_gap"] = gap.clone();
    }
    result
}
fn proportional(total: &BigDecimal, part: u64, whole: u64, p: u8) -> Result<BigDecimal, Error> {
    if whole == 0 {
        return Err(err("MARGIN_RELEASE_QUANTITY"));
    }
    let minor = external(
        total
            .with_scale(i64::from(p))
            .as_bigint_and_exponent()
            .0
            .to_string()
            .parse::<BigInt>(),
    )?;
    let numerator = minor * BigInt::from(part);
    let denominator = BigInt::from(whole);
    let mut q = &numerator / &denominator;
    let twice = (&numerator % &denominator) * 2;
    if twice > denominator || (twice == denominator && &q % 2 != BigInt::zero()) {
        q += 1;
    }
    Ok(BigDecimal::new(q, i64::from(p)))
}
