use crate::{Manager, model::*};
use bigdecimal::Zero;
use onlyalpha_analytics::equity_change_rate;
use onlyalpha_domain::{execution_history::EconomicPages, time::OnlyTimestamp};
use serde_json::{Value, json};
use std::collections::BTreeSet;

/// Account-derived immutable performance. It is not a trading permission.
/// ```compile_fail
/// use onlyalpha_account::Performance;
/// let forged = Performance { value: serde_json::json!({}) };
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Performance {
    value: Value,
}
impl Performance {
    pub fn record(&self) -> Value {
        self.value.clone()
    }
    /// Transfer the complete, already derived performance to the result owner.
    pub fn into_record(self) -> Value {
        self.value
    }
    pub fn encode(&self) -> Result<Vec<u8>, Error> {
        Ok(onlyalpha_json::compact_bytes(&self.value))
    }
}
fn rate(equity: &Decimal, basis: &Decimal) -> Result<Option<String>, Error> {
    equity_change_rate(equity, basis)
        .map(|value| value.map(|value| value.to_plain_string()))
        .map_err(|error| Error(error.to_string()))
}

pub(crate) struct ReplayedCashChange {
    pub(crate) cash_delta: Decimal,
    pub(crate) before_equity: Decimal,
    pub(crate) before_quality_clear: bool,
}

