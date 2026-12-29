use crate::{Components, Prepared, model::*};
use bigdecimal::{BigDecimal, Zero};
use onlyalpha_domain::{base::OnlyDomainModel, execution::OnlyOrderRequest, value::OnlyPrice};
use serde_json::{Value, json};
use std::sync::Arc;

pub(crate) fn checked_admission_request(record: &Value) -> Result<OnlyOrderRequest, Error> {
    bound_decimal_leaves(record)?;
    let request = OnlyOrderRequest::from_record(record)?;
    if request.to_record() != *record {
        return Err(err("EXECUTION_REQUEST_CANONICAL"));
    }
    Ok(request)
}

pub(crate) fn validate_admission_intent(request: &Value, side: &str) -> Result<(), Error> {
    let intent = &request["execution_intent"];
    if !matches!(request["order_type"].as_str(), Some("MARKET" | "LIMIT"))
        || intent["position_side"] != "LONG"
        || intent["position_mode"] != "NETTING"
        || intent["side"] != side
        || intent["position_effect"] != if side == "BUY" { "OPEN" } else { "CLOSE" }
        || !matches!(side, "BUY" | "SELL")
    {
        return Err(err("EXECUTION_UNSUPPORTED_SHAPE"));
    }
    Ok(())
}

pub(crate) fn admission_quantity_precision(
    config: &Value,
    spec: &Value,
    request: &Value,
) -> Result<u8, Error> {
    if (request["order_type"] != "MARKET"
        && !crate::reduction::uses_mark_price(config, request)
        && request["price"]["precision"] != spec["price_precision"])
        || request["quantity"]["precision"] != spec["quantity_precision"]
    {
        return Err(err("EXECUTION_INSTRUMENT_PRECISION"));
    }
    u8::try_from(uint(&spec["quantity_precision"])?)
        .map_err(|_| err("EXECUTION_QUANTITY_PRECISION"))
}

pub(crate) fn validate_fill_price(
    order: &Value,
    price: &BigDecimal,
    quantity: &BigDecimal,
) -> Result<(), Error> {
    if price <= 0 || quantity <= 0 {
        return Err(err("EXECUTION_LIMIT_OR_POSITIVE"));
    }
    if order["order_type"] != "MARKET" {
        let limit = dec(&order["price"]["value"])?;
        if (order["side"] == "BUY" && price > &limit) || (order["side"] == "SELL" && price < &limit)
        {
            return Err(err("EXECUTION_LIMIT_OR_POSITIVE"));
        }
    }
    Ok(())
}

fn external_rejection(broker_record: &Value) -> Value {
    let reason = broker_record["payload"]["reason"]
        .as_str()
        .unwrap_or("explicit external rejection");
    json!({"schema_version":1,"code":"EXTERNAL_REJECTION","message":reason})
}

fn closing_position_for_risk<'a>(
    account_available: &Value,
    cluster_available: &Value,
    cluster: &str,
    reservations: impl Iterator<Item = (&'a str, String)>,
) -> Result<(String, String), Error> {
    let mut account = dec(account_available)?;
    let mut allocation = dec(cluster_available)?;
    // Risk 会扣除同一批预留。按原顺序逐笔返还，保留每笔的精度与边界检查。
    for (owner, remaining) in reservations {
        let remaining = dec(&Value::String(remaining))?;
        account += &remaining;
        if owner == cluster {
            allocation += remaining;
        }
    }
    Ok((account.to_plain_string(), allocation.to_plain_string()))
}

/// 单次只读验证中的准入复算基线；不授予 Store、Ready、运行或提交资格。
/// 调用方仍须逐次证明 checkpoint 来自本次验证的确切原始前缀。
/// 完整 checkpoint 改变时冷恢复；每个输入从独立候选执行，不保留拒绝结果。
#[derive(Default)]
pub struct AdmissionPreview {
    baseline: Option<(Value, Components)>,
    #[cfg(test)]
    restores: usize,
}
impl AdmissionPreview {
    /// 检查本次确切 checkpoint 和输入；返回 Some 仅表示重新推导出的业务拒绝。
    /// None 不证明缺失的原始 ADMIT 事实存在；错误仍按原准入/恢复契约传播。
    pub fn check(
        &mut self,
        configuration: &Value,
        checkpoint: &Value,
        input: &Value,
    ) -> Result<Option<Error>, Error> {
        Components::require_store_profile(configuration)?;
        if self.baseline.as_ref().is_some_and(|(original, baseline)| {
            original != checkpoint || baseline.configuration() != configuration
        }) {
            // 支持的 Store 来源发生变化，即使新输入 scope 无效也不保留旧基线。
            self.baseline = None;
        }
        if input["op"] != "ADMIT" || checkpoint["config"] != *configuration {
            return Err(err("EXECUTION_ADMISSION_PREVIEW_SCOPE"));
        }
        for field in [
            "engine",
            "runtime",
            "account",
            "gateway",
            "generation",
            "runtime_kind",
        ] {
            if input[field] != configuration[field] {
                return Err(err("EXECUTION_ADMISSION_PREVIEW_SCOPE"));
            }
        }
        let cluster = text(&input["cluster"])?;
        if input["revision"] != configuration["profiles"][cluster]["revision"]
            || input["revision"].is_null()
        {
            return Err(err("EXECUTION_ADMISSION_PREVIEW_SCOPE"));
        }
        if self.baseline.is_none() {
            let mut baseline = Components::new(configuration.clone())?;
            baseline.restore(checkpoint, &hash(checkpoint))?;
            self.baseline = Some((checkpoint.clone(), baseline));
            #[cfg(test)]
            {
                self.restores += 1;
            }
        }
        let mut candidate = self
            .baseline
            .as_ref()
            .expect("restored exact checkpoint")
            .1
            .clone_data();
        if candidate.pending.is_some() {
            return Err(err("EXECUTION_PENDING"));
        }
        candidate.validate_planning_input(input)?;
        candidate.invalidate_payloads();
        match candidate.apply_operation(input) {
            Ok(()) => Ok(None),
            Err(error)
                if matches!(
                    error.0.as_str(),
                    "EXECUTION_RISK_DENIED" | "EXECUTION_ACCOUNT_CAPACITY_DENIED"
                ) =>
            {
                Ok(Some(error))
            }
            Err(error) => Err(error),
        }
    }
}

