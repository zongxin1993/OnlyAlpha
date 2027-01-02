//! Source-derived mark valuation. Position remains the only cost/quantity owner.
use crate::{Manager, model::*};
use bigdecimal::{RoundingMode, Zero};
use onlyalpha_domain::execution_history::{ReceiptIndex, TradeRelationMatch};
use onlyalpha_domain::{identifiers::OnlyInstrumentId, numeric::OnlyDecimal};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{Arc, OnceLock},
};

/// The value of a nonzero cash position under a validated Position valuation.
#[derive(Debug, PartialEq, Eq)]
pub struct CashPositionValue {
    pub instrument: OnlyInstrumentId,
    pub market_value: OnlyDecimal,
}

/// Only a live Position owner or complete canonical replay can produce this value.
/// The source checkpoint is evidence, not external producer authentication.
/// ```compile_fail
/// use onlyalpha_position::ValuationEffect;
/// let forged = ValuationEffect { input: serde_json::json!({}), result: serde_json::json!({"market_value":"999.00"}) };
/// ```
pub struct ValuationEffect {
    input: OnceLock<Value>,
    result: Value,
    source: ValuationSource,
}

// 本次估值仍逐项核验意图，只有导出原件时才展开不可变持仓与成交记录。
enum ValuationSource {
    Checkpoint {
        position: Arc<Value>,
        trades: Arc<Value>,
    },
    Prefix(Box<crate::PositionPrefix>),
}
impl ValuationEffect {
    pub fn record(&self) -> Value {
        let mut result = self.result.clone();
        result["trades"] = match &self.source {
            ValuationSource::Checkpoint { trades, .. } => trades.as_ref().clone(),
            ValuationSource::Prefix(prefix) => prefix.trade_records(),
        };
        result
    }
    /// 核对完整的成交关系。只有两边都未变的已核对页可复用，其余按键和值精确比较。
    pub fn finite_valuation_for(
        &self,
        trades: &ReceiptIndex<String, Value>,
        checked: &mut TradeRelationMatch,
    ) -> Option<&Value> {
        self.position_prefix()?
            .matches_trades(trades, checked)
            .then_some(&self.result)
    }
    fn build_input(&self) -> Value {
        let intent = &self.result["intent"];
        let mut input = json!({"schema_version":1});
        match &self.source {
            ValuationSource::Checkpoint { position, .. } => {
                input["position"] = position.as_ref().clone()
            }
            ValuationSource::Prefix(prefix) => {
                input["position_ref"] = prefix.reference(&intent["position_evidence"])
            }
        }
        input["intent"] = intent.clone();
        input
    }
    pub fn replay_input(&self) -> Value {
        self.input
            .get()
            .map_or_else(|| self.build_input(), Clone::clone)
    }
    /// 借用与 `replay_input` 完全相同的原件，供调用方逐项核对估值来源。
    pub fn replay_input_ref(&self) -> &Value {
        self.input.get_or_init(|| self.build_input())
    }
    /// checkpoint6 的精确原件。原估值格式不携带此字段。
    pub fn position_prefix(&self) -> Option<&crate::PositionPrefix> {
        match &self.source {
            ValuationSource::Prefix(prefix) => Some(prefix),
            ValuationSource::Checkpoint { .. } => None,
        }
    }
    pub fn rederive(proof: &Value) -> Result<Self, Error> {
        ValuationReplay::default().rederive(proof)
    }
}

/// 一次独立复演内最近一份已完整恢复的持仓。每轮复演从空状态开始。
#[derive(Clone, Default)]
pub struct ValuationReplay {
    owner: Option<Arc<Manager>>,
}
impl ValuationReplay {
    /// 完整原件相同才复用持仓。每次都按本条意图重新核验和估值。
    pub fn rederive(&mut self, proof: &Value) -> Result<ValuationEffect, Error> {
        row(proof, &["position", "intent"])?;
        let cp = &proof["position"];
        if let Some(owner) = &self.owner
            && owner.cached_checkpoint()?.record.as_ref() == cp
        {
            return owner.value(&proof["intent"]);
        }
        let mut owner = Manager::new(cp["config"].clone())?;
        owner.restore_record(cp, &hash(cp))?;
        let effect = owner.value(&proof["intent"])?;
        self.owner = Some(Arc::new(owner));
        Ok(effect)
    }
}
impl Manager {
    pub fn value(&self, intent: &Value) -> Result<ValuationEffect, Error> {
        if self.finite.is_some() {
            crate::finite::check_item(intent)?;
        }
        let (mut market, cost) = self.mark_position_values(intent, None)?;
        let source = if let Some(prefix) = &self.finite {
            ValuationSource::Prefix(Box::new(prefix.clone()))
        } else {
            let checkpoint = self.cached_checkpoint()?;
            let trades = &checkpoint.valuation_trades;
            if trades.get().is_none() {
                let _ = trades.set(Arc::new(self.trade_lineage()?.0));
            }
            ValuationSource::Checkpoint {
                position: Arc::clone(&checkpoint.record),
                trades: Arc::clone(trades.get().expect("validated position trades")),
            }
        };
        let unrealized = &market - &cost;
        if self.config["schema_version"] == 2 {
            market = unrealized
                .with_scale_round(i64::from(self.currency.precision()), RoundingMode::HalfEven);
        }
        let result = json!({"schema_version":1,"scope":self.config,"configuration":hash(&self.config),"intent":intent,"market_value":rounded(&market,self.currency.precision()),"unrealized_pnl":unrealized.normalized().to_plain_string()});
        Ok(ValuationEffect {
            input: OnceLock::new(),
            result,
            source,
        })
    }

