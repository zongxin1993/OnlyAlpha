//! 显式启用的有限回测减仓模型。只发出要求，经济变更仍来自原模拟场所的成交。
use crate::{Components, model::*};
use bigdecimal::{BigDecimal, Zero};
use onlyalpha_domain::{
    funding::{FundingReplay, FundingSchedule},
    time::OnlyTimestamp,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[cfg(test)]
#[path = "tests/reduction.rs"]
mod tests;

/// 对本轮净仓生效的系统委托。价格为当前可见的 MARK，数量以张计。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForcedReduction {
    pub side: String,
    pub quantity: String,
    pub price: String,
    pub price_precision: u8,
    pub metadata: BTreeMap<String, String>,
}

fn model(config: &Value) -> Option<&Value> {
    config["perpetual"].get("forced_reductions")
}

pub(crate) fn validate_model(config: &Value, marks: &BTreeSet<String>) -> Result<(), Error> {
    let Some(policy) = model(config) else {
        return Ok(());
    };
    let invalid = || err("EXECUTION_REDUCTION_MODEL");
    row(policy, &["model", "adl_events"])?;
    if config["runtime_kind"] != "BACKTEST" || policy["model"] != "ONLYALPHA_CROSS_MARK_V1" {
        return Err(invalid());
    }
    let mut ids = BTreeSet::new();
    let mut used = BTreeSet::new();
    for event in policy["adl_events"].as_array().ok_or_else(invalid)? {
        let mark = id(&event["mark_fact_id"])?;
        id(&event["opening_trade"])?;
        if event.as_object().is_none_or(|v| v.len() != 5)
            || !matches!(event["position_side"].as_str(), Some("LONG" | "SHORT"))
            || nonnegative(&event["quantity"])?.is_zero()
            || !marks.contains(mark)
            || !ids.insert(id(&event["id"])?)
            || !used.insert(mark)
        {
            return Err(invalid());
        }
    }
    Ok(())
}

pub(crate) fn system_request(request: &Value) -> bool {
    request["metadata"].get("onlyalpha_reduction").is_some()
        || request["request_id"]["value"]
            .as_str()
            .is_some_and(|s| s.starts_with("SYSTEM-REDUCE-"))
}

pub(crate) fn uses_mark_price(config: &Value, request: &Value) -> bool {
    model(config).is_some() && system_request(request)
}

fn liquidation(snapshot: &Value) -> Result<bool, Error> {
    if snapshot["maintenance_status"] != "CURRENT" {
        return Err(err("MARGIN_MAINTENANCE_UNAVAILABLE"));
    }
    Ok(dec(&snapshot["collateral"])? <= nonnegative(&snapshot["maintenance_required"])?)
}

impl Components {
    fn trades(&self) -> impl Iterator<Item = (&Value, &Value)> {
        self.meta["perpetual"]["broker_facts"]
            .as_object()
            .into_iter()
            .flat_map(|rows| rows.values())
            .filter_map(|row| {
                let payload = &row["broker"]["record"]["payload"];
                let fill = payload.get("fill")?;
                let request = &self.meta["orders"][payload["order"].as_str()?]["request"];
                Some((fill, request))
            })
    }

    // 按原场所顺序核对净量。归零再开仓必须使用新的首笔原件，不能沿用旧 ADL。
    fn opening_trade(&self, current: &BigDecimal) -> Result<&str, Error> {
        let invalid = || err("EXECUTION_REDUCTION_POSITION");
        let mut ordered = BTreeMap::new();
        for (fill, request) in self.trades() {
            if ordered
                .insert(uint(&fill["external_sequence"])?, (fill, request))
                .is_some()
            {
                return Err(invalid());
            }
        }
        let mut origin = None;
        let mut net = BigDecimal::zero();
        for (fill, request) in ordered.into_values() {
            let quantity = nonnegative(&fill["quantity"]["value"])?;
            match request["execution_intent"]["position_effect"].as_str() {
                Some("OPEN") => {
                    if net.is_zero() {
                        origin = Some(id(&fill["trade_id"]["value"])?);
                    }
                    net += quantity;
                }
                Some("CLOSE") if quantity <= net => net -= quantity,
                _ => return Err(invalid()),
            }
        }
        if &net != current {
            return Err(invalid());
        }
        origin.ok_or_else(invalid)
    }

    fn applied_adl(&self, event: &Value) -> bool {
        self.trades().any(|(_, r)| {
            r["metadata"]["onlyalpha_reduction"] == "ADL"
                && r["metadata"]["adl_event_id"] == event["id"]
        })
    }