impl Components {
    pub(crate) fn validate_planning_input(&self, input: &Value) -> Result<u64, Error> {
        const FIELDS: &[&str] = &[
            "engine",
            "runtime",
            "account",
            "gateway",
            "generation",
            "runtime_kind",
            "cluster",
            "revision",
            "input_id",
            "time",
            "runtime_sequence",
            "trading_day",
            "day_index",
            "source_ref",
            "op",
            "payload",
        ];
        if let Some(record) = input.get("broker_record") {
            let mut fields = FIELDS.to_vec();
            fields.push("broker_record");
            row(input, &fields)?;
            self.validate_cash_broker_record(input, record)?;
        } else {
            row(input, FIELDS)?;
        }
        if onlyalpha_json::compact_len(input) > 65536 {
            return Err(err("EXECUTION_INPUT_BOUND"));
        }
        for f in [
            "engine",
            "runtime",
            "account",
            "gateway",
            "generation",
            "runtime_kind",
        ] {
            if input[f] != self.config[f] {
                return Err(err("EXECUTION_CONTEXT"));
            }
        }
        let cluster = id(&input["cluster"])?;
        if input["revision"] != self.config["profiles"][cluster]["revision"]
            || input["revision"].is_null()
        {
            return Err(err("EXECUTION_REVISION"));
        }
        let input_id = input_id(input)?;
        id(&input["source_ref"])?;
        let n = uint(&input["runtime_sequence"])?;
        if n == 0
            || n > u64::MAX / 64
            || n <= self.meta["last_runtime_sequence"].as_u64().unwrap_or(0)
        {
            return Err(err("EXECUTION_RUNTIME_SEQUENCE"));
        }
        if self.meta["inputs"].get(input_id).is_some()
            || self.meta["sources"]
                .get(text(&input["source_ref"])?)
                .is_some()
        {
            return Err(err("EXECUTION_INPUT_ALIAS"));
        }
        Ok(n)
    }
    fn validate_cash_broker_record(&self, input: &Value, record: &Value) -> Result<(), Error> {
        if self.config["schema_version"] == 4 {
            return crate::spot::validate_observation(input, record);
        }
        let fact = boundary(onlyalpha_broker::Fact::decode(record))?;
        self.validate_cash_broker_terms(input, record, &fact)
    }
    pub(crate) fn validate_cash_broker_terms(
        &self,
        input: &Value,
        record: &Value,
        fact: &onlyalpha_broker::Fact,
    ) -> Result<(), Error> {
        let p = &input["payload"];
        if self.config["schema_version"] == 3
            || self.config["runtime_kind"] != "BACKTEST"
            || [
                "engine",
                "runtime",
                "account",
                "gateway",
                "generation",
                "runtime_kind",
            ]
            .iter()
            .any(|key| record["scope"][key] != self.config[key])
            || fact.order() != Some(id(&p["order"])?)
            || record["correlation"] != p["order"]
            || record["quality"] != json!([])
            || record["ts_event"] != input["time"]
            || record["ts_init"] != input["time"]
        {
            return Err(err("EXECUTION_CASH_BROKER_RELATION"));
        }
        let body = &record["payload"];
        match (input["op"].as_str(), record["kind"].as_str()) {
            (Some("ACCEPT"), Some("ACCEPTED")) if p["venue_order"] == body["venue"] => Ok(()),
            (Some("TERMINAL"), Some(kind @ ("CANCELLED" | "REJECTED" | "EXPIRED")))
                if p["outcome"] == kind =>
            {
                Ok(())
            }
            (Some("FILL"), Some("TRADE")) => {
                let fill = &body["fill"];
                if p["quantity"] != fill["quantity"]["value"]
                    || p["price"] != fill["price"]["value"]
                    || p.get("price_precision")
                        .is_some_and(|precision| precision != &fill["price"]["precision"])
                    || p["trade"] != fill["trade_id"]["value"]
                    || p["venue_order"] != fill["venue_order_id"]["value"]
                    || p["venue_trade"] != fill["venue_trade_id"]["value"]
                    || fill["ts_init"]["unix_nanos"] != record["ts_init"]
                    || fill["ts_event"]["unix_nanos"] != record["ts_event"]
                    || fill["external_sequence"] != record["source_sequence"]
                {
                    return Err(err("EXECUTION_CASH_BROKER_FILL"));
                }
                Ok(())
            }
            _ => Err(err("EXECUTION_CASH_BROKER_RELATION")),
        }
    }
    pub fn prepare<S: crate::Store>(&self, store: &S, input: &Value) -> Result<Prepared, Error> {
        Self::require_store_profile(&self.config)?;
        self.require_original_evidence(input)?;
        self.prepare_input(store, input)
    }
    pub(crate) fn require_original_evidence(&self, input: &Value) -> Result<(), Error> {
        if input.get("broker_record").is_some()
            || (self.next_open_model.is_some()
                && matches!(input["op"].as_str(), Some("ACCEPT" | "FILL" | "TERMINAL")))
            || (self.config["schema_version"] == 4
                && matches!(
                    input["op"].as_str(),
                    Some("ACCEPT" | "FILL" | "TERMINAL" | "SPOT_VALUATION")
                ))
            || (self.config["schema_version"] == 3
                && matches!(
                    input["op"].as_str(),
                    Some("ACCEPT" | "FILL" | "TERMINAL" | "MARK" | "INDEX" | "FUNDING")
                ))
        {
            return Err(err("EXECUTION_ORIGINAL_EVIDENCE_REQUIRED"));
        }
        if self.next_open_model.is_some() {
            match input["op"].as_str() {
                Some("ADMIT") => Self::require_whole_fill_admission(&input["payload"])?,
                Some("MARK" | "INDEX" | "FUNDING" | "SPOT_VALUATION") => {
                    return Err(err("EXECUTION_OPERATION"));
                }
                _ => {}
            }
        }
        Ok(())
    }
    pub(crate) fn prepare_input<S: crate::Store>(
        &self,
        store: &S,
        input: &Value,
    ) -> Result<Prepared, Error> {
        self.prepare_with_origin(store, input, Value::Null)
    }
    pub(crate) fn prepare_with_origin<S: crate::Store>(
        &self,
        store: &S,
        input: &Value,
        origin: Value,
    ) -> Result<Prepared, Error> {
        self.ready_source(store)?;
        if self.pending.is_some() {
            return Err(err("EXECUTION_PENDING"));
        }
        let n = self.validate_planning_input(input)?;
        let before = self.payload_hashes()?;
        let mut candidate = self.clone_data();
        candidate.invalidate_payloads();
        candidate.apply_operation(input)?;
        if !origin.is_null() {
            let p = &input["payload"];
            let econ = &mut Arc::make_mut(&mut candidate.meta)["perpetual"];
            // 首次事实固定其原件关系，重复投递维护同一个经济身份。
            let row = if input["op"] == "FUNDING" {
                &mut econ["funding"][text(&p["fact"]["fact_id"])?]
            } else {
                &mut econ["broker_facts"][text(&p["broker"]["id"])?]
            };
            if row.get("origin").is_none() {
                row["origin"] = origin;
            }
        }
        Arc::make_mut(&mut candidate.meta)["inputs"][text(&input["input_id"])?] =
            json!(hash(input));
        Arc::make_mut(&mut candidate.meta)["sources"][text(&input["source_ref"])?] =
            json!(hash(input));
        Arc::make_mut(&mut candidate.meta)["last_runtime_sequence"] = json!(n);
        Arc::make_mut(&mut candidate.meta)["transactions"][self
            .sequence
            .checked_add(1)
            .ok_or_else(|| err("EXECUTION_SEQUENCE_OVERFLOW"))?
            .to_string()] = json!(format!("ETX-{}", hash(input)));
        let after = candidate.payloads()?;
        let after_hashes = candidate.payload_hashes()?;
        let projections:Vec<_>=before.iter().zip(after.iter()).enumerate().map(|(i,(b,a))|json!({"schema_version":1,"component":COMPONENTS[i],"before_hash":b,"result_hash":after_hashes[i],"result":a})).collect();
        let tx = format!("ETX-{}", hash(input));
        let sequence = self
            .sequence
            .checked_add(1)
            .ok_or_else(|| err("EXECUTION_SEQUENCE_OVERFLOW"))?;
        let mut body = json!({"schema_version":1,"transaction_id":tx,"config_hash":hash(&self.config),"sequence":sequence,"predecessor":self.sequence,"input":input,"projections":null,"events":[{"schema_version":1,"event_id":format!("{tx}-EVENT-1"),"transaction_id":tx,"sequence":sequence,"input":input}]});
        // Retain the original key position while moving the already constructed
        // Values, rather than serializing and copying every projection again.
        body["projections"] = Value::Array(projections);
        Prepared::new_with_typed_after(body, candidate)
    }
    pub(crate) fn apply_operation(&mut self, input: &Value) -> Result<(), Error> {
        if self.config["schema_version"] == 3 {
            return self.perpetual_operation(input);
        }
        match text(&input["op"])? {
            "ADMIT" => self.admit(input)?,
            "SUBMISSION" => self.submission(input)?,
            "ACCEPT" => self.accept(input)?,
            "CANCEL" => self.cancel(input)?,
            "FILL" => self.fill(input)?,
            "VALUATION" => self.valuation(input)?,
            "SETTLEMENT_MATURITY" => self.settlement_maturity(input)?,
            "TERMINAL" => self.terminal(input)?,
            _ => return Err(err("EXECUTION_OPERATION")),
        };
        Ok(())
    }
    pub(crate) fn command(&self, input: &Value, op: &str, payload: Value, suffix: u64) -> Value {
        json!({"schema_version":1,"engine":input["engine"],"runtime":input["runtime"],"account":input["account"],"gateway":input["gateway"],"generation":input["generation"],"command_id":format!("{}-{suffix}",input["input_id"].as_str().expect("validated")),"cause":super::perpetual::cause(input),"time":input["time"],"op":op,"payload":payload})
    }
    pub(crate) fn ledger_command(
        &self,
        input: &Value,
        op: &str,
        payload: Value,
        suffix: u64,
    ) -> Value {
        let mut c = self.command(input, op, payload, suffix);
        c.as_object_mut().expect("object").remove("gateway");
        c["cluster"] = input["cluster"].clone();
        c["runtime_sequence"] =
            json!(input["runtime_sequence"].as_u64().expect("validated") * 64 + suffix);
        c["trading_day"] = input["trading_day"].clone();
        c["day_index"] = input["day_index"].clone();
        c
    }
    pub(crate) fn risk_command(
        &self,
        input: &Value,
        op: &str,
        payload: Value,
        suffix: u64,
    ) -> Value {
        let mut c = self.ledger_command(input, op, payload, suffix);
        for f in ["trading_day", "day_index"] {
            c.as_object_mut().expect("object").remove(f);
        }
        let cause = c
            .as_object_mut()
            .expect("object")
            .remove("cause")
            .expect("cause");
        c["causal"] = cause;
        c
    }
    pub(crate) fn order_local(&self, input: &Value, op: &str, order: &str) -> Value {
        json!({"schema_version":1,"op":op,"cluster_id":input["cluster"],"order_id":order,"at":input["time"]})
    }
    fn order_creation(input: &Value) -> Value {
        json!({"schema_version":1,"op":"CREATE","cluster_id":input["cluster"],"account_id":input["account"],"request":input["payload"]["request"],"cause":super::perpetual::cause(input),"at":input["time"]})
    }
    fn order_fee(&self, input: &Value, order: &str, contract: &Value) -> Value {
        let mut command = self.order_local(input, "FEE", order);
        command["contract"] = contract.clone();
        command["contract"]["schema_version"] = json!(1);
        command
    }
    pub(crate) fn create_order(&mut self, input: &Value, order: &str) -> Result<(), Error> {
        let created = self.order_apply(&Self::order_creation(input))?;
        if created["order_id"]["value"] != order {
            return Err(err("EXECUTION_ORDER_IDENTITY"));
        }
        Ok(())
    }
    pub(crate) fn bind_order_fee(
        &mut self,
        input: &Value,
        order: &str,
        contract: &Value,
    ) -> Result<(), Error> {
        self.order_apply(&self.order_fee(input, order, contract))?;
        Ok(())
    }
    pub(crate) fn begin_order_submission(
        &mut self,
        input: &Value,
        order: &str,
    ) -> Result<(), Error> {
        self.order_apply(&self.order_local(input, "BEGIN_SUBMIT", order))?;
        Ok(())
    }
    fn external(&self, input: &Value, op: &str, order: &str) -> Value {
        let mut c = self.order_local(input, op, order);
        c["runtime_id"] = input["runtime"].clone();
        c["gateway_id"] = input["gateway"].clone();
        c["generation"] = input["generation"].clone();
        c["account_id"] = input["account"].clone();
        c["event_at"] = input["time"].clone();
        c["event_id"] = input["source_ref"].clone();
        c["sequence"] = input["runtime_sequence"].clone();
        c
    }
    pub(crate) fn apply_native_order_fact(
        &mut self,
        input: &Value,
        order: &str,
        broker: &Value,
    ) -> Result<Value, Error> {
        let command = self.native_order_fact_command(input, order, broker)?;
        self.order_apply(&command)
    }

