use crate::{Manager, model::*};
use bigdecimal::Zero;
use serde_json::Value;
use std::sync::Arc;

impl State {
    pub(crate) fn reservation(&self, id: &str) -> Option<&Reservation> {
        self.reservations
            .get(id)
            .or_else(|| self.terminal_reservations.get(id))
    }

    // 仅由 checkpoint6 私有候选在 validate 核对本笔及全部活动预留的守恒后调用。
    pub(crate) fn archive_terminal_reservation(&mut self, id: &str) -> Result<(), Error> {
        let r = self
            .reservations
            .get(id)
            .ok_or_else(|| err("ACCOUNT_RESERVATION_UNKNOWN"))?;
        if r.terminal_outcome.is_none() || r.unknown || r.cancel_pending || !r.remaining.is_zero() {
            return Ok(());
        }
        let (key, row) = self
            .reservations
            .remove_entry(id)
            .ok_or_else(|| err("ACCOUNT_RESERVATION_UNKNOWN"))?;
        Arc::make_mut(&mut self.terminal_reservations).bind(key, row)?;
        Ok(())
    }
}

impl Manager {
    pub(crate) fn reserve(&mut self, p: &Value) -> Result<(), Error> {
        let amount = nonnegative(&p["amount"], self.precision)?;
        let rid = id(&p["reservation"])?;
        let order = id(&p["order"])?;
        if !self.state.flags.is_empty()
            || (self.config["account_type"] != "LINEAR_PERPETUAL" && amount.is_zero())
            || amount > self.state.withdrawable()
        {
            return Err(err("ACCOUNT_RESERVE_BLOCKED_OR_INSUFFICIENT"));
        }
        let known_order = if self.checkpoint_version == 6 {
            self.state.reservation_orders.get(&order).is_some()
        } else {
            self.state.reservations.values().any(|r| r.order == order)
        };
        if self.state.reservation(&rid).is_some() || known_order {
            return Err(err("ACCOUNT_RESERVATION_ORDER_CONFLICT"));
        }
        if self.checkpoint_version == 6 {
            Arc::make_mut(&mut self.state.reservation_orders).bind(order.clone(), rid.clone())?;
        }
        self.state.reservations.insert(
            rid,
            Reservation {
                order,
                original: amount.clone(),
                consumed: Decimal::zero(),
                remaining: amount,
                released: Decimal::zero(),
                sent: false,
                acknowledged: false,
                unknown: false,
                cancel_pending: false,
                terminal_outcome: None,
            },
        );
        Ok(())
    }
    pub(crate) fn stage(&mut self, p: &Value) -> Result<(), Error> {
        let id = text(&p["reservation"])?;
        let Some(r) = self.state.reservations.get_mut(id) else {
            return Err(err(if self.state.terminal_reservations.get(id).is_some() {
                "ACCOUNT_RESERVATION_TERMINAL"
            } else {
                "ACCOUNT_RESERVATION_UNKNOWN"
            }));
        };
        if r.terminal_outcome.is_some()
            || (self.config["account_type"] != "LINEAR_PERPETUAL" && r.remaining.is_zero())
        {
            return Err(err("ACCOUNT_RESERVATION_TERMINAL"));
        }
        match text(&p["stage"])? {
            "SENT_TO_BROKER" => {
                if r.sent {
                    return Err(err("ACCOUNT_STAGE_REGRESSION"));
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
                    return Err(err("ACCOUNT_CANCEL_BEFORE_SEND"));
                }
                r.cancel_pending = true;
            }
            _ => return Err(err("ACCOUNT_STAGE_INVALID")),
        }
        Ok(())
    }
    pub(crate) fn release(&mut self, p: &Value) -> Result<Status, Error> {
        let id = text(&p["reservation"])?;
        let r = self
            .state
            .reservation(id)
            .ok_or_else(|| err("ACCOUNT_RESERVATION_UNKNOWN"))?;
        let observed = text(&p["outcome"])?;
        if let Some(terminal) = &r.terminal_outcome {
            return if terminal == observed {
                Ok(Status::Duplicate)
            } else {
                Err(err("ACCOUNT_TERMINAL_OUTCOME_CONFLICT"))
            };
        }
        let r = self
            .state
            .reservations
            .get_mut(id)
            .ok_or_else(|| err("ACCOUNT_RESERVATION_UNKNOWN"))?;
        match observed {
            "UNKNOWN" => {
                r.sent = true;
                r.unknown = true;
                r.cancel_pending = true;
            }
            "NOT_SENT" => {
                if r.sent {
                    return Err(err("ACCOUNT_RELEASE_OUTCOME_UNPROVEN"));
                }
                r.released += &r.remaining;
                r.remaining = Decimal::zero();
            }
            "CANCELLED" | "REJECTED" | "EXPIRED" | "FAILED" => {
                r.released += &r.remaining;
                r.remaining = Decimal::zero();
                r.unknown = false;
                r.cancel_pending = false;
            }
            _ => return Err(err("ACCOUNT_RELEASE_OUTCOME_INVALID")),
        }
        if r.remaining == Decimal::zero() && observed != "UNKNOWN" {
            r.terminal_outcome = Some(observed.into());
        }
        Ok(Status::Applied)
    }
    pub(crate) fn consume(&mut self, p: &Value, debit: &Decimal) -> Result<(), Error> {
        let id = text(&p["reservation"])?;
        let r = self
            .state
            .reservation(id)
            .ok_or_else(|| err("ACCOUNT_BUY_REQUIRES_RESERVATION"))?;
        let perpetual = self.config["account_type"] == "LINEAR_PERPETUAL";
        if text(&p["order"])? != r.order
            || r.terminal_outcome.is_some()
            || (!perpetual && r.remaining.is_zero())
        {
            return Err(err("ACCOUNT_RESERVATION_SCOPE_OR_TERMINAL"));
        }
        if !perpetual
            && (debit > &r.remaining || (!boolean(&p["terminal_fill"])? && debit == &r.remaining))
        {
            return Err(err("ACCOUNT_RESERVATION_INSUFFICIENT"));
        }
        let r = self
            .state
            .reservations
            .get_mut(id)
            .ok_or_else(|| err("ACCOUNT_BUY_REQUIRES_RESERVATION"))?;
        // An observed Fill proves submission even when the send callback has not arrived.
        r.sent = true;
        let covered = debit.min(&r.remaining).clone();
        r.remaining -= &covered;
        r.consumed += covered;
        if boolean(&p["terminal_fill"])? {
            r.released += &r.remaining;
            r.remaining = Decimal::zero();
            r.unknown = false;
            r.cancel_pending = false;
            r.terminal_outcome = Some("FILLED".into());
        }
        Ok(())
    }
}
