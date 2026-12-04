use super::{Result, TradingEngine, boundary, error};
use onlyalpha_calculation::factor_expr::BoundFactorGroup;
use onlyalpha_domain::{base::OnlyDomainModel, time::OnlyTimestamp};
use onlyalpha_execution::digest;
use serde_json::{Value, json};

/// 行情截面计数及最后一根行情的精确事件时间。未消费行情时使用零和空时间。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TradingCheckpointPosition {
    pub events: u64,
    pub timestamp: Option<OnlyTimestamp>,
}

fn record_digest(record: &Value) -> String {
    digest(&onlyalpha_json::compact_bytes(record))
}

impl TradingEngine {
    /// 恢复所需的最小内核状态，包括标的、因子身份与状态以及最后一根行情的位置。
    /// 已绑定因子组的检查点额外携带组指纹。账户与外部事实由执行端口恢复和对账。
    pub fn checkpoint(&self) -> Result<Value> {
        if self.recovery_only {
            return Err(error("TRADING_SUBMISSION_RECOVERY_REQUIRED"));
        }
        if self.pending.is_some() {
            return Err(error("TRADING_CHECKPOINT_DISPATCH_PENDING"));
        }
        let mut record = json!({
            "schema_version": 1,
            "instruments": self.instruments.iter().map(ToString::to_string).collect::<Vec<_>>(),
            "timestamp": self.timestamp.as_ref().map(OnlyDomainModel::to_record),
            "events": self.events(),
            "factors": self.factors.iter().map(|factor| json!({
                "name": factor.name,
                "fingerprint": factor.expr.fingerprint(),
                "layout": factor.executor.layout(),
                "state": factor.executor.state_record(),
            })).collect::<Vec<_>>(),
        });
        if let Some(group) = &self.factor_group {
            record["factor_group"] = json!(group);
        }
        if let Some((binding, universe)) = &self.portfolio {
            let member = self
                .timestamp
                .as_ref()
                .map(|at| universe.resolve(at))
                .transpose()?
                .flatten();
            record["portfolio"] = json!({
                "binding": binding,
                "last_membership": member.as_ref().map(|cut| cut.proof_fingerprint()),
            });
        }
        Ok(record)
    }

    pub fn checkpoint_position(&self) -> TradingCheckpointPosition {
        TradingCheckpointPosition {
            events: self.events,
            timestamp: self.timestamp.clone(),
        }
    }

    /// 同时导出原始检查点和覆盖整批记录的 SHA-256，供宿主独立留存恢复证据。
    pub fn group_checkpoint(&self) -> Result<(Value, String)> {
        if self.factor_group.is_none() {
            return Err(error("TRADING_CHECKPOINT_GROUP_BINDING"));
        }
        let record = self.checkpoint()?;
        let digest = record_digest(&record);
        Ok((record, digest))
    }

    pub fn restore_checkpoint(&mut self, record: &Value) -> Result<()> {
        if self.portfolio.is_some() || record.get("portfolio").is_some() {
            return Err(error("TRADING_CHECKPOINT_PORTFOLIO_EVIDENCE_REQUIRED"));
        }
        if self.factor_group.is_some() || record.get("factor_group").is_some() {
            return Err(error("TRADING_CHECKPOINT_GROUP_EVIDENCE_REQUIRED"));
        }
        self.restore_checkpoint_record(record, None)
    }

    /// 核对由宿主独立留存的冻结组、精确位置和原始摘要后，恢复整批因子状态。
    /// 候选记录可以来自待验证的存储，三个预期值必须来自该位置的可信宿主证据。
    pub fn restore_group_checkpoint(
        &mut self,
        record: &Value,
        expected_group: &BoundFactorGroup,
        expected_position: &TradingCheckpointPosition,
        trusted_digest: &str,
    ) -> Result<()> {
        let expected = Some(expected_group.fingerprint());
        if self.factor_group.as_deref() != expected
            || record.get("factor_group").and_then(Value::as_str) != expected
        {
            return Err(error("TRADING_CHECKPOINT_GROUP_BINDING"));
        }
        if record_digest(record) != trusted_digest {
            return Err(error("TRADING_CHECKPOINT_GROUP_DIGEST"));
        }
        self.restore_checkpoint_record(record, Some(expected_position))
    }

    pub(super) fn restore_checkpoint_record(
        &mut self,
        record: &Value,
        expected_position: Option<&TradingCheckpointPosition>,
    ) -> Result<()> {
        if self.recovery_only {
            return Err(error("TRADING_SUBMISSION_RECOVERY_REQUIRED"));
        }
        if self.pending.is_some() {
            return Err(error("TRADING_CHECKPOINT_DISPATCH_PENDING"));
        }
        if record["schema_version"] != 1 {
            return Err(error("TRADING_CHECKPOINT_INVALID"));
        }
        let factors = record["factors"]
            .as_array()
            .filter(|items| items.len() == self.factors.len())
            .ok_or_else(|| error("TRADING_CHECKPOINT_INVALID"))?;
        let instruments = record["instruments"]
            .as_array()
            .filter(|items| items.len() == self.instruments.len())
            .ok_or_else(|| error("TRADING_CHECKPOINT_INVALID"))?;
        for (stored, declared) in instruments.iter().zip(&self.instruments) {
            if stored.as_str() != Some(declared.to_string().as_str()) {
                return Err(error("TRADING_CHECKPOINT_BINDING"));
            }
        }
        let events = record["events"]
            .as_u64()
            .ok_or_else(|| error("TRADING_CHECKPOINT_INVALID"))?;
        let timestamp = match (events, record.get("timestamp")) {
            (0, Some(Value::Null)) => None,
            (1.., Some(value)) if !value.is_null() => {
                Some(OnlyTimestamp::from_record(value).map_err(boundary)?)
            }
            _ => return Err(error("TRADING_CHECKPOINT_INVALID")),
        };
        let position = TradingCheckpointPosition { events, timestamp };
        if expected_position.is_some_and(|expected| expected != &position) {
            return Err(error("TRADING_CHECKPOINT_POSITION"));
        }
        match (&self.portfolio, record.get("portfolio")) {
            (None, None) => (),
            (Some((binding, universe)), Some(proof)) => {
                let cut = position
                    .timestamp
                    .as_ref()
                    .map(|at| universe.resolve(at))
                    .transpose()?
                    .flatten();
                if proof.as_object().is_none_or(|m| m.len() != 2)
                    || proof["binding"].as_str() != Some(binding.as_str())
                    || proof.get("last_membership")
                        != Some(&json!(cut.as_ref().map(|cut| cut.proof_fingerprint())))
                {
                    return Err(error("TRADING_CHECKPOINT_PORTFOLIO_BINDING"));
                }
            }
            _ => return Err(error("TRADING_CHECKPOINT_PORTFOLIO_BINDING")),
        };
        let mut restored = self.factors.clone();
        for (factor, stored) in restored.iter_mut().zip(factors) {
            if stored["name"].as_str() != Some(factor.name.as_str())
                || stored["fingerprint"].as_str() != Some(factor.expr.fingerprint())
                || stored["layout"].as_str() != Some(factor.executor.layout())
            {
                return Err(error("TRADING_CHECKPOINT_BINDING"));
            }
            factor.executor.restore_record(&stored["state"])?;
            if factor.executor.step_count() != events {
                return Err(error("TRADING_CHECKPOINT_BINDING"));
            }
        }
        self.factors = restored;
        self.timestamp = position.timestamp;
        self.events = events;
        Ok(())
    }
}