    pub(crate) fn native_order_fact_command(
        &self,
        input: &Value,
        order: &str,
        broker: &Value,
    ) -> Result<Value, Error> {
        let kind = text(&broker["kind"])?;
        let op = match kind {
            "ACCEPTED" => "ACCEPT",
            "TRADE" => "FILL",
            "REJECTED" | "EXPIRED" | "CANCELLED" | "FILLED" => kind,
            _ => return Err(err("EXECUTION_BROKER_KIND")),
        };
        let payload = &broker["payload"];
        let mut command = self.external(input, op, order);
        command["at"] = broker["ts_init"].clone();
        command["event_at"] = broker["ts_event"].clone();
        command["event_id"] = broker["update_id"].clone();
        // Cumulative terminal observations can arrive before an included fill.
        // The execution owner checks the complete trade prefix before applying
        // closure. Keep the original observation in the execution record and
        // preserve the order's latest external sequence when folding closure.
        command["sequence"] = if matches!(op, "CANCELLED" | "EXPIRED" | "FILLED")
            && payload["filled"].is_string()
            && matches!(self.config["schema_version"].as_u64(), Some(3 | 4))
        {
            Value::Null
        } else {
            broker["source_sequence"].clone()
        };
        match op {
            "ACCEPT" => command["venue_order_id"] = payload["venue"].clone(),
            "REJECTED" => command["rejection"] = external_rejection(broker),
            "FILL" => {
                let fill = &payload["fill"];
                command["event_id"] = fill["external_event_id"].clone();
                command["sequence"] = fill["external_sequence"].clone();
                command["fill"] = fill.clone();
            }
            _ => {}
        }
        Ok(command)
    }
    pub(crate) fn order_apply(&mut self, c: &Value) -> Result<Value, Error> {
        let o = boundary(Arc::make_mut(&mut self.order).apply(c))?;
        if o.result != onlyalpha_order::ApplyResult::Applied {
            return Err(err("EXECUTION_ORDER_NOT_APPLIED"));
        }
        let mut fact = o.fact.ok_or_else(|| err("EXECUTION_ORDER_NOT_APPLIED"))?;
        fact.get_mut("snapshot")
            .filter(|snapshot| snapshot.is_object())
            .map(Value::take)
            .ok_or_else(|| err("EXECUTION_ORDER_NOT_APPLIED"))
    }
    pub(crate) fn account_apply(&mut self, c: &Value) -> Result<(), Error> {
        if boundary(Arc::make_mut(&mut self.account).apply(c))?.status
            != onlyalpha_account::Status::Applied
        {
            return Err(err("EXECUTION_ACCOUNT_NOT_APPLIED"));
        }
        Ok(())
    }
    pub(crate) fn ledger_apply(&mut self, c: &Value) -> Result<(), Error> {
        if boundary(Arc::make_mut(&mut self.ledger).apply(c))?.status
            != onlyalpha_strategy_ledger::Status::Applied
        {
            return Err(err("EXECUTION_LEDGER_NOT_APPLIED"));
        }
        Ok(())
    }
    pub(crate) fn position_apply(&mut self, c: &Value) -> Result<Value, Error> {
        let o = boundary(Arc::make_mut(&mut self.position).apply(c))?;
        if o.status != onlyalpha_position::Status::Applied {
            return Err(err("EXECUTION_POSITION_NOT_APPLIED"));
        }
        Ok(o.fact.unwrap_or(Value::Null))
    }
    pub(crate) fn reserve_position(
        &mut self,
        input: &Value,
        instrument: &str,
    ) -> Result<(), Error> {
        let payload = &input["payload"];
        let quantity = nonnegative(&payload["request"]["quantity"]["value"])?;
        self.position_apply(&self.command(input,"RESERVE",json!({"schema_version":1,"instrument":instrument,"cluster":input["cluster"],"order":payload["order"],"quantity":quantity.to_plain_string()}),2))?;
        Ok(())
    }
    pub(crate) fn stage_position(
        &mut self,
        input: &Value,
        stage: &str,
        suffix: u64,
    ) -> Result<(), Error> {
        self.position_apply(&self.command(input,"STAGE",json!({"schema_version":1,"order":input["payload"]["order"],"cluster":input["cluster"],"stage":stage}),suffix))?;
        Ok(())
    }
    pub(crate) fn release_position(
        &mut self,
        input: &Value,
        broker_confirmed: bool,
    ) -> Result<(), Error> {
        self.position_apply(&self.command(input,"RELEASE",json!({"schema_version":1,"order":input["payload"]["order"],"cluster":input["cluster"],"broker_confirmed":broker_confirmed}),0))?;
        Ok(())
    }
    pub(crate) fn position_trade_command(
        &self,
        input: &Value,
        instrument: &str,
        request: &Value,
        fee: &Value,
        bucket: &str,
        terminal: bool,
    ) -> Result<Value, Error> {
        let payload = &input["payload"];
        let is_market = request["order_type"] == "MARKET";
        let mut trade = json!({"schema_version":if is_market {2} else {1},"instrument":instrument,"cluster":input["cluster"],"order":payload["order"],"trade":payload["trade"],"venue_trade":payload["venue_trade"],"execution":format!("ETX-{}",super::perpetual::cause(input)),"sequence":input["runtime_sequence"],"side":request["side"],"position_side":"LONG","position_mode":"NETTING","price":payload["price"],"quantity":payload["quantity"],"fee":fee["charges"],"bucket":bucket,"terminal_fill":terminal});
        if is_market {
            trade["price_precision"] = payload["price_precision"].clone();
        }
        if self.config["schema_version"] == 3 {
            let broker = input
                .get("broker_record")
                .unwrap_or(&payload["broker"]["record"]);
            let fill = &broker["payload"]["fill"];
            trade["schema_version"] = json!(3);
            if crate::reduction::uses_mark_price(&self.config, request) {
                trade["schema_version"] = json!(5);
                trade["price_precision"] = fill["price"]["precision"].clone();
                trade["mark_fact_id"] = request["metadata"]["mark_fact_id"].clone();
            }
            trade["position_side"] = request["execution_intent"]["position_side"].clone();
            trade["trade"] = fill["trade_id"]["value"].clone();
            trade["venue_trade"] = fill["venue_trade_id"]["value"].clone();
            trade["price"] = fill["price"]["value"].clone();
            trade["quantity"] = fill["quantity"]["value"].clone();
            trade["economic_time"] = broker["ts_event"].clone();
            trade["broker_record_digest"] = json!(hash(broker));
            trade["rebates"] = fee["rebates"].clone();
        }
        let mut command = self.command(input, "TRADE", trade, 0);
        if self.config["schema_version"] == 3 {
            command["payload"]["trade_evidence"] =
                json!(boundary(self.position.trade_input_digest(&command))?);
        }
        Ok(command)
    }
    pub(crate) fn risk_apply(&mut self, c: &Value) -> Result<Option<Value>, Error> {
        let o = boundary(Arc::make_mut(&mut self.risk).apply(c))?;
        if o.status != onlyalpha_risk::Status::Applied {
            return Err(err("EXECUTION_RISK_NOT_APPLIED"));
        }
        Ok(o.decision)
    }
    pub(crate) fn relation(&self, input: &Value) -> Result<Value, Error> {
        let order = id(&input["payload"]["order"])?;
        let r = self.meta["orders"]
            .get(order)
            .ok_or_else(|| err("EXECUTION_ORDER_RELATION"))?;
        if r["cluster"] != input["cluster"] || r["revision"] != input["revision"] {
            return Err(err("EXECUTION_ORDER_OWNER"));
        }
        Ok(r.clone())
    }
    fn validate_whole_fill_contract(
        &self,
        request: &Value,
        fee: &Value,
        contract: &Value,
    ) -> Result<(), Error> {
        row(
            contract,
            &[
                "kind",
                "maximum_fill_count",
                "model_fingerprint",
                "model",
                "fee_estimate_assumptions_fingerprint",
            ],
        )?;
        let model = &contract["model"];
        row(
            model,
            &[
                "kind",
                "runtime_kind",
                "maximum_fill_count",
                "configuration_fingerprint",
                "policy_fingerprint",
            ],
        )?;
        for value in [
            &contract["model_fingerprint"],
            &contract["fee_estimate_assumptions_fingerprint"],
            &model["configuration_fingerprint"],
            &model["policy_fingerprint"],
        ] {
            fp(value)?;
        }
        if self.config["runtime_kind"] != "BACKTEST"
            || request["order_type"] != "MARKET"
            || self
                .next_open_model
                .as_deref()
                .is_some_and(|expected| expected != model)
            || contract["kind"] != "BACKTEST_WHOLE_FILL"
            || contract["maximum_fill_count"] != 1
            || model["kind"] != "GUARANTEED_WHOLE_FILL"
            || model["runtime_kind"] != "BACKTEST"
            || model["maximum_fill_count"] != 1
            || model["configuration_fingerprint"] != hash(&self.config)
            || model["policy_fingerprint"] != request["metadata"]["replay_policy"]
            || contract["model_fingerprint"] != hash(model)
            || contract["fee_estimate_assumptions_fingerprint"]
                != fee["estimate"]["assumptions_fingerprint"]
        {
            return Err(err("EXECUTION_WHOLE_FILL_CONTRACT"));
        }
        Ok(())
    }
    fn validate_fill_quantum_contract(
        &self,
        request: &Value,
        fee: &Value,
        contract: &Value,
    ) -> Result<(), Error> {
        row(
            contract,
            &[
                "kind",
                "model_fingerprint",
                "model",
                "fee_estimate_assumptions_fingerprint",
            ],
        )?;
        let model = &contract["model"];
        row(
            model,
            &[
                "kind",
                "runtime_kind",
                "minimum_fill_quantity",
                "configuration_fingerprint",
                "policy_fingerprint",
            ],
        )?;
        fp(&model["policy_fingerprint"])?;
        fp(&contract["fee_estimate_assumptions_fingerprint"])?;
        if self.config["runtime_kind"] != "BACKTEST"
            || self.config["schema_version"] == 3
            || contract["kind"] != "BACKTEST_FILL_QUANTUM"
            || model["kind"] != "GUARANTEED_FILL_QUANTUM"
            || model["runtime_kind"] != "BACKTEST"
            || model["configuration_fingerprint"] != hash(&self.config)
            || model["policy_fingerprint"] != request["metadata"]["replay_policy"]
            || contract["model_fingerprint"] != hash(model)
            || contract["fee_estimate_assumptions_fingerprint"]
                != fee["estimate"]["assumptions_fingerprint"]
        {
            return Err(err("EXECUTION_FILL_QUANTUM_CONTRACT"));
        }
        Ok(())
    }
    fn economic_source(&mut self, family: &str, proof: &Value) -> Result<(), Error> {
        let source = id(&proof["source_ref"])?;
        if self.meta[family].get(source).is_some() {
            return Err(err("EXECUTION_ECONOMIC_SOURCE_ALIAS"));
        }
        Arc::make_mut(&mut self.meta)[family][source] = json!(hash(proof));
        Ok(())
    }
    /// Reuse the exact canonical admission against an original retained
    /// checkpoint, without a Store, transaction, Event or grant escaping. This
    /// verifies the no-ADMIT branch: Some is a proved business rejection;
    /// None means admissible input still requires its missing retained fact.
    pub fn admission_rejection(
        configuration: &Value,
        checkpoint: &Value,
        input: &Value,
    ) -> Result<Option<Error>, Error> {
        AdmissionPreview::default().check(configuration, checkpoint, input)
    }
    fn require_whole_fill_admission(payload: &Value) -> Result<(), Error> {
        let contract = &payload["settlement_fill_contract"];
        if payload["schema_version"] != 2
            || contract["kind"] != "BACKTEST_WHOLE_FILL"
            || contract["model"]["kind"] != "GUARANTEED_WHOLE_FILL"
            || contract["maximum_fill_count"] != 1
            || contract["model"]["maximum_fill_count"] != 1
        {
            return Err(err("EXECUTION_WHOLE_FILL_CONTRACT"));
        }
        Ok(())
    }
    pub(crate) fn admit(&mut self, input: &Value) -> Result<(), Error> {
        let p = &input["payload"];
        let contracted_fill = match p["schema_version"].as_u64() {
            Some(1) => false,
            Some(2) => true,
            _ => return Err(err("EXECUTION_ADMISSION_SCHEMA")),
        };
        let mut fields = vec![
            "request",
            "fee_contract",
            "fee_budget",
            "market",
            "order",
            "collateral",
        ];
        if contracted_fill {
            fields.push("settlement_fill_contract");
        }
        let mut shape = p.clone();
        shape["schema_version"] = json!(1);
        row(&shape, &fields)?;
        bound_decimal_leaves(&p["fee_contract"])?;
        let r = &p["request"];
        let request = checked_admission_request(r)?;
        let side = text(&r["side"])?;
        let perpetual = self.config["schema_version"] == 3;
        let intent = &r["execution_intent"];
        let opening = intent["position_effect"] == "OPEN";
        if opening {
            boundary(self.position.admit_new_risk())?;
        }
        if !perpetual {
            validate_admission_intent(r, side)?;
        }
        let is_market = r["order_type"] == "MARKET";
        let cluster = text(&input["cluster"])?;
        let inst = request.instrument_id().to_string();
        let mut market_fields = vec![
            "verdict",
            "source_ref",
            "request_digest",
            "notional",
            "rounding",
        ];
        if is_market {
            market_fields.push("reference_price");
        }
        row(&p["market"], &market_fields)?;
        let reference = if is_market {
            let reference = &p["market"]["reference_price"];
            bound_decimal_leaves(reference)?;
            if OnlyPrice::from_record(reference)?.to_record() != *reference {
                return Err(err("EXECUTION_REFERENCE_CANONICAL"));
            }
            reference
        } else {
            &r["price"]
        };
        let price = nonnegative(&reference["value"])?;
        let quantity = nonnegative(&r["quantity"]["value"])?;
        if price.is_zero() || quantity.is_zero() {
            return Err(err("EXECUTION_POSITIVE"));
        }
        let notional = &price * &quantity * self.contract_multiplier()?;
        let amount = settled_money(
            &p["market"],
            "notional",
            &notional,
            &self.config["currency"],
            self.precision,
        )?;
        let fee = nonnegative(&p["fee_budget"])?;
        money(&fee, self.precision)?;
        let order = id(&p["order"])?;
        let contract = p["fee_contract"]
            .as_object()
            .filter(|c| {
                c.len() == 3
                    && ["binding", "estimate", "funding"]
                        .iter()
                        .all(|k| c.contains_key(*k))
            })
            .ok_or_else(|| err("EXECUTION_FEE_CONTRACT_FIELDS"))?;
        let binding = &contract["binding"];
        let funding = &contract["funding"];
        for currency in [
            &binding["charge_currency"],
            &contract["estimate"]["reservation_charge"]["currency"],
            &funding["principal_reservation"]["currency"],
            &funding["fee_reservation"]["currency"],
            &funding["total_reservation"]["currency"],
        ] {
            if *currency != self.config["currency"] {
                return Err(err("EXECUTION_FEE_CURRENCY"));
            }
        }
        let cash_requirement = nonnegative(&funding["principal_reservation"]["amount"])?;
        if (opening && !perpetual && cash_requirement < dec(&json!(amount))?)
            || fee < nonnegative(&funding["fee_reservation"]["amount"])?
            || fee < nonnegative(&contract["estimate"]["reservation_charge"]["amount"])?
        {
            return Err(err("EXECUTION_FUNDING_ENVELOPE"));
        }
        let spec = self.config["instruments"]
            .as_array()
            .expect("validated config")
            .iter()
            .find(|i| i["id"] == inst)
            .ok_or_else(|| err("EXECUTION_INSTRUMENT"))?;
        let quantity_precision = admission_quantity_precision(&self.config, spec, r)?;
        id(&p["market"]["source_ref"])?;
        if p["market"]["verdict"] != "ACCEPT" || p["market"]["request_digest"] != hash(r) {
            return Err(err("EXECUTION_MARKET_ADMISSION"));
        }
        let mut settlement_owner = self.settlement_owner()?;
        self.admit_settlement_order(&mut settlement_owner, input, &inst, quantity_precision)?;
        let market_source = id(&p["market"]["source_ref"])?;
        if self.meta["markets"].get(market_source).is_some() {
            return Err(err("EXECUTION_ECONOMIC_SOURCE_ALIAS"));
        }
        // Only the first activation needs a prospective Ledger owner; an active
        // Ledger is read directly. No Account/Position/Order/history fork.
        let mut activated = None;
        if boundary(self.ledger.snapshot(cluster))?["status"] == "CREATED" {
            let mut ledger = self.ledger.as_ref().clone();
            if boundary(ledger.apply(&self.ledger_command(
                input,
                "ACTIVATE",
                json!({"schema_version":1}),
                0,
            )))?
            .status
                != onlyalpha_strategy_ledger::Status::Applied
            {
                return Err(err("EXECUTION_LEDGER_NOT_APPLIED"));
            }
            activated = Some(ledger);
        }
        let risk_cash = if perpetual && opening {
            nonnegative(&p["collateral"]["instruction"]["amount"])?
        } else {
            cash_requirement.clone()
        };
        let mut req = json!({"schema_version":1,"request_id":r["request_id"]["value"],"instrument":inst,"side":side,"effect":intent["position_effect"],"position_side":intent["position_side"],"position_mode":intent["position_mode"],"order_type":r["order_type"],"quantity":quantity.to_plain_string(),"price":if is_market{Value::Null}else{json!(price.to_plain_string())},"notional":amount,"fee":money(&fee,self.precision)?,"cash_requirement":if opening{money(&risk_cash,self.precision)?}else{money(&BigDecimal::zero(),self.precision)?}});
        for f in ["quantity", "price", "notional", "fee", "cash_requirement"] {
            if !req[f].is_null() {
                req[f] = json!(dec(&req[f])?.normalized().to_plain_string());
            }
        }
        let n = input["runtime_sequence"].as_u64().expect("validated") * 64;
        let envelope = |family: &str, data: Value| json!({"schema_version":1,"family":family,"engine":input["engine"],"runtime":input["runtime"],"account":input["account"],"generation":input["generation"],"cluster":cluster,"instrument":inst,"revision":input["revision"],"source_ref":format!("{}-{family}",input["input_id"].as_str().expect("validated")),"version":n,"as_of_sequence":n,"source_digest":hash(&data),"data":data});
        // These owners contain only this composition's holds. Gross cash is BEFORE those same-owner holds.
        let account = self.account.snapshot();
        let ledger = boundary(
            activated
                .as_ref()
                .unwrap_or(self.ledger.as_ref())
                .snapshot(cluster),
        )?;
        let (aq, cq) = if opening {
            ("0".to_owned(), "0".to_owned())
        } else {
            let a = match self.position.account(&inst) {
                Ok(position) => position,
                Err(error) if perpetual && error.0 == "POSITION_NOT_FOUND" => {
                    return Err(err("EXECUTION_RISK_DENIED"));
                }
                Err(error) => return Err(Error(error.0)),
            };
            if perpetual
                && (dec(&a["quantity"])?.is_zero()
                    || a["position_side"].as_str().unwrap_or("LONG")
                        != text(&intent["position_side"])?)
            {
                return Err(err("EXECUTION_RISK_DENIED"));
            }
            let c = boundary(self.position.cluster(cluster, &inst))?;
            closing_position_for_risk(
                &a["available"],
                &c["available"],
                cluster,
                boundary(self.position.reservation_remainders(&inst))?,
            )?
        };
        let capacity = |family: &str, snapshot: &Value| -> Result<Value, Error> {
            let cash = &snapshot[if perpetual { "equity" } else { "cash" }];
            // 负权益是原账本事实，但不能作为非负资金容量出具。Risk 对无容量
            // 证明的 OPEN 拒绝，CLOSE 仍逐笔检查持仓、分配、市场和显式限制。
            if perpetual && dec(cash)? < BigDecimal::zero() {
                return Ok(Value::Null);
            }
            Ok(envelope(
                family,
                json!({"schema_version":1,"status":snapshot["status"],"cash":cash}),
            ))
        };
        let views = json!({"schema_version":1,"account":capacity("ACCOUNT", &account)?,"ledger":capacity("LEDGER", &ledger)?,"position":envelope("POSITION",json!({"schema_version":1,"account_available":aq,"allocation_available":cq,"position_side":intent["position_side"],"position_mode":intent["position_mode"]})),"market":envelope("MARKET",json!({"schema_version":1,"request_digest":hash(&req),"verdict":"ACCEPT","code":"OK"}))});
        let mut risk = self.risk.as_ref().clone();
        let evaluated = boundary(risk.apply(&self.risk_command(
            input,
            "EVALUATE",
            json!({"schema_version":1,"request":req,"views":views}),
            1,
        )))?;
        if evaluated.status != onlyalpha_risk::Status::Applied {
            return Err(err("EXECUTION_RISK_NOT_APPLIED"));
        }
        let decision = evaluated
            .decision
            .ok_or_else(|| err("EXECUTION_RISK_DECISION"))?;
        if decision["outcome"] != "ACCEPT" {
            return Err(err("EXECUTION_RISK_DENIED"));
        }
        let reserve_amount = &cash_requirement + &fee;
        // Account's withdrawable balance includes margin already occupied by filled orders.
        if perpetual && opening && &reserve_amount + &risk_cash > dec(&account["withdrawable"])? {
            return Err(err("EXECUTION_RISK_DENIED"));
        }
        let reserve = json!({"schema_version":1,"reservation":order,"order":order,"amount":money(&reserve_amount,self.precision)?});
        if opening
            && let Err(error) = self.account.check_new_reservation_capacity(&self.command(
                input,
                "RESERVE",
                reserve.clone(),
                2,
            ))
        {
            if self.next_open_model.is_some() || error.0 != "ACCOUNT_JOURNAL_BOUND" {
                return Err(Error(error.0));
            }
            // Preserve the old failure order: a malformed proposed Order/fee
            // contract is an error even when Account has no admission capacity.
            let mut order_owner = self.order.as_ref().clone();
            let created = boundary(order_owner.apply(&Self::order_creation(input)))?;
            if created.result != onlyalpha_order::ApplyResult::Applied
                || created.snapshot.as_ref().map(|s| s.order_id().value()) != Some(order)
            {
                return Err(err("EXECUTION_ORDER_IDENTITY"));
            }
            let fee = self.order_fee(input, order, &p["fee_contract"]);
            if boundary(order_owner.apply(&fee))?.result != onlyalpha_order::ApplyResult::Applied {
                return Err(err("EXECUTION_ORDER_NOT_APPLIED"));
            }
            return Err(err("EXECUTION_ACCOUNT_CAPACITY_DENIED"));
        }
        // Both ordinary rejections are settled before any owning mutation.
        self.install_settlement(settlement_owner);
        self.economic_source("markets", &p["market"])?;
        if let Some(ledger) = activated {
            self.ledger = Arc::new(ledger);
        }
        self.risk = Arc::new(risk);
        self.create_order(input, order)?;
        self.bind_order_fee(input, order, &p["fee_contract"])?;

        if opening {
            // Only this actual new-risk RESERVE can produce the distinct
            // Execution rejection. Source/restore/codec errors retain their codes.
            // A capacity error after the exact preflight is unexpected and
            // poisons unpublished work; it is never a normal rollback result.
            self.account_apply(&self.command(input, "RESERVE", reserve.clone(), 2))?;
            self.ledger_apply(&self.ledger_command(input, "RESERVE", reserve, 2))?;
        } else {
            self.reserve_position(input, &inst)?;
        }
        self.risk_apply(&self.risk_command(
            input,
            "RESERVE",
            json!({"schema_version":1,"request_id":r["request_id"]["value"],"order":order}),
            2,
        ))?;
        self.begin_order_submission(input, order)?;
        if opening {
            let stage = json!({"schema_version":1,"reservation":order,"stage":"SENT_TO_BROKER"});
            self.account_apply(&self.command(input, "STAGE", stage.clone(), 3))?;
            self.ledger_apply(&self.ledger_command(input, "STAGE", stage, 3))?;
        } else {
            self.stage_position(input, "SENT_TO_BROKER", 3)?;
        }
        self.risk_apply(&self.risk_command(
            input,
            "STAGE",
            json!({"schema_version":1,"order":order,"stage":"SENT"}),
            3,
        ))?;
        let mut relation = json!({"cluster":cluster,"revision":input["revision"],"instrument":inst,"side":side,"request":r,"fee_contract":p["fee_contract"]});
        if contracted_fill {
            relation["settlement_fill_contract"] = p["settlement_fill_contract"].clone();
        }
        Arc::make_mut(&mut self.meta)["orders"][order] = relation;
        self.admit_collateral(input)?;
        Ok(())
    }
    pub(crate) fn apply_order_submission(&mut self, input: &Value) -> Result<(), Error> {
        let p = &input["payload"];
        row(p, &["order", "outcome"])?;
        let order = text(&p["order"])?;
        let mut c = self.order_local(input, "SUBMIT_RESULT", order);
        c["outcome"] = json!(match text(&p["outcome"])? {
            "DISPATCHED" => "KNOWN_RESULT",
            "UNKNOWN" => "UNKNOWN",
            _ => return Err(err("EXECUTION_SUBMISSION_OUTCOME")),
        });
        self.order_apply(&c)?;
        Ok(())
    }
    pub(crate) fn submission(&mut self, input: &Value) -> Result<(), Error> {
        let p = &input["payload"];
        row(p, &["order", "outcome"])?;
        let r = self.relation(input)?;
        let order = text(&p["order"])?;
        self.apply_order_submission(input)?;
        if p["outcome"] == "DISPATCHED" {
            return Ok(());
        }
        let stage = "SUBMIT_UNKNOWN";
        if r["request"]["execution_intent"]["position_effect"] == "OPEN" {
            let payload = json!({"schema_version":1,"reservation":order,"stage":stage});
            self.account_apply(&self.command(input, "STAGE", payload.clone(), 0))?;
            self.ledger_apply(&self.ledger_command(input, "STAGE", payload, 0))?;
        } else {
            let _ = boundary(self.position.reservation(order))?;
        }
        self.risk_apply(&self.risk_command(
            input,
            "STAGE",
            json!({"schema_version":1,"order":order,"stage":"UNKNOWN"}),
            0,
        ))?;
        Ok(())
    }
    pub(crate) fn apply_spot_order_accept(
        &mut self,
        input: &Value,
        order: &str,
    ) -> Result<(), Error> {
        let payload = &input["payload"];
        row(payload, &["order", "venue_order"])?;
        let venue_order = id(&payload["venue_order"])?;
        if let Some(record) = input.get("broker_record") {
            self.apply_native_order_fact(input, order, record)?;
        } else {
            let mut command = self.external(input, "ACCEPT", order);
            command["venue_order_id"] = json!(venue_order);
            self.order_apply(&command)?;
        }
        Ok(())
    }
    pub(crate) fn accept(&mut self, input: &Value) -> Result<(), Error> {
        let p = &input["payload"];
        row(p, &["order", "venue_order"])?;
        let relation = self.relation(input)?;
        Self::require_fill_model_source(&relation["settlement_fill_contract"], input)?;
        let order = id(&p["order"])?;
        self.apply_spot_order_accept(input, order)?;
        if relation["request"]["execution_intent"]["position_effect"] == "OPEN" {
            let payload =
                json!({"schema_version":1,"reservation":order,"stage":"BROKER_ACKNOWLEDGED"});
            self.account_apply(&self.command(input, "STAGE", payload.clone(), 0))?;
            self.ledger_apply(&self.ledger_command(input, "STAGE", payload, 0))?;
        } else {
            self.stage_position(input, "BROKER_ACKNOWLEDGED", 0)?;
        }
        self.risk_apply(&self.risk_command(
            input,
            "STAGE",
            json!({"schema_version":1,"order":order,"stage":"ACKNOWLEDGED"}),
            0,
        ))?;
        Ok(())
    }
    pub(crate) fn apply_order_cancel(&mut self, input: &Value) -> Result<(), Error> {
        let p = &input["payload"];
        row(p, &["order", "request_id", "reason"])?;
        let order = id(&p["order"])?;
        id(&p["request_id"])?;
        text(&p["reason"])?;
        let mut c = self.order_local(input, "CANCEL", order);
        c["request"] = json!({"schema_version":1,"request_id":{"schema_version":1,"value":p["request_id"]},"order_id":{"schema_version":1,"value":order},"reason":p["reason"],"metadata":{}});
        self.order_apply(&c)?;
        Ok(())
    }
    pub(crate) fn cancel(&mut self, input: &Value) -> Result<(), Error> {
        let p = &input["payload"];
        row(p, &["order", "request_id", "reason"])?;
        let relation = self.relation(input)?;
        let order = id(&p["order"])?;
        self.apply_order_cancel(input)?;
        if relation["request"]["execution_intent"]["position_effect"] == "OPEN" {
            let payload =
                json!({"schema_version":1,"reservation":order,"stage":"CANCEL_REQUESTED"});
            self.account_apply(&self.command(input, "STAGE", payload.clone(), 0))?;
            self.ledger_apply(&self.ledger_command(input, "STAGE", payload, 0))?;
        } else {
            self.release_position(input, false)?;
        }
        self.risk_apply(&self.risk_command(
            input,
            "STAGE",
            json!({"schema_version":1,"order":order,"stage":"CANCEL_PENDING"}),
            0,
        ))?;
        Ok(())
    }
    pub(crate) fn apply_spot_order_fill(
        &mut self,
        input: &Value,
        order: &str,
    ) -> Result<Value, Error> {
        let p = &input["payload"];
        let before = boundary(self.order.get(text(&input["cluster"])?, order))?.to_record();
        let precision = if before["order_type"] == "MARKET" {
            &p["price_precision"]
        } else {
            &before["price"]["precision"]
        };
        if let Some(record) = input.get("broker_record") {
            let fill = &record["payload"]["fill"];
            if precision != &fill["price"]["precision"]
                || before["quantity"]["precision"] != fill["quantity"]["precision"]
            {
                return Err(err("EXECUTION_CASH_BROKER_FILL"));
            }
            return self.apply_native_order_fact(input, order, record);
        }
        let mut command = self.external(input, "FILL", order);
        command["fill"] = json!({"schema_version":1,"trade_id":{"schema_version":1,"value":p["trade"]},"order_id":{"schema_version":1,"value":order},"price":{"schema_version":1,"value":p["price"],"precision":precision},"quantity":{"schema_version":1,"value":p["quantity"],"precision":before["quantity"]["precision"]},"ts_event":{"schema_version":1,"unix_nanos":input["time"]},"ts_init":{"schema_version":1,"unix_nanos":input["time"]},"venue_trade_id":{"schema_version":1,"value":p["venue_trade"]},"venue_order_id":{"schema_version":1,"value":p["venue_order"]},"liquidity_side":"UNKNOWN","external_sequence":input["runtime_sequence"],"external_event_id":input["source_ref"],"metadata":{},"reference_price":null});
        self.order_apply(&command)
    }
    pub(crate) fn fill(&mut self, input: &Value) -> Result<(), Error> {
        let p = &input["payload"];
        let relation = self.relation(input)?;
        let is_market = relation["request"]["order_type"] == "MARKET";
        let mut fields = vec![
            "order",
            "trade",
            "venue_trade",
            "venue_order",
            "quantity",
            "price",
            "fees",
            "settlement",
            "valuation",
            "collateral",
        ];
        if is_market {
            fields.push("price_precision");
        }
        row(p, &fields)?;
        let order = id(&p["order"])?;
        if let Some(contract) = relation.get("settlement_fill_contract") {
            let admitted = match &self.cash_owners {
                Some(owners) => boundary(owners.settlement.pending_whole_fill(order))?,
                None => &self.meta["settlement_authority"]["orders"][order]["fill_contract"],
            };
            if admitted != contract {
                return Err(err("EXECUTION_SETTLEMENT_FILL_CONTRACT"));
            }
            if contract["kind"] == "BACKTEST_FILL_QUANTUM" {
                self.validate_fill_quantum_contract(
                    &relation["request"],
                    &relation["fee_contract"],
                    contract,
                )?;
                Self::require_fill_model_source(contract, input)?;
            } else {
                self.validate_whole_fill_contract(
                    &relation["request"],
                    &relation["fee_contract"],
                    contract,
                )?;
                if nonnegative(&p["quantity"])?
                    != nonnegative(&relation["request"]["quantity"]["value"])?
                    || self.cash_owners.is_none()
                        && self.meta["settlement_authority"]["instructions"]
                            .as_object()
                            .ok_or_else(|| err("EXECUTION_SETTLEMENT_STATE"))?
                            .values()
                            .any(|v| v["instruction"]["input"]["order"] == order)
                {
                    return Err(err("EXECUTION_WHOLE_FILL_QUANTITY_OR_COUNT"));
                }
            }
        }
        let cluster = text(&input["cluster"])?;
        let inst = text(&relation["instrument"])?;
        for f in ["trade", "venue_trade", "venue_order"] {
            id(&p[f])?;
        }
        let fee = &p["fees"];
        let perpetual = self.config["schema_version"] == 3;
        let mut fee_fields = vec![
            "instruction",
            "source_ref",
            "policy",
            "order",
            "trade",
            "currency",
            "scope",
            "family",
            "version",
            "as_of_sequence",
            "source_digest",
        ];
        if perpetual {
            fee_fields.push("assessment_fingerprint");
            if fee["assessment_fingerprint"] != onlyalpha_fee::digest(&input["fee_assessment"]) {
                return Err(err("EXECUTION_FEE_ASSESSMENT_SOURCE"));
            }
        } else {
            fee_fields.extend(["charge_target", "rebate_target"]);
        }
        row(fee, &fee_fields)?;
        let settlement = &p["settlement"];
        row(
            settlement,
            &[
                "instruction",
                "source_ref",
                "order",
                "trade",
                "currency",
                "model",
                "calendar",
                "policy",
                "gross_notional",
                "rounding",
                "scope",
                "family",
                "version",
                "as_of_sequence",
                "source_digest",
            ],
        )?;
        let valuation = &p["valuation"];
        row(
            valuation,
            &[
                "source_ref",
                "currency",
                "mark",
                "scope",
                "family",
                "version",
                "as_of_sequence",
                "source_digest",
            ],
        )?;
        let expected_scope = json!({"schema_version":1,"engine":input["engine"],"runtime":input["runtime"],"account":input["account"],"gateway":input["gateway"],"generation":input["generation"],"runtime_kind":input["runtime_kind"],"cluster":input["cluster"],"revision":input["revision"],"instrument":inst,"request":relation["request"]["request_id"]["value"]});
        for (proof, family) in [
            (fee, "ORDER_FEE_ACCRUAL"),
            (settlement, "SETTLEMENT"),
            (valuation, "VALUATION"),
        ] {
            if proof["scope"] != expected_scope
                || proof["family"] != family
                || proof["currency"] != self.config["currency"]
                || proof["as_of_sequence"] != input["runtime_sequence"]
                || uint(&proof["version"])? == 0
            {
                return Err(err("EXECUTION_SOURCE_SCOPE_OR_WATERMARK"));
            }
            id(&proof["source_ref"])?;
            let mut data = proof.clone();
            let expected = data
                .as_object_mut()
                .expect("row")
                .remove("source_digest")
                .expect("row");
            if expected != hash(&data) {
                return Err(err("EXECUTION_SOURCE_DIGEST"));
            }
        }
        if fee["policy"] != relation["fee_contract"]["binding"]["fingerprint"] {
            return Err(err("EXECUTION_FEE_BINDING_CONFLICT"));
        }
        self.economic_source("valuations", valuation)?;
        let mark = nonnegative(&valuation["mark"])?;
        if mark.is_zero() {
            return Err(err("EXECUTION_MARK_REQUIRED"));
        }
        for proof in [fee, settlement] {
            for f in ["instruction", "source_ref"] {
                id(&proof[f])?;
            }
            if proof["order"] != p["order"]
                || proof["trade"] != p["trade"]
                || proof["currency"] != self.config["currency"]
            {
                return Err(err("EXECUTION_ECONOMIC_PROOF_SCOPE"));
            }
        }
        if settlement["model"]
            != if perpetual {
                if relation["request"]["execution_intent"]["position_effect"] == "OPEN" {
                    "LINEAR_PERPETUAL_OPEN"
                } else {
                    "LINEAR_PERPETUAL_CLOSE"
                }
            } else {
                "CASH_SETTLEMENT"
            }
        {
            return Err(err("EXECUTION_SETTLEMENT_UNAVAILABLE"));
        }
        let schedule = if perpetual {
            json!({"asset_booked":input["trading_day"],"cash_booked":input["trading_day"],"cash_trade_available":input["trading_day"],"asset_trade_available":input["trading_day"],"cash_withdrawable":input["trading_day"]})
        } else {
            boundary(onlyalpha_settlement::resolve_schedule(
                &settlement["calendar"],
                &settlement["policy"],
                text(&input["trading_day"])?,
            ))?
        };
        // These existing cash consumers book immediately. Other shapes need explicit owning support.
        if ["asset_booked", "cash_booked", "cash_trade_available"]
            .iter()
            .any(|k| schedule[k] != input["trading_day"])
        {
            return Err(err("EXECUTION_SETTLEMENT_ECONOMIC_SHAPE_UNSUPPORTED"));
        }
        let initial_bucket = if relation["side"] == "BUY"
            && schedule["asset_trade_available"] != input["trading_day"]
        {
            "UNSETTLED"
        } else {
            "SETTLED"
        };
        let cash_withdrawable = schedule["cash_withdrawable"] == input["trading_day"];
        fp(&fee["policy"])?;
        let mut fee_owner = if let Some(owners) = &self.cash_owners {
            owners.fee.as_ref().clone()
        } else {
            let mut manager = crate::components::fee_owner(&self.config)?;
            boundary(manager.restore(
                &self.meta["fee_authority"],
                &onlyalpha_fee::digest(&self.meta["fee_authority"]),
            ))?;
            manager
        };
        let application = if perpetual {
            let a = crate::perpetual_fees::decode_assessment(&input["fee_assessment"])?;
            boundary(fee_owner.apply(&a))?
        } else {
            boundary(fee_owner.apply_admitted_target(fee))?
        }
        .record();
        if application["id"] != fee["instruction"] {
            return Err(err("EXECUTION_FEE_APPLICATION"));
        }
        let charges = money(&nonnegative(&application["charges"])?, self.precision)?;
        let rebates = money(&nonnegative(&application["rebates"])?, self.precision)?;
        if let Some(owners) = &mut self.cash_owners {
            owners.fee = Arc::new(fee_owner);
        } else {
            Arc::make_mut(&mut self.meta)["fee_authority"] = fee_owner.checkpoint();
        }
        let price = nonnegative(&p["price"])?;
        let qty = nonnegative(&p["quantity"])?;
        let opening = relation["request"]["execution_intent"]["position_effect"] == "OPEN";
        validate_fill_price(&relation["request"], &price, &qty)?;
        let multiplier = self.contract_multiplier()?;
        let notional = &price * &qty * &multiplier;
        let notional_s = settled_money(
            settlement,
            "gross_notional",
            &notional,
            &self.config["currency"],
            self.precision,
        )?;
        let after_order = if perpetual {
            self.apply_native_order_fact(input, order, &input["broker_record"])?
        } else {
            self.apply_spot_order_fill(input, order)?
        };
        let terminal = after_order["status"] == "FILLED";
        let before_alloc = match self.position.cluster(cluster, inst) {
            Ok(v) => Some(v),
            Err(e) if e.0 == "POSITION_ALLOCATION_NOT_FOUND" => None,
            Err(e) => return Err(Error(e.to_string())),
        };
        let before_account = self.account.snapshot();
        let position_command = self.position_trade_command(
            input,
            inst,
            &relation["request"],
            &json!({"charges":charges,"rebates":rebates}),
            initial_bucket,
            terminal,
        )?;
        let fact = self.position_apply(&position_command)?;
        let original_trade = if perpetual {
            Some(boundary(self.position.trade_evidence(text(&p["trade"])?))?)
        } else {
            None
        };
        let allocation = boundary(self.position.cluster(cluster, inst))?;
        let pos = boundary(self.position.account(inst))?;
        let rd = exact(&fact["realized_pnl"])?;
        if self.meta["marks"][cluster].is_null() {
            Arc::make_mut(&mut self.meta)["marks"][cluster] = json!({});
        }
        Arc::make_mut(&mut self.meta)["marks"][cluster][inst] =
            json!(mark.normalized().to_plain_string());
        let position_state = self.position.current_exposure();
        let mut new_market = BigDecimal::zero();
        let mut total_cost = BigDecimal::zero();
        for book in position_state["allocations"]
            .as_array()
            .ok_or_else(|| err("EXECUTION_POSITION_VIEW"))?
        {
            let instrument = text(&book["instrument"])?;
            let snapshot = &book["snapshot"];
            let owner = text(&book["cluster"])?;
            let mark = exact(&self.meta["marks"][owner][instrument])?;
            let mut gross = exact(&snapshot["quantity"])? * mark * &multiplier;
            let mut cost = exact(&snapshot["cost"])? * &multiplier;
            if snapshot["position_side"] == "SHORT" {
                gross = -gross;
                cost = -cost;
            }
            new_market += if perpetual {
                gross
            } else {
                gross.with_scale_round(
                    i64::from(self.precision),
                    bigdecimal::RoundingMode::HalfEven,
                )
            };
            total_cost += cost;
        }
        let old_market = dec(&before_account["market_value"])?;
        let unrealized = &new_market - total_cost;
        let account_market_delta = if perpetual {
            unrealized.with_scale_round(
                i64::from(self.precision),
                bigdecimal::RoundingMode::HalfEven,
            )
        } else {
            new_market
        } - old_market;
        let ledger_before = allocation_before(before_alloc.as_ref(), self.precision)?;
        let ledger_after = allocation_witness(&allocation, self.precision)?;
        let ledger_trade = self.ledger_command(input,"TRADE",json!({"schema_version":1,"trade":p["trade"],"execution":format!("ETX-{}",super::perpetual::cause(input)),"venue_trade":p["venue_trade"],"order":order,"fee_instruction":fee["instruction"],"source_sequence":input["runtime_sequence"],"side":relation["side"],"instrument":inst,"notional":notional_s,"charges":charges,"rebates":rebates,"reservation":if opening{json!(order)}else{Value::Null},"terminal_fill":terminal,"before":ledger_before,"after":ledger_after,"allocation_evidence":hash(&allocation),"mark":valuation["mark"],"multiplier":multiplier.normalized().to_plain_string()}),0);
        if let Some(original) = &original_trade {
            if boundary(
                Arc::make_mut(&mut self.ledger).apply_position_trade(&ledger_trade, original),
            )?
            .status
                != onlyalpha_strategy_ledger::Status::Applied
            {
                return Err(err("EXECUTION_LEDGER_NOT_APPLIED"));
            }
        } else {
            self.ledger_apply(&ledger_trade)?;
        }
        let mut rounding_adjustment = BigDecimal::zero();
        for cluster in self.config["profiles"]
            .as_object()
            .expect("profiles")
            .keys()
        {
            rounding_adjustment +=
                exact(&boundary(self.ledger.snapshot(cluster))?["realized_rounding_adjustment"])?;
        }
        let account_trade = self.command(input,"TRADE",json!({"schema_version":1,"trade":p["trade"],"execution":format!("ETX-{}",super::perpetual::cause(input)),"venue_trade":p["venue_trade"],"order":order,"sequence":input["runtime_sequence"],"side":relation["side"],"notional":notional_s,"fee_instruction":fee["instruction"],"charges":charges,"rebates":rebates,"realized_pnl_delta":exact_record(&rd,self.precision),"position_evidence":hash(&pos),"market_value_delta":money(&account_market_delta,self.precision)?,"unrealized_pnl":exact_record(&unrealized,self.precision),"realized_rounding_adjustment":exact_record(&rounding_adjustment,self.precision),"reservation":if opening{json!(order)}else{Value::Null},"terminal_fill":terminal,"cash_withdrawable":cash_withdrawable}),0);
        if let Some(original) = &original_trade {
            if boundary(
                Arc::make_mut(&mut self.account).apply_position_trade(&account_trade, original),
            )?
            .status
                != onlyalpha_account::Status::Applied
            {
                return Err(err("EXECUTION_ACCOUNT_NOT_APPLIED"));
            }
        } else {
            self.account_apply(&account_trade)?;
        }
        let instruction = self.settlement_instruction(
            input,
            &position_command["payload"],
            &json!({"notional":notional_s,"rebates":rebates,"realized_pnl_delta":money(&rd,self.precision)?}),
            &pos,
            &allocation,
        )?;
        let mut owner = self.settlement_owner()?;
        boundary(owner.register(&instruction))?;
        self.install_settlement(owner);
        self.risk_apply(&self.risk_command(input,"FILL",json!({"schema_version":1,"order":order,"trade":p["trade"],"source_ref":input["source_ref"],"quantity":p["quantity"],"notional":notional_s,"final_fill":terminal}),0))?;
        self.fill_collateral(input)?;
        Ok(())
    }
    pub(crate) fn apply_order_terminal(&mut self, input: &Value, order: &str) -> Result<(), Error> {
        let outcome = text(&input["payload"]["outcome"])?;
        if !matches!(outcome, "CANCELLED" | "REJECTED" | "EXPIRED" | "FAILED") {
            return Err(err("EXECUTION_TERMINAL_UNPROVEN"));
        }
        if let Some(broker) = input.get("broker_record") {
            self.apply_native_order_fact(input, order, broker)?;
            return Ok(());
        }
        let mut command = self.external(input, outcome, order);
        if outcome == "REJECTED" {
            command["rejection"] = external_rejection(&Value::Null);
        }
        if outcome == "FAILED" {
            command["failure"] = json!({"schema_version":1,"code":"EXTERNAL_FAILURE","message":"explicit external failure"});
        }
        self.order_apply(&command)?;
        Ok(())
    }
    pub(crate) fn terminal(&mut self, input: &Value) -> Result<(), Error> {
        let p = &input["payload"];
        row(p, &["order", "outcome", "collateral"])?;
        let relation = self.relation(input)?;
        Self::require_fill_model_source(&relation["settlement_fill_contract"], input)?;
        let order = text(&p["order"])?;
        let outcome = text(&p["outcome"])?;
        self.apply_order_terminal(input, order)?;
        if self.next_open_model.is_some() {
            let snapshot = boundary(self.order.get(id(&input["cluster"])?, order))?;
            let mut settlement = self.settlement_owner()?;
            boundary(settlement.release_unfilled(&snapshot))?;
            self.install_settlement(settlement);
        }
        if relation["request"]["execution_intent"]["position_effect"] == "OPEN" {
            let payload = json!({"schema_version":1,"reservation":order,"outcome":outcome});
            self.account_apply(&self.command(input, "RELEASE", payload.clone(), 0))?;
            self.ledger_apply(&self.ledger_command(input, "RELEASE", payload, 0))?;
        } else {
            self.release_position(input, true)?;
        }
        self.risk_apply(&self.risk_command(input,"TERMINAL",json!({"schema_version":1,"order":order,"outcome":outcome,"source_ref":input["source_ref"]}),0))?;
        self.terminal_collateral(input)?;
        Ok(())
    }
}

