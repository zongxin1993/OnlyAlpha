use crate::{Manager, manager::history_error, model::*};
use bigdecimal::Zero;
use onlyalpha_domain::execution_history::ReceiptIndex;
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// 通用模式保留原表。有限现金模式只把已确认的终态移入不可变索引。
#[derive(Clone, Default)]
pub(crate) struct Reservations {
    mutable: BTreeMap<String, Hold>,
    terminal: ReceiptIndex<String, Hold>,
}

impl Reservations {
    pub(crate) fn len(&self) -> usize {
        self.mutable.len() + self.terminal.len()
    }

    pub(crate) fn get(&self, order: &str) -> Option<&Hold> {
        self.mutable.get(order).or_else(|| self.terminal.get(order))
    }

    pub(crate) fn active(&self) -> impl Iterator<Item = &Hold> {
        self.mutable.values().filter(|hold| hold.state == "ACTIVE")
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = (&String, &Hold)> {
        self.mutable.iter().chain(self.terminal.iter())
    }
}

impl Manager {
    pub(crate) fn reserve(&mut self, cluster: &str, v: &Value) -> Result<bool, Error> {
        let r = row(v, &["request_id", "order"])?;
        let request = id(&r["request_id"])?;
        let order = id(&r["order"])?;
        let k = key(cluster, &request);
        if let Some(existing) = self.request_orders.get(&k) {
            if existing == &order {
                let hold = self
                    .reservations
                    .get(existing)
                    .ok_or_else(|| err("RISK_ORDER_RELATION_MISSING"))?;
                if hold.cluster == cluster && hold.request == request {
                    return Ok(true);
                }
            }
            return Err(err("RISK_ORDER_REQUEST_CONFLICT"));
        }
        let d = self
            .decisions
            .get(&k)
            .ok_or_else(|| err("RISK_ACCEPTANCE_REQUIRED"))?;
        if d["outcome"] != "ACCEPT" || uint(&d["admission_epoch"])? != self.epoch {
            return Err(err("RISK_ACCEPTANCE_STALE_OR_DENIED"));
        }
        if self.reservations.get(&order).is_some() {
            return Err(err("RISK_ORDER_REQUEST_CONFLICT"));
        }
        let r = &self
            .request_inputs
            .get(&k)
            .expect("decision has an accepted request")["request"];
        let q = (!r["quantity"].is_null())
            .then(|| dec(&r["quantity"], 18))
            .transpose()?;
        let n = dec(&r["notional"], self.precision)?;
        let increasing = r["effect"] == "OPEN";
        let fee = if increasing {
            dec(&r["fee"], self.precision)?
        } else {
            Decimal::zero()
        };
        let cash_requirement = if increasing {
            dec(&r["cash_requirement"], self.precision)?
        } else {
            Decimal::zero()
        };
        let hold = Hold {
            cluster: cluster.into(),
            request: request.clone(),
            instrument: instrument(&r["instrument"])?,
            side: id(&r["side"])?,
            position_side: id(&r["position_side"])?,
            position_mode: id(&r["position_mode"])?,
            increasing,
            quantity: q,
            notional: n,
            fee,
            cash_requirement,
            consumed_quantity: Decimal::zero(),
            consumed_notional: Decimal::zero(),
            released_quantity: Decimal::zero(),
            released_notional: Decimal::zero(),
            state: "ACTIVE".into(),
            sent: false,
            unknown: false,
            acknowledged: false,
            cancel_pending: false,
            terminal: None,
        };
        self.request_orders
            .bind(k, order.clone())
            .map_err(history_error)?;
        self.reservations.mutable.insert(order, hold);
        self.advance_epoch()?;
        Ok(false)
    }
    pub(crate) fn transition(
        &mut self,
        cluster: &str,
        op: &str,
        v: &Value,
        n: u64,
    ) -> Result<bool, Error> {
        let fields: &[&str] = match op {
            "STAGE" => &["order", "stage"],
            "FILL" => &[
                "order",
                "trade",
                "source_ref",
                "quantity",
                "notional",
                "final_fill",
            ],
            "TERMINAL" => &["order", "outcome", "source_ref"],
            _ => return Err(err("RISK_OPERATION_UNKNOWN")),
        };
        let r = row(v, fields)?;
        let order = id(&r["order"])?;
        let hold = self
            .reservations
            .get(&order)
            .ok_or_else(|| err("RISK_RESERVATION_MISSING"))?;
        if hold.cluster != cluster {
            return Err(err("RISK_HOLD_OWNER_CONFLICT"));
        }
        let h = hash(&json!({"cluster":cluster,"op":op,"payload":v}));
        let mut aliases = vec![];
        if op == "FILL" {
            aliases.push(key("trade", &id(&r["trade"])?));
            aliases.push(key("fill_source", &id(&r["source_ref"])?));
        } else if op == "TERMINAL" {
            aliases.push(key("terminal_source", &id(&r["source_ref"])?));
        } else {
            aliases.push(key(
                "stage",
                &onlyalpha_json::compact_text(&json!([order, id(&r["stage"])?])),
            ));
        }
        if aliases.iter().any(|k| self.aliases.get(k).is_some()) {
            if aliases.iter().all(|k| self.aliases.get(k) == Some(&h)) {
                return Ok(true);
            }
            return Err(err("RISK_FACT_ID_CONFLICT"));
        }
        if hold.state != "ACTIVE" {
            return Err(err("RISK_HOLD_TERMINAL"));
        }
        let hold = self
            .reservations
            .mutable
            .get_mut(&order)
            .ok_or_else(|| err("RISK_RESERVATION_MISSING"))?;
        match op {
            "STAGE" => match text(&r["stage"])? {
                "SENT" => hold.sent = true,
                "UNKNOWN" => {
                    hold.sent = true;
                    hold.unknown = true;
                }
                "ACKNOWLEDGED" => {
                    hold.sent = true;
                    hold.acknowledged = true;
                    hold.unknown = false;
                }
                "CANCEL_PENDING" => {
                    hold.sent = true;
                    hold.cancel_pending = true;
                }
                _ => return Err(err("RISK_STAGE_INVALID")),
            },
            "FILL" => {
                let quantity = dec(&r["quantity"], 18)?;
                let notional = dec(&r["notional"], self.precision)?;
                let final_fill = boolean(&r["final_fill"])?;
                let remaining_notional = hold.remaining_notional();
                let invalid_amount = match hold.remaining_quantity() {
                    Some(remaining) => {
                        quantity > remaining || final_fill != (quantity == remaining)
                    }
                    None => {
                        notional <= Decimal::zero()
                            || final_fill != (notional == remaining_notional)
                    }
                };
                if quantity <= Decimal::zero()
                    || invalid_amount
                    || (hold.increasing && notional > remaining_notional)
                {
                    return Err(err("RISK_FILL_CONSERVATION_OR_TERMINAL"));
                }
                hold.sent = true;
                hold.consumed_quantity += quantity;
                hold.consumed_notional += notional.min(remaining_notional);
                if final_fill {
                    hold.released_notional = hold.remaining_notional();
                    hold.state = "CONSUMED".into();
                    hold.terminal = Some("FILLED".into());
                }
                self.watermark = n;
            }
            "TERMINAL" => {
                let outcome = text(&r["outcome"])?;
                if !(matches!(
                    outcome,
                    "CANCELLED" | "REJECTED" | "FAILED" | "EXPIRED" | "NOT_SENT"
                ) || (outcome == "FILLED"
                    && hold.quantity.is_none()
                    && !hold.consumed_quantity.is_zero()))
                {
                    return Err(err("RISK_TERMINAL_OUTCOME_INVALID"));
                }
                if outcome == "NOT_SENT" && hold.sent {
                    return Err(err("RISK_SENT_NOT_ABSENCE"));
                }
                hold.released_quantity = hold.remaining_quantity().unwrap_or_default();
                hold.released_notional = hold.remaining_notional();
                hold.state = if outcome == "FILLED" {
                    "CONSUMED"
                } else {
                    "RELEASED"
                }
                .into();
                hold.terminal = Some(outcome.into());
                self.watermark = n;
            }
            _ => return Err(err("RISK_OPERATION_UNKNOWN")),
        }
        // 别名和订单关系仍指向完整原件，重送先核对身份，再判终态。
        if self.journal.is_segmented() && hold.terminal.is_some() {
            let (order, hold) = self
                .reservations
                .mutable
                .remove_entry(&order)
                .ok_or_else(|| err("RISK_RESERVATION_MISSING"))?;
            self.reservations
                .terminal
                .bind(order, hold)
                .map_err(history_error)?;
        }
        for k in aliases {
            self.aliases.bind(k, h.clone()).map_err(history_error)?;
        }
        self.advance_epoch()?;
        Ok(false)
    }
}
