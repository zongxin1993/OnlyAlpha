use crate::{Manager, model::*};
use bigdecimal::{ToPrimitive, Zero};
use num_bigint::BigInt;
use onlyalpha_analytics::{
    CashFlowBoundary, CashFlowReturnReport, CashFlowValuation, ExternalCashFlow, analyze_cash_flows,
};
use onlyalpha_domain::{
    base::OnlyDomainModel, numeric::OnlyDecimal, time::OnlyTimestamp, value::OnlyCurrency,
};

/// Account evidence that qualifies an equity observation for return calculation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AccountCashFlowEquityEvidence {
    /// Initial cash under the configured Account genesis.
    Genesis,
    /// Account history since genesis contains no applied Trade and no marked equity.
    CashWithoutTrades,
    /// An Account valuation that rederived a complete Position valuation on this instant.
    PositionValuation { sequence: u64, command_hash: String },
}

/// Opening or closing Account observation from the verified history.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AccountCashFlowBoundary {
    time_nanos: i128,
    sequence: u64,
    command_hash: Option<String>,
    equity: Option<OnlyDecimal>,
    evidence: Option<AccountCashFlowEquityEvidence>,
}

impl AccountCashFlowBoundary {
    pub fn time_nanos(&self) -> i128 {
        self.time_nanos
    }
    /// One-based journal sequence of this observation. Genesis has sequence zero.
    pub fn sequence(&self) -> u64 {
        self.sequence
    }
    pub fn command_hash(&self) -> Option<&str> {
        self.command_hash.as_deref()
    }
    pub fn equity(&self) -> Option<&OnlyDecimal> {
        self.equity.as_ref()
    }
    pub fn evidence(&self) -> Option<&AccountCashFlowEquityEvidence> {
        self.evidence.as_ref()
    }

    fn analytics_boundary(&self, sequence: u64) -> CashFlowBoundary {
        CashFlowBoundary {
            time_nanos: self.time_nanos,
            sequence,
            equity: self.equity.clone(),
        }
    }
}

/// One applied Account cash change and its derived observation, if qualified.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AccountExternalCashFlow {
    command_id: String,
    command_hash: String,
    source_fact: String,
    flow: ExternalCashFlow,
    valuation_evidence: Option<AccountCashFlowEquityEvidence>,
}

impl AccountExternalCashFlow {
    pub fn command_id(&self) -> &str {
        &self.command_id
    }
    pub fn command_hash(&self) -> &str {
        &self.command_hash
    }
    pub fn source_fact(&self) -> &str {
        &self.source_fact
    }
    pub fn time_nanos(&self) -> i128 {
        self.flow.time_nanos
    }
    pub fn sequence(&self) -> u64 {
        self.flow.sequence
    }
    /// Positive for a deposit, negative for a withdrawal.
    pub fn amount(&self) -> &OnlyDecimal {
        &self.flow.amount
    }
    pub fn valuation(&self) -> Option<&CashFlowValuation> {
        self.flow.valuation.as_ref()
    }
    pub fn valuation_evidence(&self) -> Option<&AccountCashFlowEquityEvidence> {
        self.valuation_evidence.as_ref()
    }
}

/// Immutable result tied to a full Account history and an explicit analysis start.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AccountCashFlowPerformance {
    checkpoint: String,
    start: AccountCashFlowBoundary,
    end: AccountCashFlowBoundary,
    flows: Vec<AccountExternalCashFlow>,
    report: CashFlowReturnReport,
}

impl AccountCashFlowPerformance {
    pub fn checkpoint(&self) -> &str {
        &self.checkpoint
    }
    pub fn start(&self) -> &AccountCashFlowBoundary {
        &self.start
    }
    pub fn end(&self) -> &AccountCashFlowBoundary {
        &self.end
    }
    pub fn flows(&self) -> &[AccountExternalCashFlow] {
        &self.flows
    }
    pub fn report(&self) -> &CashFlowReturnReport {
        &self.report
    }
}

fn nanos(value: &BigInt) -> Result<i128, Error> {
    value
        .to_i128()
        .ok_or_else(|| err("ACCOUNT_CASH_FLOW_TIME_RANGE"))
}

fn analytics_money(value: &Decimal) -> Result<OnlyDecimal, Error> {
    value.to_string().parse().map_err(Error::from)
}