pub(crate) struct PerformanceReplayStep<'a> {
    pub(crate) journal_sequence: usize,
    pub(crate) command: &'a Value,
    pub(crate) source_time: num_bigint::BigInt,
    pub(crate) status: Status,
    snapshot: Option<Value>,
    pub(crate) cash_change: Option<ReplayedCashChange>,
}
/// Pure Account drawdown projection with the same bounds and single final
/// half-even rounding as Account Performance. Non-positive peaks are undefined.
pub fn equity_drawdown(
    equity: &onlyalpha_domain::numeric::OnlyDecimal,
    high_water_mark: &onlyalpha_domain::numeric::OnlyDecimal,
) -> Result<Option<onlyalpha_domain::numeric::OnlyDecimal>, Error> {
    let equity = analytical(&json!(equity.to_string()))?;
    let peak = analytical(&json!(high_water_mark.to_string()))?;
    rate(&equity, &peak)?
        .map(|value| value.parse().map_err(Error::from))
        .transpose()
}
impl Manager {
    pub(crate) fn replay_performance(
        &self,
        candidate: &mut Self,
        initial_time: &OnlyTimestamp,
        mut visit: impl FnMut(&Self, Option<PerformanceReplayStep<'_>>) -> Result<(), Error>,
    ) -> Result<String, Error> {
        visit(candidate, None)?;
        let checkpoint = (self.checkpoint_version == 6)
            .then(|| self.checkpoint_record())
            .transpose()?;
        let mut position = if let Some((record, _)) = &checkpoint {
            crate::finite::PositionReplay::for_performance(record, &self.config)?
        } else {
            crate::finite::PositionReplay::default()
        };
        for (index, command) in self.state.journal.iter().enumerate() {
            let source_time = time(&command["time"])?;
            if source_time < *initial_time.unix_nanos() {
                return Err(err("PERFORMANCE_GENESIS_AFTER_SOURCE"));
            }
            let cash_before = (command["op"] == "CASH_CHANGE").then(|| {
                (
                    candidate.state.cash.clone(),
                    &candidate.state.cash + &candidate.state.market_value,
                    candidate.state.flags.is_empty(),
                )
            });
            let outcome = if self.state.journal.is_segmented()
                && self.checkpoint_version == 5
                && matches!(
                    command["op"].as_str(),
                    Some("SPOT_VALUATION" | "MARGIN" | "VALUATION")
                ) {
                candidate.replay_minute_command(command)?
            } else {
                position.apply(candidate, command)?
            };
            let journal_sequence = index + 1;
            if candidate.state.journal.len() != journal_sequence {
                return Err(err("PERFORMANCE_HISTORY_CONFLICT"));
            }
            if outcome.status == Status::Duplicate {
                continue;
            }
            let cash_change = cash_before
                .filter(|_| outcome.status == Status::Applied)
                .map(
                    |(cash, before_equity, before_quality_clear)| ReplayedCashChange {
                        cash_delta: &candidate.state.cash - cash,
                        before_equity,
                        before_quality_clear,
                    },
                );
            visit(
                candidate,
                Some(PerformanceReplayStep {
                    journal_sequence,
                    command,
                    source_time,
                    status: outcome.status,
                    snapshot: outcome
                        .fact
                        .and_then(|mut fact| fact.get_mut("snapshot").map(Value::take)),
                    cash_change,
                }),
            )?;
        }
        // 仓位已按命令完整重放，生成候选检查点时不再保留重放用的仓位与索引。
        drop(position);
        drop(checkpoint);
        self.matching_checkpoint(candidate)?
            .ok_or_else(|| err("PERFORMANCE_HISTORY_HEAD"))
    }

    /// Rebuild the whole Account path from its owning journal. Genesis time is explicit.
    pub fn performance(&self, initial_time: &OnlyTimestamp) -> Result<Performance, Error> {
        self.build_performance(initial_time, None, |_| Ok(()))
            .map(|(performance, _)| performance)
    }

    /// 仅冻结现货分钟账本可导出逐页复演的完整原件和指向它的绩效目录。
    pub fn minute_spot_performance(
        &self,
        initial_time: &OnlyTimestamp,
    ) -> Result<(Performance, Value), Error> {
        self.minute_spot_performance_with(initial_time, |_| Ok(()))
    }

    /// 按期初、估值顺序借用将要封入权益页的原件。只有整次复演成功时投影才有效。
    /// 回调失败会中断构造，不会改写账户、日志或交付部分结果。
    pub fn minute_spot_performance_with(
        &self,
        initial_time: &OnlyTimestamp,
        visit: impl FnMut(&Value) -> Result<(), Error>,
    ) -> Result<(Performance, Value), Error> {
        if self.state.spot.is_none()
            || self.checkpoint_version != 5
            || !self.state.journal.is_segmented()
        {
            return Err(err("ACCOUNT_MINUTE_CONFIGURATION"));
        }
        self.build_performance(initial_time, Some(EconomicPages::default()), visit)
    }

    fn build_performance(
        &self,
        initial_time: &OnlyTimestamp,
        mut pages: Option<EconomicPages>,
        mut visit: impl FnMut(&Value) -> Result<(), Error>,
    ) -> Result<(Performance, Value), Error> {
        let mut candidate = self.fresh()?;
        let mut point_count = 0usize;
        let spot = self.state.spot.is_some();
        let equity_value = |snapshot: &Value| {
            if spot && snapshot["equity"].is_null() {
                return Err(err("ACCOUNT_SPOT_EQUITY_UNAVAILABLE"));
            }
            analytical(&snapshot["equity"])
        };
        let initial = equity_value(&candidate.snapshot())?;
        let mut points = Vec::new();
        let mut external = Decimal::zero();
        let mut occurred = false;
        let mut peak = initial.clone();
        let mut maximum: Option<Decimal> = None;
        let mut current = None;
        let mut needs_spot_valuation = false;
        let mut flags = BTreeSet::<String>::new();
        let genesis = json!({"configuration":hash(&self.config),"time":initial_time.unix_nanos().to_string()});
        let checkpoint = self.replay_performance(&mut candidate, initial_time, |candidate, step| {
            let is_genesis = step.is_none();
            let (source, snapshot) = if let Some(step) = step {
                if spot {
                    match step.command["op"].as_str() {
                        Some("SPOT_VALUATION") => needs_spot_valuation = false,
                        Some("SPOT_TRADE") => {
                            needs_spot_valuation = true;
                            return Ok(());
                        }
                        _ => return Ok(()),
                    }
                }
                if let Some(change) = step.cash_change {
                    external += change.cash_delta;
                    occurred = true;
                }
                let command = step.command;
                let source = json!({"kind":command["op"],"command":command["command_id"],"cause":hash(command),"upstream_cause":command["cause"],"source_time":command["time"],"outcome":format!("{:?}",step.status)});
                // 只消费本次独立复演产生的快照。没有应用事实的状态仍由候选账户投影。
                (source, step.snapshot.unwrap_or_else(|| candidate.snapshot()))
            } else {
                let source = json!({"kind":"ACCOUNT_CREATED","command":Value::Null,"cause":hash(&genesis),"source_time":initial_time.unix_nanos().to_string().parse::<onlyalpha_json::Number>().expect("integer spelling")});
                (source, candidate.snapshot())
            };
            let equity = equity_value(&snapshot)?;
            if equity >= peak {
                peak = equity.clone();
            }
            current = rate(&equity, &peak)?;
            if let Some(ref raw) = current {
                let drawdown = analytical(&json!(raw))?;
                if maximum.as_ref().is_none_or(|value| &drawdown < value) {
                    maximum = Some(drawdown);
                }
            } else {
                flags.insert("NON_POSITIVE_HIGH_WATER_MARK".into());
            }
            for flag in &candidate.state.flags {
                flags.insert(flag.clone());
            }
            let time = if is_genesis {
                source["source_time"].clone()
            } else {
                snapshot["time"].clone()
            };
            let mut point = json!({"sequence":point_count,"account_sequence":snapshot["sequence"],"time":time,"source":source["kind"],"source_time":source["source_time"],"cause":source["cause"],"external_cash_flow":formatted(&external,self.precision),"external_cash_flow_occurred":occurred});
            point["provenance"] = source;
            point["snapshot"] = snapshot;
            point_count+=1;
            if let Some(builder) = pages.as_mut() {
                visit(&point)?;
                builder.push(point);
            } else {
                points.push(point);
            }
            Ok(())
        })?;
        if needs_spot_valuation {
            return Err(err("ACCOUNT_SPOT_EQUITY_UNAVAILABLE"));
        }
        let final_snapshot = candidate.snapshot();
        drop(candidate);
        let final_equity = equity_value(&final_snapshot)?;
        if initial <= Decimal::zero() {
            flags.insert("ZERO_INITIAL_EQUITY".into());
        }
        let return_since_start = if occurred {
            flags.insert("EXTERNAL_CASH_FLOW_REQUIRES_TWR".into());
            None
        } else {
            rate(&final_equity, &initial)?
        };
        let summary = json!({"authority":"ACCOUNT","initial_equity":formatted(&initial,self.precision),"final_equity":formatted(&final_equity,self.precision),"realized_pnl":final_snapshot["realized_pnl"],"unrealized_pnl":final_snapshot["unrealized_pnl"],"fees":final_snapshot["fees"],"net_pnl":formatted(&(&final_equity-&initial-&external),self.precision),"external_cash_flow":formatted(&external,self.precision),"external_cash_flow_occurred":occurred,"return_since_start":return_since_start,"high_water_mark":formatted(&peak,self.precision),"current_drawdown":current,"maximum_drawdown":maximum.map(|v|formatted(&v,8)),"drawdown_basis":"ACCOUNT_EQUITY","valuation_count":point_count,"quality_flags":flags});
        let mut value = json!({"schema_version":1,"semantic_version":"ACCOUNT_PERFORMANCE@1","scope":self.config,"initial_time":genesis["time"],"account_checkpoint":checkpoint,"summary":summary});
        let original = if let Some(builder) = pages {
            let (original, reference) =
                builder.finish_with_reference("economic_result.account_equity_timeline");
            value["schema_version"] = json!(2);
            value["semantic_version"] = json!("ACCOUNT_PERFORMANCE@2");
            value["timeline"] = reference;
            original
        } else {
            value["timeline"] = Value::Array(points);
            Value::Null
        };
        value["id"] = json!(format!("AP-{}", hash(&value)));
        Ok((Performance { value }, original))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use num_bigint::BigInt;

    #[test]
    fn performance_identity_tracks_the_replayed_account_history() {
        let config = json!({
            "schema_version": 2, "position_configuration": "b".repeat(64),
            "engine": "engine", "runtime": "runtime", "account": "account", "gateway": "gateway",
            "generation": "generation", "account_type": "CASH",
            "currency": {"schema_version": 1, "code": "USD", "precision": 2, "currency_type": "FIAT"},
            "initial_cash": "1000.00"
        });
        let genesis = OnlyTimestamp::from_unix_nanos(0.into());
        let mut account = Manager::new(config.clone()).unwrap();
        for (n, amount) in [(1, "200.00"), (2, "-100.00")] {
            account
                .apply(&json!({
                    "schema_version": 1, "engine": "engine", "runtime": "runtime",
                    "account": "account", "gateway": "gateway", "generation": "generation",
                    "command_id": format!("command-{n}"), "cause": "a".repeat(64), "time": n,
                    "op": "ECONOMIC", "payload": {
                        "schema_version": 1, "cashflow": format!("flow-{n}"),
                        "source_fact": format!("source-{n}"), "kind": "REALIZED_PNL",
                        "amount": amount, "instrument": "600000.XSHG"
                    }
                }))
                .unwrap();
        }
        let result = account.performance(&genesis).unwrap();
        assert_eq!(
            digest(&result.encode().unwrap()),
            "e0e799396da2b469537b5ffda24da7c7dd24b3045d9da8881eba70cf1fdd1108"
        );
        assert_eq!(
            result.record()["summary"]["maximum_drawdown"],
            "-0.08333333"
        );
        assert_eq!(
            result.record()["summary"]["return_since_start"],
            "0.10000000"
        );

        let (bytes, identity) = account.checkpoint().unwrap();
        let mut restored = Manager::new(config).unwrap();
        assert_eq!(account.matching_checkpoint(&restored).unwrap(), None);
        restored.restore(&bytes, &identity).unwrap();
        assert_eq!(
            account.matching_checkpoint(&restored).unwrap(),
            Some(identity)
        );
        assert_eq!(restored.performance(&genesis).unwrap(), result);
        assert_eq!(result.clone().into_record(), result.record());

        for (n, kind) in [(3, "DEPOSIT"), (4, "WITHDRAWAL")] {
            account
                .apply(&json!({
                    "schema_version": 1, "engine": "engine", "runtime": "runtime",
                    "account": "account", "gateway": "gateway", "generation": "generation",
                    "command_id": format!("command-{n}"), "cause": "a".repeat(64), "time": n,
                    "op": "CASH_CHANGE", "payload": {
                        "schema_version": 1, "change": format!("change-{n}"),
                        "source_fact": format!("source-{n}"), "kind": kind, "amount": "100.00"
                    }
                }))
                .unwrap();
        }
        let record = account.performance(&genesis).unwrap().record();
        let summary = &record["summary"];
        assert_eq!(summary["external_cash_flow"], "0.00");
        assert_eq!(summary["external_cash_flow_occurred"], true);
        assert!(summary["return_since_start"].is_null());
        assert_eq!(summary["drawdown_basis"], "ACCOUNT_EQUITY");
        assert_eq!(summary["maximum_drawdown"], "-0.08333333");
        assert!(
            summary["quality_flags"]
                .as_array()
                .unwrap()
                .contains(&json!("EXTERNAL_CASH_FLOW_REQUIRES_TWR"))
        );
    }

    #[test]
    fn exact_ratio_half_even_and_large_coefficients() {
        for (n, d, expected) in [
            ("1", "200000000", "0.00000000"),
            ("3", "200000000", "0.00000002"),
            ("-3", "200000000", "-0.00000002"),
            ("-1", "200000000", "0.00000000"),
            ("1", "12", "0.08333333"),
        ] {
            assert_eq!(
                {
                    let basis = analytical(&json!(d)).unwrap();
                    let equity = analytical(&json!(n)).unwrap() + &basis;
                    rate(&equity, &basis).unwrap()
                },
                Some(expected.into())
            );
        }
        let n = format!("{}1", "1".repeat(300));
        let d = format!("{}0", "1".repeat(300));
        assert_eq!(
            {
                let basis = analytical(&json!(d)).unwrap();
                let equity = analytical(&json!(n)).unwrap() + &basis;
                rate(&equity, &basis).unwrap()
            },
            Some("1.00000000".into())
        );
        let scale = BigInt::from(10).pow(300);
        let denominator: BigInt = &scale * 3;
        let numerator: BigInt = &denominator + BigInt::from(15) * BigInt::from(10).pow(291) + 1;
        assert_eq!(
            {
                let basis = analytical(&json!(denominator.to_string())).unwrap();
                let equity = analytical(&json!(numerator.to_string())).unwrap() + &basis;
                rate(&equity, &basis).unwrap()
            },
            Some("1.00000001".into())
        );
        assert_eq!(rate(&Decimal::zero(), &Decimal::zero()).unwrap(), None);
    }
}