impl Components {
    pub(crate) fn require_fill_model_source(contract: &Value, input: &Value) -> Result<(), Error> {
        if contract["kind"] == "BACKTEST_FILL_QUANTUM" && input.get("broker_record").is_none() {
            return Err(err("EXECUTION_FILL_QUANTUM_ORIGINAL_REQUIRED"));
        }
        Ok(())
    }

    pub(crate) fn admit_settlement_order(
        &self,
        owner: &mut onlyalpha_settlement::Authority,
        input: &Value,
        instrument: &str,
        precision: u8,
    ) -> Result<(), Error> {
        let payload = &input["payload"];
        // 完成结果复核也直接走结算准入，不能只依赖会话入口的预检。
        if self.next_open_model.is_some() {
            Self::require_whole_fill_admission(payload)?;
        }
        let request = &payload["request"];
        let scope = json!({"schema_version":1,"engine":input["engine"],"runtime":input["runtime"],"account":input["account"],"gateway":input["gateway"],"generation":input["generation"],"runtime_kind":input["runtime_kind"],"cluster":input["cluster"],"revision":input["revision"],"instrument":instrument,"request":request["request_id"]["value"]});
        let order = id(&payload["order"])?;
        let side = text(&request["side"])?;
        let quantity = text(&request["quantity"]["value"])?;
        match payload["schema_version"].as_u64() {
            Some(1) => boundary(owner.admit_order(scope, order, side, quantity, precision)),
            Some(2) => {
                let contract = &payload["settlement_fill_contract"];
                if contract["kind"] == "BACKTEST_FILL_QUANTUM" {
                    self.validate_fill_quantum_contract(
                        request,
                        &payload["fee_contract"],
                        contract,
                    )?;
                    boundary(owner.admit_fill_quantum_order(
                        scope, order, side, quantity, precision, contract,
                    ))
                } else {
                    self.validate_whole_fill_contract(request, &payload["fee_contract"], contract)?;
                    boundary(
                        owner.admit_whole_fill_order(
                            scope, order, side, quantity, precision, contract,
                        ),
                    )
                }
            }
            _ => Err(err("EXECUTION_ADMISSION_SCHEMA")),
        }
    }
    pub(crate) fn settlement_instruction(
        &self,
        input: &Value,
        trade: &Value,
        economics: &Value,
        position: &Value,
        allocation: &Value,
    ) -> Result<onlyalpha_settlement::Instruction, Error> {
        let settlement = &input["payload"]["settlement"];
        let version = match settlement["model"].as_str() {
            Some("LINEAR_PERPETUAL_OPEN") => 2,
            Some("LINEAR_PERPETUAL_CLOSE") => 4,
            _ => 1,
        };
        let mut record = json!({"schema_version":version,"scope":settlement["scope"],"order":trade["order"],"trade":trade["trade"],"currency":self.config["currency"],"side":trade["side"],"quantity":trade["quantity"],"gross_notional":economics["notional"],"charges":trade["fee"],"rebates":economics["rebates"],"trading_day":input["trading_day"],"time":input["time"],"calendar":settlement["calendar"],"policy":settlement["policy"],"position":position["id"],"position_cycle":position["cycle"],"allocation":allocation["id"],"allocation_cycle":allocation["cycle"],"provenance":{"reference":settlement["source_ref"],"fingerprint":settlement["source_digest"],"instruction":settlement["instruction"]}});
        if version == 4 {
            record["realized_pnl_delta"] = economics["realized_pnl_delta"].clone();
        }
        boundary(onlyalpha_settlement::compile(record))
    }
    pub(crate) fn settlement_owner(&self) -> Result<onlyalpha_settlement::Authority, Error> {
        if let Some(owners) = &self.cash_owners {
            return Ok(owners.settlement.as_ref().clone());
        }
        let config = crate::components::settlement_config(&self.config);
        let record = &self.meta["settlement_authority"];
        if let Some((checkpoint, owner)) = &self.working_settlement
            && checkpoint["config"] == config
            && checkpoint == record
        {
            return Ok(owner.clone());
        }
        #[cfg(test)]
        crate::components::SETTLEMENT_RESTORES.with(|count| count.set(count.get() + 1));
        let mut owner = crate::components::settlement_authority(&self.config)?;
        boundary(owner.restore(record, &onlyalpha_settlement::digest(record)))?;
        Ok(owner)
    }
    fn install_settlement(&mut self, owner: onlyalpha_settlement::Authority) {
        if let Some(owners) = &mut self.cash_owners {
            owners.settlement = Arc::new(owner);
            return;
        }
        let record = owner.checkpoint();
        if self.working_settlement.is_some() {
            self.working_settlement = Some((record.clone(), owner));
        }
        Arc::make_mut(&mut self.meta)["settlement_authority"] = record;
    }
    fn settlement_maturity(&mut self, input: &Value) -> Result<(), Error> {
        let mut owner = self.settlement_owner()?;
        let (effect, instrument) = Self::settlement_effect(&mut owner, input)?;
        if let Some(payload) = self.settle_position(input, &effect, &instrument)? {
            self.ledger_apply(&self.ledger_command(input, "SETTLEMENT", payload, 0))?;
        }
        if !nonnegative(&effect["cash_amount"])?.is_zero() {
            self.account_apply(&self.command(input,"SETTLE",json!({"schema_version":1,"instruction":effect["id"],"source_trade":effect["trade"],"amount":effect["cash_amount"]}),0))?;
        }
        self.install_settlement(owner);
        Ok(())
    }
    pub(crate) fn settlement_effect(
        owner: &mut onlyalpha_settlement::Authority,
        input: &Value,
    ) -> Result<(Value, String), Error> {
        let p = &input["payload"];
        row(p, &["instruction", "expected_version"])?;
        let id = text(&p["instruction"])?;
        let before = boundary(owner.snapshot(id))?;
        if before["version"] != p["expected_version"] {
            return Err(err("EXECUTION_SETTLEMENT_PRECONDITION"));
        }
        let original = &before["instruction"]["input"];
        if original["scope"]["cluster"] != input["cluster"]
            || original["scope"]["revision"] != input["revision"]
        {
            return Err(err("EXECUTION_SETTLEMENT_SCOPE"));
        }
        let instrument = text(&original["scope"]["instrument"])?.to_owned();
        let effect = boundary(owner.mature(
            id,
            text(&input["trading_day"])?,
            input["time"].clone(),
            uint(&p["expected_version"])?,
        ))?
        .record();
        Ok((effect, instrument))
    }
    pub(crate) fn settle_position(
        &mut self,
        input: &Value,
        effect: &Value,
        instrument: &str,
    ) -> Result<Option<Value>, Error> {
        if nonnegative(&effect["asset_quantity"])?.is_zero() {
            return Ok(None);
        }
        let cluster = text(&input["cluster"])?;
        let position = boundary(self.position.account(instrument))?;
        let allocation = boundary(self.position.cluster(cluster, instrument))?;
        if position["id"] != effect["position"]
            || position["cycle"] != effect["position_cycle"]
            || allocation["id"] != effect["allocation"]
            || allocation["cycle"] != effect["allocation_cycle"]
        {
            return Err(err("EXECUTION_SETTLEMENT_LIFECYCLE"));
        }
        self.position_apply(&self.command(input,"SETTLE",json!({"schema_version":1,"instrument":instrument,"trading_day":input["trading_day"],"source":effect["id"],"buckets":[{"schema_version":1,"cluster":cluster,"quantity":effect["asset_quantity"]}]}),0))?;
        let after = boundary(self.position.cluster(cluster, instrument))?;
        Ok(Some(
            json!({"schema_version":1,"instruction":effect["id"],"instrument":instrument,"before":allocation_witness(&allocation,self.precision)?,"after":allocation_witness(&after,self.precision)?,"before_evidence":hash(&allocation),"allocation_evidence":hash(&after)}),
        ))
    }
}