impl Manager {
    /// Read the entire owning CASH history. The start time is an explicit
    /// analysis input and the opening equity comes from Account genesis.
    pub fn cash_flow_performance(
        &self,
        initial_time: &OnlyTimestamp,
    ) -> Result<AccountCashFlowPerformance, Error> {
        if self.config["account_type"] != "CASH" {
            return Err(err("ACCOUNT_CASH_FLOW_UNSUPPORTED_ACCOUNT_TYPE"));
        }
        let currency = OnlyCurrency::from_record(&self.config["currency"])?;
        let mut candidate = self.fresh()?;
        let mut start = AccountCashFlowBoundary {
            time_nanos: nanos(initial_time.unix_nanos())?,
            sequence: 0,
            command_hash: None,
            equity: None,
            evidence: None,
        };
        if candidate.state.flags.is_empty() {
            start.equity = Some(analytics_money(&candidate.state.cash)?);
            start.evidence = Some(AccountCashFlowEquityEvidence::Genesis);
        }
        let mut end = start.clone();
        let mut flows = Vec::new();
        let mut marks: Option<(i128, AccountCashFlowEquityEvidence)> = None;

        let checkpoint = self.replay_performance(&mut candidate, initial_time, |owner, step| {
            let Some(step) = step else {
                return Ok(());
            };
            let source_time = nanos(&step.source_time)?;
            let effective_time = nanos(
                owner
                    .state
                    .now
                    .as_ref()
                    .ok_or_else(|| err("PERFORMANCE_HISTORY_HEAD"))?,
            )?;
            let sequence = step.journal_sequence as u64;
            let good_quality = owner.state.flags.is_empty();
            let cash_only =
                owner.state.position_trades.is_empty() && owner.state.market_value.is_zero();
            let equity = &owner.state.cash + &owner.state.market_value;

            if let Some(change) = step.cash_change {
                let eligible =
                    source_time == effective_time && good_quality && change.before_quality_clear;
                marks = marks
                    .take()
                    .filter(|(marked_at, _)| eligible && *marked_at == source_time);
                let valuation_evidence = if eligible && cash_only {
                    Some(AccountCashFlowEquityEvidence::CashWithoutTrades)
                } else {
                    marks.as_ref().map(|(_, evidence)| evidence.clone())
                };
                let valuation = valuation_evidence
                    .as_ref()
                    .map(|_| {
                        Ok::<_, Error>(CashFlowValuation {
                            before: analytics_money(&change.before_equity)?,
                            after: analytics_money(&equity)?,
                        })
                    })
                    .transpose()?;
                flows.push(AccountExternalCashFlow {
                    command_id: text(&step.command["command_id"])?.into(),
                    command_hash: hash(step.command),
                    source_fact: text(&step.command["payload"]["source_fact"])?.into(),
                    flow: ExternalCashFlow {
                        time_nanos: source_time,
                        sequence,
                        amount: analytics_money(&change.cash_delta)?,
                        valuation,
                    },
                    valuation_evidence,
                });
            } else {
                marks = None;
                if good_quality
                    && source_time == effective_time
                    && step.status == Status::Applied
                    && step.command["op"] == "VALUATION"
                {
                    let mark_records = step.command["payload"]["intent"]["marks"]
                        .as_array()
                        .ok_or_else(|| err("ACCOUNT_CASH_FLOW_VALUATION_MARKS"))?;
                    let mut complete_at_time = true;
                    for mark in mark_records {
                        complete_at_time &= time(&mark["time"])? == step.source_time;
                    }
                    if complete_at_time {
                        marks = Some((
                            source_time,
                            AccountCashFlowEquityEvidence::PositionValuation {
                                sequence,
                                command_hash: hash(step.command),
                            },
                        ));
                    }
                }
            }
            end.time_nanos = effective_time;
            end.sequence = sequence;
            end.evidence = if good_quality && cash_only {
                Some(AccountCashFlowEquityEvidence::CashWithoutTrades)
            } else {
                marks.as_ref().map(|(_, evidence)| evidence.clone())
            };
            end.equity = end
                .evidence
                .as_ref()
                .map(|_| analytics_money(&equity))
                .transpose()?;
            Ok(())
        })?;

        if end.sequence != 0 {
            end.command_hash = Some(hash(&self.state.journal[end.sequence as usize - 1]));
        }
        // Closing happens after the last Account command. In particular the last
        // applied cash change is inside the measured window, even at closing time.
        let analytics_flows = flows
            .iter()
            .map(|fact| fact.flow.clone())
            .collect::<Vec<_>>();
        let report = analyze_cash_flows(
            currency,
            start.analytics_boundary(0),
            end.analytics_boundary(end.sequence + 1),
            &analytics_flows,
        )
        .map_err(|error| err(&error.to_string()))?;
        Ok(AccountCashFlowPerformance {
            checkpoint,
            start,
            end,
            flows,
            report,
        })
    }
}

#[cfg(test)]
#[path = "tests/cash_flow_performance.rs"]
mod tests;