    /// Read the marked value of each nonzero cash position using the same
    /// complete mark validation and per-position rounding as `value`.
    /// The caller must bind the valuation to an accepted source and cut.
    pub fn cash_position_values(&self, intent: &Value) -> Result<Vec<CashPositionValue>, Error> {
        if self.config["schema_version"] != 1 {
            return Err(err("POSITION_CASH_VALUATION_REQUIRED"));
        }
        let mut lines = Vec::with_capacity(self.state.accounts.len());
        self.mark_position_values(intent, Some(&mut lines))?;
        Ok(lines)
    }

    fn mark_position_values(
        &self,
        intent: &Value,
        mut cash_lines: Option<&mut Vec<CashPositionValue>>,
    ) -> Result<(Decimal, Decimal), Error> {
        row(
            intent,
            &[
                "valuation",
                "version",
                "economic_version",
                "position_evidence",
                "time",
                "marks",
            ],
        )?;
        id(&intent["valuation"])?;
        uint(&intent["economic_version"])?;
        if uint(&intent["version"])? == 0 {
            return Err(err("POSITION_VALUATION_VERSION"));
        }
        let at = time(&intent["time"])?;
        let evidence = self.checkpoint_fingerprint()?;
        if intent["position_evidence"] != evidence {
            return Err(err("POSITION_VALUATION_SOURCE"));
        }
        if self.state.sequence != 0 && at < self.state.now {
            return Err(err("POSITION_VALUATION_TIME"));
        }
        let rows = intent["marks"]
            .as_array()
            .filter(|a| a.len() <= 32)
            .ok_or_else(|| err("POSITION_VALUATION_MARKS"))?;
        let mut marks = BTreeMap::new();
        for m in rows {
            let perpetual = self.config["schema_version"] == 2;
            let mut keys = vec![
                "instrument",
                "mark",
                "source_ref",
                "family",
                "version",
                "time",
                "as_of_sequence",
            ];
            if perpetual {
                keys.push("precision");
            }
            row(m, &keys)?;
            let i = id(&m["instrument"])?;
            let spec = self.spec(&i)?;
            if perpetual {
                let value = positive(&m["mark"])?;
                let p = u8::try_from(uint(&m["precision"])?)
                    .map_err(|_| err("POSITION_MARK_PRECISION"))?;
                onlyalpha_domain::value::OnlyPrice::new(value.to_string().parse()?, p)?;
            } else {
                spec.price(&m["mark"])?;
            }
            id(&m["source_ref"])?;
            if m["family"]
                != if self.config["schema_version"] == 2 {
                    "MARK"
                } else {
                    "CLOSED_BAR"
                }
                || uint(&m["version"])? == 0
                || uint(&m["as_of_sequence"])? == 0
                || time(&m["time"])? > at
            {
                return Err(err("POSITION_VALUATION_MARK_PROOF"));
            }
            if marks.insert(i, m).is_some() {
                return Err(err("POSITION_VALUATION_DUPLICATE_MARK"));
            }
        }
        if marks.len() != self.state.accounts.len()
            || self.state.accounts.keys().any(|i| !marks.contains_key(i))
        {
            return Err(err("POSITION_VALUATION_INCOMPLETE"));
        }
        let mut market = Decimal::zero();
        let mut cost = Decimal::zero();
        for (i, b) in &self.state.accounts {
            let m = marks[i];
            // A mark older than a consumed economic fact cannot certify its valuation.
            if time(&m["time"])? < b.updated {
                return Err(err("POSITION_VALUATION_STALE_MARK"));
            }
            let spec = &self.instruments[i];
            let gross = &b.qty * decimal(&m["mark"])? * &spec.multiplier;
            let mv = if self.config["schema_version"] == 2 {
                gross
            } else {
                gross.with_scale_round(i64::from(self.currency.precision()), RoundingMode::HalfEven)
            };
            let c = &b.cost * &spec.multiplier;
            if let Some(lines) = cash_lines.as_deref_mut()
                && !b.qty.is_zero()
            {
                lines.push(CashPositionValue {
                    instrument: i.parse()?,
                    market_value: mv.to_plain_string().parse()?,
                });
            }
            if b.short {
                market -= &mv;
                cost -= &c;
            } else {
                market += &mv;
                cost += &c;
            }
        }
        Ok((market, cost))
    }
}