    pub(crate) fn pending_reduction(&self) -> Result<Option<ForcedReduction>, Error> {
        let Some(policy) = model(&self.config) else {
            return Ok(None);
        };
        let state = &self.meta["perpetual"];
        let Some(key) = state["latest_mark"].as_str() else {
            return Ok(None);
        };
        let mark = &state["marks"][key];
        let adl = policy["adl_events"]
            .as_array()
            .expect("validated model")
            .iter()
            .find(|event| event["mark_fact_id"] == key && !self.applied_adl(event));
        let invalid = || err("EXECUTION_ADL_POSITION");
        let position = match self
            .position
            .account(text(&self.config["perpetual"]["instrument"])?)
        {
            Ok(p) if !nonnegative(&p["quantity"])?.is_zero() => p,
            Err(e) if e.0 != "POSITION_NOT_FOUND" => return Err(Error(e.0)),
            _ if adl.is_some() => return Err(invalid()),
            _ => return Ok(None),
        };
        let breach = liquidation(&self.account.snapshot())?;
        if !breach && adl.is_none() {
            return Ok(None);
        }
        if !self.funding_cut()?.contains(mark) {
            return Err(err("EXECUTION_REDUCTION_MARK_UNAVAILABLE"));
        }
        let side = position["position_side"].as_str().unwrap_or("LONG");
        let full = nonnegative(&position["quantity"])?;
        let opening = self.opening_trade(&full)?;
        let mut metadata = BTreeMap::from([
            ("mark_fact_id".to_owned(), key.to_owned()),
            ("opening_trade".to_owned(), opening.to_owned()),
        ]);
        let (kind, quantity) = if let Some(event) = adl {
            let amount = nonnegative(&event["quantity"])?;
            // 同帧存在互斥的外生指令和全平义务时，没有顺序证据就不能任选其一。
            if breach
                || event["position_side"] != side
                || event["opening_trade"] != opening
                || amount > full
            {
                return Err(invalid());
            }
            metadata.insert("adl_event_id".into(), id(&event["id"])?.into());
            ("ADL", amount)
        } else {
            ("LIQUIDATION", full)
        };
        metadata.insert("onlyalpha_reduction".into(), kind.into());
        Ok(Some(ForcedReduction {
            side: side.into(),
            quantity: quantity.normalized().to_plain_string(),
            price: text(&mark["value"]["value"])?.into(),
            price_precision: u8::try_from(uint(&mark["value"]["precision"])?)
                .map_err(|_| err("EXECUTION_INSTRUMENT_PRECISION"))?,
            metadata,
        }))
    }

    fn reduction_time(&self, expected: &ForcedReduction) -> Result<u64, Error> {
        let state = &self.meta["perpetual"];
        let raw = &state["marks"][&expected.metadata["mark_fact_id"]];
        let mark = crate::perpetual::mark_fact(&self.config, raw)?;
        let mut visible = crate::perpetual::nanos(*mark.ts_init())?;
        for group in ["funding", "broker_facts"] {
            for item in state[group]
                .as_object()
                .ok_or_else(|| err("EXECUTION_REDUCTION_TIME"))?
                .values()
            {
                visible = visible.max(uint(&item["applied_at"])?);
            }
        }
        Ok(visible)
    }

    pub(crate) fn verify_reduction_cancel(&self, input: &Value) -> Result<(), Error> {
        let payload = &input["payload"];
        let request = id(&payload["request_id"])?;
        let forced = payload["reason"] == "FORCED_REDUCTION";
        if forced || request.starts_with("SYSTEM-CANCEL-") {
            let invalid = || err("EXECUTION_REDUCTION_CANCEL");
            let expected = self.pending_reduction()?.ok_or_else(invalid)?;
            if !forced
                || request != format!("SYSTEM-CANCEL-{}", uint(&input["runtime_sequence"])?)
                || uint(&input["time"])? != self.reduction_time(&expected)?
            {
                return Err(invalid());
            }
        }
        Ok(())
    }

    pub(crate) fn verify_reduction_admission(&self, input: &Value) -> Result<(), Error> {
        let request = &input["payload"]["request"];
        let system = system_request(request);
        let invalid = || err("EXECUTION_REDUCTION_ADMISSION");
        let Some(expected) = self.pending_reduction()? else {
            return if system { Err(invalid()) } else { Ok(()) };
        };
        let intent = &request["execution_intent"];
        let source = format!("SYSTEM-REDUCE-{}", uint(&input["runtime_sequence"])?);
        if !system
            || uint(&input["time"])? != self.reduction_time(&expected)?
            || input["source_ref"] != source
            || request["request_id"]["value"] != source
            || request["metadata"] != json!(expected.metadata)
            || request["time_in_force"] != "GTC"
            || intent["position_effect"] != "CLOSE"
            || intent["exposure_constraint"] != "REDUCE_ONLY"
            || intent["position_side"] != expected.side
            || request["price"]["precision"] != expected.price_precision
            || dec(&request["price"]["value"])? != dec(&json!(expected.price))?
            || dec(&request["quantity"]["value"])? != dec(&json!(expected.quantity))?
            || !self.order.open(text(&input["cluster"])?).is_empty()
        {
            return Err(invalid());
        }
        Ok(())
    }