pub(crate) fn allocation_before(allocation: Option<&Value>, precision: u8) -> Result<Value, Error> {
    if let Some(allocation) = allocation {
        return allocation_witness(allocation, precision);
    }
    let zero = money(&BigDecimal::zero(), precision)?;
    Ok(
        json!({"schema_version":1,"identity":null,"cycle":0,"realized_exact":zero,"quantity":"0","cost":zero,"realized":zero,"version":0}),
    )
}

pub(crate) fn allocation_witness(a: &Value, p: u8) -> Result<Value, Error> {
    let mut witness = json!({"schema_version":1,"identity":a["id"],"cycle":a["cycle"],"realized_exact":exact_record(&exact(&a["realized_exact"])?,p),"quantity":a["quantity"],"cost":exact_record(&exact(&a["cost"])?,p),"realized":exact_record(&exact(&a["realized_pnl"])?,p),"version":a["version"]});
    if a["position_side"] == "SHORT" {
        witness["position_side"] = json!("SHORT");
    }
    Ok(witness)
}

#[cfg(test)]
#[path = "tests/admission_preview_tests.rs"]
mod admission_preview_tests;

#[cfg(test)]
mod close_risk_tests {
    use super::*;

    #[test]
    fn returns_holds_by_owner_and_checks_each_decimal_before_summing() {
        let available = |holds| closing_position_for_risk(&json!("1"), &json!("0.55"), "a", holds);
        let holds = [("a", "0.45".to_owned()), ("b", "0.55".to_owned())];
        // 两个字符串原样进入 Risk 的来源摘要，不能归一化累计后的尾零。
        assert_eq!(
            available(holds.into_iter()).unwrap(),
            ("2.00".to_owned(), "1.00".to_owned())
        );
        for invalid in ["1e-19".to_owned(), "9".repeat(129)] {
            let bad = [("a", "0.45".to_owned()), ("b", invalid)];
            assert_eq!(
                available(bad.into_iter()).unwrap_err().0,
                "EXECUTION_DECIMAL_BOUND"
            );
        }
    }
}
