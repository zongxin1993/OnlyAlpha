use crate::{Components, Store, model::*};
use onlyalpha_account::AccountCashFlowPerformance;
use onlyalpha_domain::{base::OnlyDomainModel, time::OnlyTimestamp};
use serde_json::{Value, json};
/// Source-bound Runtime Account performance; no execution or Result-seal authority.
/// ```compile_fail
/// use onlyalpha_execution::RuntimePerformance;
/// let forged=RuntimePerformance { value:serde_json::json!({}) };
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimePerformance {
    value: Value,
}
impl RuntimePerformance {
    pub fn record(&self) -> Value {
        self.value.clone()
    }
    pub fn encode(&self) -> Result<Vec<u8>, Error> {
        Ok(onlyalpha_json::compact_bytes(&self.value))
    }
}
/// Cash-flow-adjusted returns tied to the verified Ready source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeCashFlowPerformance {
    source: Value,
    window: RuntimeCashFlowWindow,
}

/// A complete Ready prefix either provides a first transaction or is empty.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RuntimeCashFlowWindow {
    EmptyReadyPrefix,
    FirstReadyTransaction {
        transaction: String,
        account: Box<AccountCashFlowPerformance>,
    },
}

impl RuntimeCashFlowPerformance {
    /// The verified Ready head, its original time and its owner checkpoints.
    pub fn source(&self) -> &Value {
        &self.source
    }

    /// The Account boundaries in a reported window are independent of the Ready head time.
    pub fn window(&self) -> &RuntimeCashFlowWindow {
        &self.window
    }
}

impl Components {
    /// Read cash-flow performance for the verified spot Account window.
    ///
    /// The first Ready transaction supplies the time of the genesis Account
    /// observation. Account determines the final observation from its own journal.
    pub fn cash_flow_performance<S: Store>(
        &self,
        store: &S,
    ) -> Result<RuntimeCashFlowPerformance, Error> {
        let mut first = None;
        let source = self.verified_source(store, |record| {
            if first.is_none() {
                let prepared = record.prepared();
                let time = OnlyTimestamp::from_record(&json!({
                    "schema_version": 1,
                    "unix_nanos": prepared.input()["time"],
                }))?;
                first = Some((prepared.id().to_owned(), time));
            }
            Ok(())
        })?;
        if self.config["schema_version"] == 3 {
            return Err(err("EXECUTION_CASH_FLOW_ACCOUNT_UNSUPPORTED"));
        }

        let window = match first {
            None => RuntimeCashFlowWindow::EmptyReadyPrefix,
            Some((transaction, time)) => {
                let account = boundary(self.account.cash_flow_performance(&time))?;
                let account_checkpoint = source["owners"]
                    .as_array()
                    .and_then(|owners| owners.iter().find(|owner| owner["component"] == "ACCOUNT"))
                    .and_then(|owner| owner["checkpoint"].as_str());
                if account_checkpoint != Some(account.checkpoint()) {
                    return Err(err("EXECUTION_CASH_FLOW_ACCOUNT_SOURCE"));
                }
                // The admitted transaction vocabulary has no external cash change.
                if !account.flows().is_empty() {
                    return Err(err("EXECUTION_CASH_FLOW_EXTERNAL_SOURCE"));
                }
                RuntimeCashFlowWindow::FirstReadyTransaction {
                    transaction,
                    account: Box::new(account),
                }
            }
        };
        Ok(RuntimeCashFlowPerformance { source, window })
    }

    pub fn performance<S: Store>(
        &self,
        store: &S,
        initial_time: &OnlyTimestamp,
    ) -> Result<RuntimePerformance, Error> {
        let source = self.verified_source(store, |_| Ok(()))?;
        let performance = boundary(self.account.performance(initial_time))?.record();
        let mut value = json!({"schema_version":1,"semantic_version":"RUNTIME_PORTFOLIO_PERFORMANCE@1","scope":self.configuration(),"source":source,"performance":performance});
        value["id"] = json!(format!("RPP-{}", hash(&value)));
        Ok(RuntimePerformance { value })
    }
}

#[cfg(test)]
#[path = "tests/performance_tests.rs"]
mod tests;
