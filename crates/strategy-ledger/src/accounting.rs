use crate::model::*;
use bigdecimal::Zero;
use serde_json::{Value, json};
use std::sync::Arc;

pub fn realized_rounding_delta(
    perpetual: bool,
    buy: bool,
    cost_delta: &Decimal,
    notional: &Decimal,
    realized_delta: &Decimal,
) -> Decimal {
    if perpetual {
        Decimal::zero()
    } else if buy {
        cost_delta - notional
    } else {
        notional + cost_delta - realized_delta
    }
}

impl Ledger {
    pub(crate) fn entry(
        &mut self,
        kind: &str,
        amount: Decimal,
        affects: bool,
        input: &Value,
        sequence: u64,
        p: u8,
    ) {
        self.entries.push(Arc::new(json!({"kind":kind,"amount":formatted(&amount,p),"affects_cash":affects,"sequence":sequence,"source":input})));
    }
    pub(crate) fn trade(&mut self, p: &Value, precision: u8, sequence: u64) -> Result<(), Error> {
        let inst = instrument(&p["instrument"])?;
        let existing = self
            .lines
            .get(&inst)
            .map(|l| l.allocation.clone())
            .unwrap_or_else(Allocation::empty);
        if p["before"] != existing.record(precision) {
            return Err(err("LEDGER_ALLOCATION_BEFORE_CONFLICT"));
        }
        let a = &p["after"];
        let quantity = decimal(&a["quantity"])?;
        let cost = analytical(&a["cost"])?;
        let realized = analytical(&a["realized"])?;
        let version = uint(&a["version"])?;
        let cycle = uint(&a["cycle"])?;
        let identity = id(&a["identity"])?.to_owned();
        let realized_exact = analytical(&a["realized_exact"])?;
        let short = a["position_side"] == "SHORT";
        let new_cycle = cycle != existing.cycle;
        if new_cycle {
            if existing.quantity != Decimal::zero()
                || existing.cycle.checked_add(1) != Some(cycle)
                || existing.identity.as_ref() == Some(&identity)
                || version != 1
                || realized != Decimal::zero()
                || realized_exact != Decimal::zero()
            {
                return Err(err("LEDGER_ALLOCATION_CYCLE"));
            }
        } else if existing.identity.as_ref() != Some(&identity)
            || version <= existing.version
            || existing.short != short
        {
            return Err(err("LEDGER_ALLOCATION_VERSION_OR_IDENTITY"));
        }
        let notional = nonnegative(&p["notional"], precision)?;
        let charges = nonnegative(&p["charges"], precision)?;
        let rebates = nonnegative(&p["rebates"], precision)?;
        let fee = &charges - &rebates;
        let rd = if new_cycle {
            Decimal::zero()
        } else {
            &realized - &existing.realized
        };
        let buy = text(&p["side"])? == "BUY";
        let multiplier = positive(&p["multiplier"])?;
        let perpetual = self.funding.is_some();
        if short && !perpetual {
            return Err(err("LEDGER_ALLOCATION_POSITION_SIDE"));
        }
        let opening = buy != short;
        let cost_factor = if perpetual {
            multiplier.clone()
        } else {
            Decimal::from(1)
        };
        let principal = if perpetual {
            Decimal::zero()
        } else {
            notional.clone()
        };
        if opening {
            if quantity <= existing.quantity
                || cost <= existing.cost
                || ((&cost - &existing.cost) * &cost_factor)
                    .with_scale_round(i64::from(precision), bigdecimal::RoundingMode::HalfEven)
                    != notional
                || rd != Decimal::zero()
                || (!new_cycle && realized_exact != existing.realized_exact)
            {
                return Err(err("LEDGER_BUY_ALLOCATION_RELATION"));
            }
            let rid = text(&p["reservation"])?;
            let r = self
                .reservation(rid)
                .ok_or_else(|| err("LEDGER_RESERVATION_UNKNOWN"))?;
            let gross = &principal + &charges;
            let terminal = boolean(&p["terminal_fill"])?;
            if r.order != text(&p["order"])?
                || r.terminal_outcome.is_some()
                || (!perpetual
                    && (r.remaining.is_zero()
                        || gross > r.remaining
                        || (!terminal && gross == r.remaining)))
            {
                return Err(err("LEDGER_RESERVATION_SCOPE_OR_AMOUNT"));
            }
            let r = self.reservation_mut(rid)?;
            r.sent = true;
            let covered = gross.min(r.remaining.clone());
            r.consumed += &covered;
            r.remaining -= &covered;
            if terminal {
                let released = r.remaining.clone();
                r.released += &released;
                r.remaining = Decimal::zero();
                r.unknown = false;
                r.cancel_pending = false;
                r.terminal_outcome = Some("FILLED".into());
                if released > Decimal::zero() {
                    self.entry("RELEASE", released, false, p, sequence, precision);
                }
            }
            self.cash -= &principal + &fee;
        } else {
            let price_pnl = &realized_exact - &existing.realized_exact;
            let released_cost = (&existing.cost - &cost) * &cost_factor;
            let sale_notional = if short { -price_pnl } else { price_pnl } + released_cost;
            if !p["reservation"].is_null()
                || quantity >= existing.quantity
                || cost > existing.cost
                || new_cycle
                || sale_notional <= Decimal::zero()
                || sale_notional
                    .with_scale_round(i64::from(precision), bigdecimal::RoundingMode::HalfEven)
                    != notional
            {
                return Err(err("LEDGER_SELL_ALLOCATION_RELATION"));
            }
            self.cash += if perpetual { &rd } else { &notional } - &fee;
        }
        self.rounding_residual +=
            realized_rounding_delta(perpetual, buy, &(&cost - &existing.cost), &notional, &rd);
        self.realized += &rd;
        self.fees += &fee;
        self.trade_sequence = Some(uint(&p["source_sequence"])?);
        self.economic_version += 1;
        let mark = positive(&p["mark"])?;
        if self
            .lines
            .get(&inst)
            .is_some_and(|l| l.multiplier != multiplier)
        {
            return Err(err("LEDGER_MULTIPLIER_CONFLICT"));
        }
        let market = (&quantity * &mark * &multiplier)
            .with_scale_round(i64::from(precision), bigdecimal::RoundingMode::HalfEven);
        let unrealized = if perpetual {
            let price_pnl = (&quantity * &mark - &cost) * &multiplier;
            if short { -price_pnl } else { price_pnl }
        } else {
            &market - &cost * &cost_factor
        };
        let market = if perpetual {
            unrealized.with_scale_round(i64::from(precision), bigdecimal::RoundingMode::HalfEven)
        } else {
            market
        };
        self.lines.insert(
            inst,
            Line {
                allocation: Allocation {
                    identity: Some(identity),
                    short,
                    cycle,
                    realized_exact,
                    quantity,
                    cost,
                    realized,
                    version,
                    evidence: text(&p["allocation_evidence"])?.into(),
                },
                mark,
                multiplier,
                market,
                unrealized,
            },
        );
        if !perpetual {
            self.entry(
                if buy {
                    "BUY_SETTLEMENT"
                } else {
                    "SELL_SETTLEMENT"
                },
                if buy { -notional } else { notional },
                true,
                p,
                sequence,
                precision,
            );
        } else if !opening && !rd.is_zero() {
            self.entry("REALIZED_PNL", rd, true, p, sequence, precision);
        }
        if let Some(charges_in_currency) = p.get("spot_fees") {
            self.fee_entries.push(Arc::new(json!({"fee_instruction":p["fee_instruction"],"trade":p["trade"],
                "order":p["order"],"charges":formatted(&charges,precision),"rebates":formatted(&rebates,precision),
                "asset_fees":charges_in_currency,"settlement":p["spot_settlement"]})));
        } else if fee != Decimal::zero() || charges != Decimal::zero() || rebates != Decimal::zero()
        {
            self.fee_entries.push(Arc::new(json!({"fee_instruction":p["fee_instruction"],"trade":p["trade"],"order":p["order"],"charges":formatted(&charges,precision),"rebates":formatted(&rebates,precision)})));
        }
        if fee != Decimal::zero() || charges != Decimal::zero() || rebates != Decimal::zero() {
            self.entry("FEE", -fee, true, p, sequence, precision);
        }
        Ok(())
    }
}
