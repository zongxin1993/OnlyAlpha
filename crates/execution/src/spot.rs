use crate::{
    Components,
    model::*,
    perpetual::cause,
    planning::{allocation_before, allocation_witness, validate_fill_price},
};
use bigdecimal::{BigDecimal, Zero};
use onlyalpha_domain::{
    base::OnlyDomainModel,
    execution::OnlyOrderRequest,
    value::{OnlyCurrency, OnlyMoney},
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

pub(crate) const RECONCILING: &str = "EXECUTION_SPOT_RECONCILING";

#[cfg(test)]
#[path = "tests/spot_sale_fees.rs"]
mod tests;

pub(crate) fn configure_position(config: &Value, position: &mut Value) -> Result<(), Error> {
    position["schema_version"] = json!(3);
    let assets = config["spot_base_currencies"]
        .as_object()
        .ok_or_else(|| err("EXECUTION_SPOT_ASSETS"))?;
    let instruments = position["instruments"]
        .as_array_mut()
        .expect("validated instruments");
    if assets.len() != instruments.len() {
        return Err(err("EXECUTION_SPOT_ASSETS"));
    }
    let quote = OnlyCurrency::from_record(&config["currency"])?;
    let balances = config["spot_balances"]
        .as_array()
        .ok_or_else(|| err("EXECUTION_SPOT_BASE_BALANCE"))?;
    for instrument in instruments {
        let code = text(&instrument["id"])?;
        let record = assets
            .get(code)
            .ok_or_else(|| err("EXECUTION_SPOT_ASSETS"))?;
        let base = OnlyCurrency::from_record(record)?;
        if base.code() == quote.code() || base.to_record() != *record {
            return Err(err("EXECUTION_SPOT_ASSETS"));
        }
        if !balances
            .iter()
            .any(|balance| balance["currency"] == *record)
        {
            return Err(err("EXECUTION_SPOT_BASE_BALANCE"));
        }
        if u64::from(base.precision()) > uint(&instrument["quantity_precision"])? {
            instrument["quantity_precision"] = json!(base.precision());
        }
    }
    Ok(())
}

pub(crate) fn validate_observation(input: &Value, raw: &Value) -> Result<(), Error> {
    let fact = boundary(onlyalpha_broker::Fact::decode(raw))?;
    let p = &input["payload"];
    if [
        "engine",
        "runtime",
        "account",
        "gateway",
        "generation",
        "runtime_kind",
    ]
    .iter()
    .any(|key| raw["scope"][key] != input[key])
        || fact.order() != Some(id(&p["order"])?)
        || raw["correlation"] != p["order"]
        || raw["quality"] != json!([])
        || uint(&raw["ts_init"])? > uint(&input["time"])?
    {
        return Err(err("EXECUTION_SPOT_OBSERVATION_CONTEXT"));
    }
    match (input["op"].as_str(), raw["kind"].as_str()) {
        (Some("ACCEPT"), Some("ACCEPTED")) if p["venue_order"] == raw["payload"]["venue"] => {
            row(p, &["order", "venue_order"]).map(|_| ())
        }
        (Some("FILL"), Some("TRADE")) => row(p, &["order"]).map(|_| ()),
        (Some("TERMINAL"), Some(kind @ ("CANCELLED" | "REJECTED" | "EXPIRED" | "FILLED")))
            if p["outcome"] == kind =>
        {
            row(p, &["order", "outcome"]).map(|_| ())
        }
        _ => Err(err("EXECUTION_SPOT_OBSERVATION_KIND")),
    }
}

fn money_record(record: &Value, asset: &Value) -> Result<BigDecimal, Error> {
    let value = OnlyMoney::from_record(record)?;
    if value.currency().to_record() != *asset {
        return Err(err("EXECUTION_SPOT_MONEY_ASSET"));
    }
    let amount = nonnegative(&record["amount"])?;
    if amount.is_zero() {
        return Err(err("EXECUTION_SPOT_MONEY_AMOUNT"));
    }
    Ok(amount)
}

fn exact_money(amount: &BigDecimal, asset: &Value) -> Result<Value, Error> {
    let currency = OnlyCurrency::from_record(asset)?;
    let digits = i64::from(currency.precision());
    let quantized = amount.with_scale(digits);
    if quantized != *amount {
        return Err(err("EXECUTION_SPOT_CURRENCY_PRECISION"));
    }
    Ok(json!({"schema_version":1,"currency":asset,"amount":quantized.to_plain_string()}))
}

fn amount_in(caps: &Value, currency: &Value, field: &str) -> Result<BigDecimal, Error> {
    caps.as_object()
        .ok_or_else(|| err("EXECUTION_SPOT_FEE_BUDGET"))?
        .values()
        .filter(|row| row[field]["currency"] == *currency && row["from_credit"] == false)
        .try_fold(BigDecimal::zero(), |sum, row| {
            Ok(sum + nonnegative(&row[field]["amount"])?)
        })
}

impl Components {
    // 单条估值只会更新账户。返回实际提交产生的快照，供当前前缀的只读视图复用。
    pub(crate) fn spot_valuation(
        &mut self,
        input: &Value,
        origin: &Value,
    ) -> Result<Option<Value>, Error> {
        if input["op"] != "SPOT_VALUATION" || origin["kind"] != "SPOT_VALUATION" {
            return Err(err("EXECUTION_SPOT_OPERATION_OR_EVIDENCE"));
        }
        let command = self.command(
            input,
            "SPOT_VALUATION",
            json!({"schema_version":1,"rates":origin["rates"]}),
            0,
        );
        let result = boundary(Arc::make_mut(&mut self.account).apply(&command))?;
        Ok(result
            .fact
            .and_then(|mut fact| fact.as_object_mut()?.remove("snapshot")))
    }

    pub(crate) fn spot_operation(&mut self, input: &Value, origin: &Value) -> Result<(), Error> {
        match text(&input["op"])? {
            "ADMIT" => self.spot_admit(input),
            "SUBMISSION" => {
                self.relation(input)?;
                self.apply_order_submission(input)?;
                if input["payload"]["outcome"] == "UNKNOWN" {
                    self.spot_stage(input, "UNKNOWN", "SUBMIT_UNKNOWN", 1)?;
                }
                Ok(())
            }
            "CANCEL" => {
                self.relation(input)?;
                self.apply_order_cancel(input)?;
                self.spot_stage(input, "CANCEL_PENDING", "CANCEL_REQUESTED", 1)
            }
            "ACCEPT" if origin["kind"] == "SPOT_ACCEPT" => {
                self.relation(input)?;
                let order = id(&input["payload"]["order"])?;
                self.apply_spot_order_accept(input, order)?;
                self.spot_stage(input, "ACKNOWLEDGED", "BROKER_ACKNOWLEDGED", 1)
            }
            "FILL" if origin["kind"] == "SPOT_FILL" => self.spot_fill(input, origin),
            "TERMINAL" if origin["kind"] == "SPOT_TERMINAL" => self.spot_terminal(input, origin),
            _ => Err(err("EXECUTION_SPOT_OPERATION_OR_EVIDENCE")),
        }
    }

    fn spot_admit(&mut self, input: &Value) -> Result<(), Error> {
        let p = &input["payload"];
        row(
            p,
            &["order", "request", "market", "principal", "fee_budget"],
        )?;
        let market = &p["market"];
        let mut market_fields = vec!["verdict", "source_ref", "request_digest"];
        if market.get("reference_price").is_some() {
            market_fields.push("reference_price");
        }
        row(market, &market_fields)?;
        if market["verdict"] != "ACCEPT" || market["request_digest"] != hash(&p["request"]) {
            return Err(err("EXECUTION_SPOT_MARKET_ADMISSION"));
        }
        let source = id(&market["source_ref"])?;
        if self.meta["markets"].get(source).is_some() {
            return Err(err("EXECUTION_ECONOMIC_SOURCE_ALIAS"));
        }
        let r = &p["request"];
        let request = OnlyOrderRequest::from_record(r)?;
        if request.to_record() != *r {
            return Err(err("EXECUTION_SPOT_REQUEST_CANONICAL"));
        }
        let inst = request.instrument_id().to_string();
        let cluster = id(&input["cluster"])?;
        let order = id(&p["order"])?;
        let buy = r["side"] == "BUY";
        if r["account_id"]["value"] != input["account"]
            || r["execution_intent"]["position_side"] != "LONG"
            || r["execution_intent"]["position_mode"] != "NETTING"
            || r["execution_intent"]["position_effect"] != if buy { "OPEN" } else { "CLOSE" }
        {
            return Err(err("EXECUTION_SPOT_ADMISSION_INTENT"));
        }
        let base = &self.config["spot_base_currencies"][&inst];
        let quote = &self.config["currency"];
        let (debit, credit) = if buy { (quote, base) } else { (base, quote) };
        let funding = money_record(&p["principal"], debit)?;
        let budget = boundary(onlyalpha_fee::spot_budget(&p["fee_budget"], credit))?;
        let fee_legs = budget
            .as_object()
            .expect("validated budget")
            .values()
            .filter(|row| row["from_credit"] == false)
            .map(|row| row["maximum"].clone())
            .collect::<Vec<_>>();
        let base_fee = amount_in(&budget, base, "maximum")?;
        let quote_fee = amount_in(&budget, quote, "maximum")?;
        let raw_quantity = r["quantity"]["value"]
            .as_str()
            .map(|_| nonnegative(&r["quantity"]["value"]))
            .transpose()?;
        let price = if r["order_type"] == "LIMIT" {
            nonnegative(&r["price"]["value"])?
        } else if raw_quantity.is_some() {
            nonnegative(&market["reference_price"]["value"])?
        } else {
            BigDecimal::zero()
        };
        let notional = if let Some(quantity) = &raw_quantity {
            let notional = quantity * &price;
            if (buy && funding < notional) || (!buy && &funding != quantity) || price.is_zero() {
                return Err(err("EXECUTION_SPOT_PRINCIPAL_MISMATCH"));
            }
            notional
        } else {
            if !buy || money_record(&r["quote_budget"], quote)? != funding {
                return Err(err("EXECUTION_SPOT_QUOTE_BUDGET"));
            }
            funding.clone()
        };
        // A sell's fee can debit extra inventory, separate from the venue order
        // quantity that Risk holds and later consumes.
        let position_debit = if buy {
            None
        } else {
            Some(&funding + &base_fee)
        };
        let account = self.account.snapshot();
        if boundary(self.ledger.snapshot(cluster))?["status"] == "CREATED" {
            self.ledger_apply(&self.ledger_command(
                input,
                "ACTIVATE",
                json!({"schema_version":1}),
                0,
            ))?;
        }
        let ledger = boundary(self.ledger.snapshot(cluster))?;
        let normalized = |value: &BigDecimal| value.normalized().to_plain_string();
        let required = if buy {
            normalized(&funding)
        } else {
            "0".into()
        };
        let risk_request = json!({"schema_version":1,"request_id":r["request_id"]["value"],
            "instrument":inst,"side":r["side"],"effect":if buy{"OPEN"}else{"CLOSE"},
            "position_side":"LONG","position_mode":"NETTING","order_type":r["order_type"],
            "quantity":raw_quantity.as_ref().map(normalized),
            "price":if r["order_type"]=="LIMIT"{json!(normalized(&price))}else{Value::Null},
            "notional":normalized(if buy{&funding}else{&notional}),"fee":normalized(&quote_fee),"cash_requirement":required});
        let (available, allocated) = if let Some(debit) = &position_debit {
            let account = self.position.account(&inst).map_err(|error| {
                if error.0 == "POSITION_NOT_FOUND" {
                    err("EXECUTION_RISK_DENIED")
                } else {
                    Error(error.0)
                }
            })?;
            let allocation = self.position.cluster(cluster, &inst).map_err(|error| {
                if error.0 == "POSITION_ALLOCATION_NOT_FOUND" {
                    err("EXECUTION_RISK_DENIED")
                } else {
                    Error(error.0)
                }
            })?;
            if debit > &nonnegative(&account["available"])?
                || debit > &nonnegative(&allocation["available"])?
            {
                return Err(err("EXECUTION_RISK_DENIED"));
            }
            (account["settled"].clone(), allocation["settled"].clone())
        } else {
            (Value::from("0"), Value::from("0"))
        };
        let n = uint(&input["runtime_sequence"])? * 64;
        let envelope = |family: &str, data: Value| {
            json!({"schema_version":1,"family":family,
            "engine":input["engine"],"runtime":input["runtime"],"account":input["account"],
            "generation":input["generation"],"cluster":cluster,"instrument":inst,
            "revision":input["revision"],"source_ref":format!("{}-{family}",input["input_id"].as_str().expect("validated")),"version":n,"as_of_sequence":n,"source_digest":hash(&data),"data":data})
        };
        let views = json!({"schema_version":1,
            "account":envelope("ACCOUNT",json!({"schema_version":1,"status":account["status"],"cash":account["cash"]})),
            "ledger":envelope("LEDGER",json!({"schema_version":1,"status":ledger["status"],"cash":ledger["cash"]})),
            "position":envelope("POSITION",json!({"schema_version":1,"account_available":available,"allocation_available":allocated,"position_side":"LONG","position_mode":"NETTING"})),
            "market":envelope("MARKET",json!({"schema_version":1,"request_digest":hash(&risk_request),"verdict":"ACCEPT","code":"OK"}))});
        let decision = self
            .risk_apply(&self.risk_command(
                input,
                "EVALUATE",
                json!({"schema_version":1,"request":risk_request,"views":views}),
                1,
            ))?
            .ok_or_else(|| err("EXECUTION_RISK_DECISION"))?;
        if decision["outcome"] != "ACCEPT" {
            return Err(err("EXECUTION_RISK_DENIED"));
        }
        let account_command = self.command(
            input,
            "SPOT_RESERVE",
            json!({"schema_version":1,"order":order,"principal":p["principal"],"fees":fee_legs}),
            2,
        );
        if let Err(error) = self.account_apply(&account_command) {
            return Err(match error.0.as_str() {
                "ACCOUNT_SPOT_INSUFFICIENT_ASSET" | "ACCOUNT_SPOT_UNKNOWN_ASSET" => {
                    err("EXECUTION_RISK_DENIED")
                }
                "ACCOUNT_JOURNAL_BOUND" => err("EXECUTION_ACCOUNT_CAPACITY_DENIED"),
                _ => error,
            });
        }
        if buy {
            let amount = money(&(&funding + &quote_fee), self.precision)?;
            self.ledger_apply(&self.ledger_command(
                input,
                "RESERVE",
                json!({"schema_version":1,"reservation":order,"order":order,"amount":amount}),
                2,
            ))?;
        } else if let Some(debit) = &position_debit {
            self.position_apply(&self.command(
                input,
                "RESERVE",
                json!({"schema_version":1,"instrument":inst,
                "cluster":cluster,"order":order,"quantity":debit.to_plain_string()}),
                2,
            ))?;
        }
        self.create_order(input, order)?;
        let mut bound_fee = self.order_local(input, "SPOT_FEE", order);
        bound_fee["budget_fingerprint"] = json!(hash(&budget));
        self.order_apply(&bound_fee)?;
        self.begin_order_submission(input, order)?;
        self.risk_apply(&self.risk_command(
            input,
            "RESERVE",
            json!({"schema_version":1,"request_id":r["request_id"]["value"],"order":order}),
            2,
        ))?;
        let meta = Arc::make_mut(&mut self.meta);
        meta["markets"][source] = json!(hash(market));
        meta["orders"][order] = json!({"cluster":cluster,"revision":input["revision"],"instrument":inst,
            "request":r,"side":r["side"],"spot_fee_budget":budget,"spot_paid_fees":{},
            "spot_market":market,"spot_principal":p["principal"]});
        self.spot_stage(input, "SENT", "SENT_TO_BROKER", 3)
    }

    fn spot_stage(
        &mut self,
        input: &Value,
        risk_stage: &str,
        owner_stage: &str,
        suffix: u64,
    ) -> Result<(), Error> {
        let relation = self.relation(input)?;
        let order = id(&input["payload"]["order"])?;
        if relation["side"] == "BUY" {
            self.ledger_apply(&self.ledger_command(
                input,
                "STAGE",
                json!({"schema_version":1,"reservation":order,"stage":owner_stage}),
                suffix,
            ))?;
        } else if owner_stage == "CANCEL_REQUESTED" {
            self.release_position(input, false)?;
        } else if owner_stage != "SUBMIT_UNKNOWN" {
            self.stage_position(input, owner_stage, suffix)?;
        }
        self.risk_apply(&self.risk_command(
            input,
            "STAGE",
            json!({"schema_version":1,"order":order,"stage":risk_stage}),
            suffix,
        ))?;
        Ok(())
    }

    fn spot_fill(&mut self, input: &Value, origin: &Value) -> Result<(), Error> {
        let relation = self.relation(input)?;
        let raw = &input["broker_record"];
        let fact = boundary(onlyalpha_broker::Fact::decode(raw))?;
        let order = id(&input["payload"]["order"])?;
        if self.meta["spot"]["terminals"].get(order).is_some() {
            return Err(err(RECONCILING));
        }
        let f = &raw["payload"]["fill"];
        let trade = id(&f["trade_id"]["value"])?;
        let venue_trade = id(&f["venue_trade_id"]["value"])?;
        let inst = text(&relation["instrument"])?;
        let cluster = id(&input["cluster"])?;
        let buy = relation["side"] == "BUY";
        let base = &self.config["spot_base_currencies"][inst];
        let quote = &self.config["currency"];
        let quantity = nonnegative(&f["quantity"]["value"])?;
        let price = nonnegative(&f["price"]["value"])?;
        validate_fill_price(&relation["request"], &price, &quantity)?;
        let notional = &price * &quantity;
        let (fees, totals) = boundary(onlyalpha_fee::spot_charges(
            &relation["spot_fee_budget"],
            &relation["spot_paid_fees"],
            &origin["fees"],
            if buy { base } else { quote },
        ))?;
        let mut base_charge = BigDecimal::zero();
        let mut quote_charge = BigDecimal::zero();
        for fee in fees.as_array().expect("validated") {
            let asset = &fee["amount"]["currency"];
            if asset == base {
                base_charge += nonnegative(&fee["amount"]["amount"])?;
            }
            if asset == quote {
                quote_charge += nonnegative(&fee["amount"]["amount"])?;
            }
        }
        let scope = json!({"schema_version":1,"engine":input["engine"],"runtime":input["runtime"],
            "account":input["account"],"gateway":input["gateway"],"generation":input["generation"],
            "runtime_kind":input["runtime_kind"],"cluster":cluster,"revision":input["revision"],
            "instrument":inst,"request":relation["request"]["request_id"]["value"]});
        let settlement = boundary(onlyalpha_settlement::compile(json!({
            "schema_version":3,"scope":scope,"order":order,"trade":trade,"side":relation["side"],
            "base":exact_money(&quantity,base)?,"quote":exact_money(&notional,quote)?,
            "fees":fees,"trading_day":input["trading_day"],"time":raw["ts_event"],
            "policy":{"id":"IMMEDIATE_SPOT","kind":"SPOT","version":hash(&relation["spot_market"])},
            "provenance":{"reference":input["source_ref"],"fingerprint":hash(raw),"instruction":fact.identity()}
        })))?.record();
        let after_order = self.apply_native_order_fact(input, order, raw)?;
        let terminal = after_order["status"] == "FILLED";
        let before = match self.position.cluster(cluster, inst) {
            Ok(value) => Some(value),
            Err(error) if error.0 == "POSITION_ALLOCATION_NOT_FOUND" => None,
            Err(error) => return Err(Error(error.0)),
        };
        let trade_scope = format!("ETX-{}", cause(input));
        let quote_fee = money(&quote_charge, self.precision)?;
        let quote_notional = money(&notional, self.precision)?;
        let settlement_reference = hash(&settlement);
        let base_fee = base_charge.to_plain_string();
        self.position_apply(&self.command(input,"TRADE",json!({"schema_version":4,"instrument":inst,"cluster":cluster,
            "order":order,"trade":trade,"venue_trade":venue_trade,"execution":trade_scope,
            "sequence":input["runtime_sequence"],"side":relation["side"],"position_side":"LONG","position_mode":"NETTING",
            "price":f["price"]["value"],"price_precision":f["price"]["precision"],"quantity":f["quantity"]["value"],
            "base_fee":base_fee,"quote_principal":quote_notional,"settlement_reference":settlement_reference,
            "fee":quote_fee,"bucket":"SETTLED","terminal_fill":terminal}),0))?;
        let allocated = boundary(self.position.cluster(cluster, inst))?;
        self.ledger_apply(&self.ledger_command(input,"TRADE",json!({"schema_version":1,
            "trade":trade,"execution":trade_scope,"venue_trade":venue_trade,"order":order,"fee_instruction":settlement["id"],
            "source_sequence":input["runtime_sequence"],"side":relation["side"],"instrument":inst,"notional":quote_notional,
            "charges":quote_fee,"rebates":money(&BigDecimal::zero(),self.precision)?,"reservation":if buy{json!(order)}else{Value::Null},
            "terminal_fill":terminal,"before":allocation_before(before.as_ref(),self.precision)?,
            "after":allocation_witness(&allocated,self.precision)?,"allocation_evidence":hash(&allocated),
            "mark":f["price"]["value"],"multiplier":"1","spot_fees":settlement["fees"],
            "spot_settlement":settlement_reference}),0))?;
        self.account_apply(&self.command(
            input,
            "SPOT_TRADE",
            json!({"schema_version":1,"order":order,"trade":trade,
            "debit":settlement["debit"],"credit":settlement["credit"],"fees":settlement["fees"]}),
            0,
        ))?;
        self.risk_apply(&self.risk_command(
            input,
            "FILL",
            json!({"schema_version":1,"order":order,"trade":trade,
            "source_ref":input["source_ref"],"quantity":quantity.normalized().to_plain_string(),
            "notional":quote_notional,"final_fill":terminal}),
            0,
        ))?;
        if terminal {
            self.account_apply(&self.command(
                input,
                "SPOT_RELEASE",
                json!({"schema_version":1,"order":order}),
                1,
            ))?;
        }
        let meta = Arc::make_mut(&mut self.meta);
        meta["orders"][order]["spot_paid_fees"] = totals;
        meta["spot"]["fills"][fact.identity()] = json!({"digest":onlyalpha_broker::digest(raw),
            "order":order,"settlement":settlement,"origin":origin,"fact":raw,"cause":cause(input)});
        if terminal {
            meta["spot"]["terminals"][order] = json!({"fill":fact.identity(),"outcome":"FILLED",
                "release_cause":cause(input),"report":null});
        }
        Ok(())
    }

    fn spot_terminal(&mut self, input: &Value, origin: &Value) -> Result<(), Error> {
        let relation = self.relation(input)?;
        let order = id(&input["payload"]["order"])?;
        let raw = &input["broker_record"];
        let outcome = &input["payload"]["outcome"];
        if outcome == "FILLED" && relation["request"]["quote_budget"].is_null() {
            return Err(err(RECONCILING));
        }
        self.verify_spot_terminal_report(order, &relation, raw, origin, outcome)
            .map_err(|_| err(RECONCILING))?;
        let report = json!({"fact":raw,"proof":origin});
        let previous = &self.meta["spot"]["terminals"][order];
        if !previous.is_null() {
            if previous["outcome"] != "FILLED"
                || outcome != "FILLED"
                || previous["fill"].is_null()
                || !previous["report"].is_null()
            {
                return Err(err(RECONCILING));
            }
            Arc::make_mut(&mut self.meta)["spot"]["terminals"][order]["report"] = report;
            return Ok(());
        }
        self.apply_native_order_fact(input, order, raw)?;
        self.account_apply(&self.command(
            input,
            "SPOT_RELEASE",
            json!({"schema_version":1,"order":order}),
            0,
        ))?;
        if relation["side"] == "BUY" {
            self.ledger_apply(&self.ledger_command(
                input,
                "RELEASE",
                json!({"schema_version":1,"reservation":order,"outcome":outcome}),
                0,
            ))?;
        } else {
            self.release_position(input, true)?;
        }
        self.risk_apply(&self.risk_command(
            input,
            "TERMINAL",
            json!({"schema_version":1,"order":order,
            "outcome":outcome,"source_ref":input["source_ref"]}),
            0,
        ))?;
        Arc::make_mut(&mut self.meta)["spot"]["terminals"][order] =
            json!({"fill":null,"outcome":outcome,"release_cause":cause(input),"report":report});
        Ok(())
    }

    fn verify_spot_terminal_report(
        &self,
        order: &str,
        relation: &Value,
        raw: &Value,
        origin: &Value,
        outcome: &Value,
    ) -> Result<(), Error> {
        let fact = boundary(onlyalpha_broker::Fact::decode(raw))?;
        let closure = &origin["closure"];
        let payload = &raw["payload"];
        if origin["kind"] != "SPOT_TERMINAL"
            || fact.order() != Some(order)
            || raw["scope"] != closure["scope"]
            || raw["quality"] != json!([])
            || [
                "engine",
                "runtime",
                "account",
                "gateway",
                "generation",
                "runtime_kind",
            ]
            .iter()
            .any(|field| raw["scope"][field] != self.config[field])
            || raw["kind"] != *outcome
            || closure["kind"] != *outcome
            || closure["identity"] != fact.identity()
            || closure["fingerprint"] != fact.fingerprint()
            || closure["order"] != order
            || closure["venue"] != payload["venue"]
            || closure["filled"] != payload["filled"]
            || closure["filled_quote"] != payload["filled_quote"]
            || uint(&closure["source"]["sequence"])? == 0
        {
            return Err(err("EXECUTION_SPOT_TERMINAL_REPORT"));
        }
        fp(&closure["source"]["hash"])?;
        let fills = self.meta["spot"]["fills"]
            .as_object()
            .ok_or_else(|| err("EXECUTION_SPOT_HISTORY"))?;
        let mut expected = BTreeMap::new();
        let mut base = BigDecimal::zero();
        let mut quote = BigDecimal::zero();
        for (identity, fill) in fills.iter().filter(|(_, fill)| fill["order"] == order) {
            let settled = &fill["settlement"]["input"];
            base += nonnegative(&settled["base"]["amount"])?;
            quote += nonnegative(&settled["quote"]["amount"])?;
            if fill["fact"]["payload"]["fill"]["venue_order_id"]["value"] != payload["venue"]
                || uint(&fill["fact"]["ts_event"])? > uint(&raw["ts_event"])?
            {
                return Err(err("EXECUTION_SPOT_TERMINAL_REPORT"));
            }
            expected.insert(identity, &fill["digest"]);
        }
        let cluster = id(&relation["cluster"])?;
        let snapshot = boundary(self.order.get(cluster, order))?.to_record();
        if origin["trades"] != json!(expected)
            || base != nonnegative(&payload["filled"])?
            || quote != nonnegative(&payload["filled_quote"])?
            || base != nonnegative(&snapshot["filled_quantity"]["value"])?
            || quote != nonnegative(&snapshot["cumulative_price_quantity"])?
            || (snapshot["venue_order_id"]["value"].is_string()
                && snapshot["venue_order_id"]["value"] != payload["venue"])
        {
            return Err(err("EXECUTION_SPOT_TERMINAL_REPORT"));
        }
        Ok(())
    }

    fn verify_spot_terminals(
        &self,
        reservations: &Value,
        commands: &[&Value],
    ) -> Result<(), Error> {
        let terminal_error = || err("EXECUTION_SPOT_TERMINAL_STATE");
        let terminals = self.meta["spot"]["terminals"]
            .as_object()
            .ok_or_else(terminal_error)?;
        let orders = self.meta["orders"].as_object().ok_or_else(terminal_error)?;
        let risk = boundary(self.risk.checkpoint_record())?.0;
        let holds = risk["state"]["reservations"]
            .as_object()
            .ok_or_else(terminal_error)?;
        let risk_journal = risk["journal"].as_array().ok_or_else(terminal_error)?;
        let risk_closures: BTreeMap<_, _> = risk_journal
            .iter()
            .filter(|command| {
                command["op"] == "TERMINAL"
                    || (command["op"] == "FILL" && command["payload"]["final_fill"] == true)
            })
            .map(|command| Ok((id(&command["payload"]["order"])?, command)))
            .collect::<Result<_, Error>>()?;
        let reservations = reservations.as_object().ok_or_else(terminal_error)?;
        let releases: BTreeMap<_, _> = commands
            .iter()
            .filter(|command| command["op"] == "SPOT_RELEASE")
            .map(|command| Ok((id(&command["payload"]["order"])?, &command["cause"])))
            .collect::<Result<_, Error>>()?;
        if orders.len() != holds.len()
            || orders.len() != reservations.len()
            || orders.len() != self.order.snapshots().count()
            || releases.len() != terminals.len()
            || risk_closures.len() != terminals.len()
        {
            return Err(terminal_error());
        }
        for (order, relation) in orders {
            let cluster = id(&relation["cluster"])?;
            let snapshot = boundary(self.order.get(cluster, order))?.to_record();
            let reservation = reservations.get(order).ok_or_else(terminal_error)?;
            let hold = holds.get(order).ok_or_else(terminal_error)?;
            let closed = matches!(
                snapshot["status"].as_str(),
                Some("FILLED" | "CANCELLED" | "REJECTED" | "EXPIRED")
            );
            if hold["cluster"] != relation["cluster"]
                || hold["request"] != relation["request"]["request_id"]["value"]
                || hold["instrument"] != relation["instrument"]
                || hold["side"] != relation["side"]
                || reservation["closed"].as_bool() != Some(closed)
                || terminals.contains_key(order) != closed
                || releases.contains_key(order.as_str()) != closed
                || (closed && hold["terminal"] != snapshot["status"])
                || (!closed && (hold["state"] != "ACTIVE" || !hold["terminal"].is_null()))
                || nonnegative(&hold["consumed_quantity"])?
                    != nonnegative(&snapshot["filled_quantity"]["value"])?
            {
                return Err(terminal_error());
            }
            if !closed {
                continue;
            }
            let record = &terminals[order];
            let outcome = &record["outcome"];
            let cause = &record["release_cause"];
            let risk_closure = risk_closures
                .get(order.as_str())
                .ok_or_else(terminal_error)?;
            if record.as_object().map(|fields| fields.len()) != Some(4)
                || outcome != &snapshot["status"]
                || releases.get(order.as_str()).copied() != Some(cause)
                || &risk_closure["causal"] != cause
                || hold["state"]
                    != if outcome == "FILLED" {
                        "CONSUMED"
                    } else {
                        "RELEASED"
                    }
                || !nonnegative(&hold["remaining_notional"])?.is_zero()
                || (!hold["remaining_quantity"].is_null()
                    && !nonnegative(&hold["remaining_quantity"])?.is_zero())
            {
                return Err(terminal_error());
            }
            fp(cause)?;
            if let Some(fill) = record["fill"].as_str() {
                let applied = &self.meta["spot"]["fills"][fill];
                let bound = if relation["request"]["quote_budget"].is_null() {
                    nonnegative(&relation["request"]["quantity"]["value"])?
                        == nonnegative(&snapshot["filled_quantity"]["value"])?
                } else {
                    nonnegative(&relation["request"]["quote_budget"]["amount"])?
                        == nonnegative(&snapshot["cumulative_price_quantity"])?
                };
                if outcome != "FILLED"
                    || !bound
                    || applied["order"] != order.as_str()
                    || applied["cause"] != *cause
                    || risk_closure["op"] != "FILL"
                    || risk_closure["payload"]["trade"] != applied["settlement"]["input"]["trade"]
                {
                    return Err(terminal_error());
                }
            } else if !record["fill"].is_null()
                || record["report"].is_null()
                || risk_closure["op"] != "TERMINAL"
                || risk_closure["payload"]["outcome"] != *outcome
            {
                return Err(terminal_error());
            }
            if let Some(report) = record["report"].as_object() {
                if report.len() != 2
                    || (outcome == "FILLED" && relation["request"]["quote_budget"].is_null())
                {
                    return Err(terminal_error());
                }
                self.verify_spot_terminal_report(
                    order,
                    relation,
                    &record["report"]["fact"],
                    &record["report"]["proof"],
                    outcome,
                )?;
            } else if !record["report"].is_null() {
                return Err(terminal_error());
            }
        }
        Ok(())
    }

    pub(crate) fn reconcile_spot(&self) -> Result<Value, Error> {
        let filled = self.meta["spot"]["fills"]
            .as_object()
            .ok_or_else(|| err("EXECUTION_SPOT_HISTORY"))?;
        if self.config.get("minute_input_pin").is_none() {
            boundary(self.account.checkpoint_record())?;
        }
        let (reservations, commands) = boundary(self.account.spot_reconciliation())?;
        self.verify_spot_terminals(&reservations, &commands)?;
        let mut indexed = BTreeMap::new();
        for command in commands
            .into_iter()
            .filter(|command| command["op"] == "SPOT_TRADE")
        {
            let payload = &command["payload"];
            if indexed.insert(id(&payload["trade"])?, command).is_some() {
                return Err(err("EXECUTION_SPOT_TRADE_IDENTITY"));
            }
        }
        if indexed.len() != filled.len() {
            return Err(err("EXECUTION_SPOT_RECONCILIATION"));
        }
        let strategy = self.ledger.state();
        let mut observed = BTreeSet::new();
        let mut total = BTreeMap::new();
        let mut fees = BTreeMap::new();
        for amount in self.config["spot_balances"]
            .as_array()
            .ok_or_else(|| err("EXECUTION_SPOT_CONFIGURATION"))?
        {
            total.insert(
                text(&amount["currency"]["code"])?.to_owned(),
                nonnegative(&amount["amount"])?,
            );
        }
        for (identity, applied) in filled {
            let settlement = &applied["settlement"];
            if boundary(onlyalpha_settlement::compile(settlement["input"].clone()))?.record()
                != *settlement
            {
                return Err(err("EXECUTION_SPOT_SETTLEMENT_INTEGRITY"));
            }
            let original = &settlement["input"];
            let trade = id(&original["trade"])?;
            let raw = &applied["fact"];
            let fact = boundary(onlyalpha_broker::Fact::decode(raw))?;
            let fill = &raw["payload"]["fill"];
            if fact.identity() != identity
                || raw["kind"] != "TRADE"
                || applied["digest"] != onlyalpha_broker::digest(raw)
                || applied["order"] != original["order"]
                || raw["payload"]["order"] != original["order"]
                || raw["scope"].as_object().is_none_or(|scope| {
                    scope
                        .iter()
                        .any(|(key, value)| original["scope"][key] != *value)
                })
                || fill["trade_id"]["value"] != trade
                || raw["ts_event"] != original["time"]
                || original["provenance"]["fingerprint"] != hash(raw)
                || nonnegative(&original["base"]["amount"])?
                    != nonnegative(&fill["quantity"]["value"])?
                || nonnegative(&original["quote"]["amount"])?
                    != nonnegative(&fill["price"]["value"])?
                        * nonnegative(&fill["quantity"]["value"])?
            {
                return Err(err("EXECUTION_SPOT_SETTLEMENT_INTEGRITY"));
            }
            fp(&applied["cause"])?;
            if !observed.insert(trade) {
                return Err(err("EXECUTION_SPOT_TRADE_IDENTITY"));
            }
            let command = indexed
                .get(trade)
                .ok_or_else(|| err("EXECUTION_SPOT_RECONCILIATION"))?;
            let owner = &command["payload"];
            if ["debit", "credit", "fees"]
                .iter()
                .any(|key| owner[*key] != settlement[*key])
                || owner["order"] != original["order"]
                || command["cause"] != applied["cause"]
            {
                return Err(err("EXECUTION_SPOT_ACCOUNT_SETTLEMENT"));
            }
            let cluster = id(&original["scope"]["cluster"])?;
            let ledger = strategy["ledgers"][cluster]["fee_entries"]
                .as_array()
                .ok_or_else(|| err("EXECUTION_SPOT_LEDGER_SETTLEMENT"))?;
            let mut entries = ledger.iter().filter(|entry| entry["trade"] == trade);
            if !entries.next().is_some_and(|entry| {
                entry["asset_fees"] == settlement["fees"]
                    && entry["settlement"] == hash(settlement)
                    && entry["order"] == original["order"]
            }) || entries.next().is_some()
            {
                return Err(err("EXECUTION_SPOT_LEDGER_SETTLEMENT"));
            }
            for (key, sign) in [("debit", -1), ("credit", 1)] {
                let amount = &settlement[key];
                let asset = text(&amount["currency"]["code"])?;
                *total
                    .get_mut(asset)
                    .ok_or_else(|| err("EXECUTION_SPOT_ASSETS"))? +=
                    nonnegative(&amount["amount"])? * BigDecimal::from(sign);
            }
            for charge in settlement["fees"].as_array().expect("compiled settlement") {
                let amount = &charge["amount"];
                let asset = text(&amount["currency"]["code"])?;
                let value = nonnegative(&amount["amount"])?;
                *total
                    .get_mut(asset)
                    .ok_or_else(|| err("EXECUTION_SPOT_ASSETS"))? -= &value;
                *fees
                    .entry(asset.to_owned())
                    .or_insert_with(BigDecimal::zero) += value;
            }
        }
        let final_account = self.account.snapshot();
        let balances = &final_account["asset_balances"];
        if balances.as_object().map(|balances| balances.len()) != Some(total.len()) {
            return Err(err("EXECUTION_SPOT_ASSETS"));
        }
        for (asset, amount) in total {
            if nonnegative(&balances[&asset]["total"])? != amount {
                return Err(err("EXECUTION_SPOT_ACCOUNT_BALANCE"));
            }
        }
        let paid = &final_account["fees_by_asset"];
        if paid.as_object().map(|fees| fees.len()) != Some(fees.len()) {
            return Err(err("EXECUTION_SPOT_FEE_TOTAL"));
        }
        for (asset, amount) in fees {
            if nonnegative(&paid[&asset])? != amount {
                return Err(err("EXECUTION_SPOT_FEE_TOTAL"));
            }
        }
        Ok(json!({"assets":balances,"fees_by_asset":paid}))
    }
}