    pub(crate) fn verify_reduction_receipt(
        &self,
        input: &Value,
        request: &Value,
    ) -> Result<(), Error> {
        if !system_request(request) {
            return Ok(());
        }
        let order = id(&input["payload"]["order"])?;
        let at = &self.meta["orders"][order]["fee_binding_time"];
        let record = &input["payload"]["broker"]["record"];
        let fill = &record["payload"]["fill"];
        if input["time"] != *at
            || record["ts_event"] != *at
            || record["ts_init"] != *at
            || input["op"] == "TERMINAL"
            || (input["op"] == "FILL"
                && (fill["liquidity_side"] != "TAKER"
                    || fill["quantity"] != request["quantity"]
                    || fill["price"] != request["price"]
                    || fill["reference_price"] != request["price"]
                    || fill["ts_init"]["unix_nanos"] != *at
                    || fill["ts_event"]["unix_nanos"] != *at))
        {
            return Err(err("EXECUTION_REDUCTION_RECEIPT"));
        }
        Ok(())
    }

    pub(crate) fn verify_reductions_complete(&self) -> Result<(), Error> {
        if let Some(policy) = model(&self.config)
            && (self.pending_reduction()?.is_some()
                || policy["adl_events"]
                    .as_array()
                    .expect("validated model")
                    .iter()
                    .any(|e| !self.applied_adl(e)))
        {
            return Err(err("EXECUTION_REDUCTION_INCOMPLETE"));
        }
        Ok(())
    }

    pub(crate) fn check_reduction_frame(
        &self,
        previous: Option<u64>,
        now: u64,
    ) -> Result<(), Error> {
        if let Some(last) = previous
            && (now < last || (now != last && self.pending_reduction()?.is_some()))
        {
            return Err(err("EXECUTION_REDUCTION_INCOMPLETE"));
        }
        Ok(())
    }

    /// 必须覆盖截至本帧的全部应结槽，不可借用未来才到的费率。
    pub(crate) fn verify_reduction_funding(
        &self,
        input: &Value,
        first_open: Option<u64>,
    ) -> Result<(), Error> {
        if !(input["op"] == "ADMIT" && system_request(&input["payload"]["request"])
            || input["op"] == "CANCEL" && input["payload"]["reason"] == "FORCED_REDUCTION")
        {
            return Ok(());
        }
        let terms = &self.config["perpetual"];
        let replay = terms
            .get("funding_replay")
            .map(FundingReplay::from_record)
            .transpose()?;
        let schedule = FundingSchedule::from_record(&terms["funding_schedule"])?;
        let Some(mut cursor) = replay.as_ref().map(|r| r.sample().start).or(first_open) else {
            // 非显式样本的首柱开盘由 Runtime 掌握，冷读时由原场所记录独立给出。
            return Ok(());
        };
        let at = uint(&input["time"])?;
        let next_slot = |start| match &replay {
            Some(window) => window.next_slot(start),
            None => schedule.next_at_or_after(start),
        };
        while let Some(slot) = next_slot(cursor).filter(|slot| *slot <= at) {
            let key = OnlyTimestamp::from_unix_nanos(slot.into())
                .to_datetime_exact()?
                .to_string();
            if self.meta["perpetual"]["boundaries"].get(&key).is_none() {
                return Err(err("EXECUTION_REDUCTION_FUNDING_UNRESOLVED"));
            }
            let Some(next) = slot.checked_add(1) else {
                break;
            };
            cursor = next;
        }
        Ok(())
    }

    /// 沿已核实的原输入前缀复算每个可见帧，防止漏掉短时穿越维持要求的场景。
    pub(crate) fn replay_reductions(
        &self,
        inputs: &[&Value],
        first_open: u64,
    ) -> Result<(), Error> {
        let mut prefix = self.transcript_genesis()?;
        let mut previous = None;
        for input in inputs {
            let now = uint(&input["time"])?;
            prefix.check_reduction_frame(previous, now)?;
            prefix.verify_reduction_funding(input, Some(first_open))?;
            prefix.apply_operation(input)?;
            previous = Some(now);
        }
        prefix.verify_reductions_complete()
    }
}
