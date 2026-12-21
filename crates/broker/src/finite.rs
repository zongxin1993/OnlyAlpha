//! Exclusive finite protocol work; no Journal or durable dispatch token escapes.
use crate::protocol::GENESIS_HEAD;
use crate::*;
use serde_json::{Value, json};
struct NoJournal;
impl Journal for NoJournal {
    fn records(&self) -> Result<Vec<Record>, Error> {
        Err(Error::new("FINITE_NO_JOURNAL"))
    }
    fn append(&mut self, _: &AppendIntent) -> Result<(), Error> {
        Err(Error::new("FINITE_NO_JOURNAL"))
    }
}
struct Reader<'a, T: FiniteRuntimeReader>(&'a T);
impl<T: FiniteRuntimeReader> RuntimeReader for Reader<'_, T> {
    fn ready_intent(&self, c: &BrokerCommand) -> Result<ReadyIntent, Error> {
        Ok(self.0.simulation_intent(c)?.0)
    }
    fn application_receipt(&self, f: &Fact) -> Result<Option<ApplicationReceipt>, Error> {
        self.0.simulation_receipt(f)
    }
    fn order_view(&self, c: &BrokerCommand) -> Result<Option<OrderView>, Error> {
        self.0.simulation_order(c)
    }
}
pub struct MemoryBroker {
    broker: Broker,
    source_binding: String,
}
/// Checked replay of an original, possibly undrained finite Broker journal.
pub struct MemoryBrokerReplay {
    broker: Option<MemoryBroker>,
    remaining: std::vec::IntoIter<Record>,
}
/// Actual finite protocol drain, never a durable receipt.
pub struct CompletedMemoryBroker {
    summary: Value,
    records: Vec<Record>,
}
impl CompletedMemoryBroker {
    pub fn summary(&self) -> &Value {
        &self.summary
    }
    pub fn records(&self) -> &[Record] {
        &self.records
    }
}
pub(crate) fn next_open_binding(binding: &Value) -> bool {
    binding["configuration"]["matching"]["type"] == "NEXT_OPEN_LONG_ONLY_V1"
}

impl MemoryBroker {
    pub fn new(
        scope: Scope,
        binding: &Value,
        expected: &str,
        capacity: usize,
    ) -> Result<Self, Error> {
        let next_open = next_open_binding(binding);
        if crate::digest(binding) != expected || binding["scope"] != scope.record() {
            return Err(Error::new("BROKER_SOURCE_GENESIS"));
        }
        Ok(Self {
            broker: Broker::finite(scope, capacity, next_open)?,
            source_binding: expected.into(),
        })
    }
    pub fn source_binding(&self) -> &str {
        &self.source_binding
    }
    pub fn original(&self) -> &Broker {
        &self.broker
    }
    pub fn pending(&self) -> &[Fact] {
        self.broker.pending()
    }
    pub fn journal_head(&self) -> (u64, &str) {
        self.broker.finite_head()
    }
    pub fn contains_journal_cut(&self, sequence: u64, head: &str) -> bool {
        sequence
            .checked_sub(1)
            .map_or(head == GENESIS_HEAD, |index| {
                usize::try_from(index)
                    .ok()
                    .and_then(|index| self.broker.finite_records().get(index))
                    .is_some_and(|record| record.fingerprint() == head)
            })
    }
    /// Verify that every retained simulated order or cancellation has an exact
    /// immutable occurrence in the owning Runtime before exporting its checkpoint.
    pub fn verify_replay_intents(&self, runtime: &impl FiniteRuntimeReader) -> Result<(), Error> {
        self.broker.verify_finite_intents(runtime)
    }
    /// Retain this original journal together with its separately pinned digest.
    pub fn checkpoint_record(&self) -> (Value, String) {
        let record = json!({
            "schema_version":1,
            "scope":self.broker.scope_record(),
            "source_binding":self.source_binding,
            "capacity":self.broker.pending_capacity(),
            "head":self.journal_head().1,
            "records":self.broker.finite_records().iter().map(Record::record).collect::<Vec<_>>(),
        });
        let digest = crate::digest(&record);
        (record, digest)
    }
    pub fn set_connection(&mut self, c: Connection) {
        self.broker.set_connection(c);
    }
    pub fn set_health(&mut self, account: bool, discovery: bool, stream: bool) {
        self.broker.set_health(account, discovery, stream);
    }
    pub fn dispatch(
        &mut self,
        runtime: &impl FiniteRuntimeReader,
        port: &mut impl TradingPort,
        command: &BrokerCommand,
    ) -> Result<CommandState, Error> {
        self.broker
            .dispatch(&mut NoJournal, &Reader(runtime), port, command)
    }
    pub fn ingest(&mut self, facts: &[Fact]) -> Result<(), Error> {
        self.broker.ingest(&mut NoJournal, facts)
    }
    pub fn acknowledge(
        &mut self,
        runtime: &impl FiniteRuntimeReader,
        id: &str,
    ) -> Result<(), Error> {
        self.broker
            .acknowledge(&mut NoJournal, &Reader(runtime), id)
    }
    pub fn finish(self) -> Result<CompletedMemoryBroker, Error> {
        let summary = self.broker.finite_summary()?;
        Ok(CompletedMemoryBroker {
            summary,
            records: self.broker.into_finite_records(),
        })
    }
}

impl MemoryBrokerReplay {
    pub fn new(
        scope: Scope,
        binding: &Value,
        expected_binding: &str,
        capacity: usize,
        checkpoint: &Value,
        expected_digest: &str,
    ) -> Result<Self, Error> {
        use crate::model::{err, fp, row};
        row(
            checkpoint,
            &[
                "schema_version",
                "scope",
                "source_binding",
                "capacity",
                "head",
                "records",
            ],
        )?;
        fp(&json!(expected_digest))?;
        let head = fp(&checkpoint["head"])?;
        let rows = checkpoint["records"]
            .as_array()
            .ok_or_else(|| err("BROKER_FINITE_REPLAY_CHECKPOINT"))?;
        if (!next_open_binding(binding)
            && onlyalpha_json::compact_len(checkpoint) > (129 * 1024 * 1024))
            || crate::digest(checkpoint) != expected_digest
            || checkpoint["schema_version"] != 1
            || checkpoint["scope"] != scope.record()
            || checkpoint["source_binding"] != expected_binding
            || checkpoint["capacity"] != capacity
            || rows
                .last()
                .map_or(Some(GENESIS_HEAD), |record| record["hash"].as_str())
                != Some(head)
        {
            return Err(err("BROKER_FINITE_REPLAY_CHECKPOINT"));
        }
        let broker = MemoryBroker::new(scope, binding, expected_binding, capacity)?;
        let records = rows
            .iter()
            .map(Record::decode)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            broker: Some(broker),
            remaining: records.into_iter(),
        })
    }

    pub fn broker(&self) -> Result<&MemoryBroker, Error> {
        self.broker
            .as_ref()
            .ok_or_else(|| Error::new("BROKER_FINITE_REPLAY_FAILED"))
    }

    /// Advance to the exact checked journal cut. Every crossed INTENT or ACK
    /// requires the current Runtime replay to have already produced its receipt.
    pub fn advance_to(
        &mut self,
        sequence: u64,
        expected_head: &str,
        runtime: &impl FiniteRuntimeReader,
    ) -> Result<(), Error> {
        let (current, head) = self.broker()?.journal_head();
        let steps = sequence
            .checked_sub(current)
            .and_then(|steps| usize::try_from(steps).ok())
            .ok_or_else(|| Error::new("BROKER_JOURNAL_PREFIX"))?;
        let target = match steps.checked_sub(1) {
            None => Some(head),
            Some(index) => self
                .remaining
                .as_slice()
                .get(index)
                .map(Record::fingerprint),
        };
        if target != Some(expected_head) {
            return Err(Error::new("BROKER_JOURNAL_PREFIX"));
        }
        let mut broker = self.broker.take().expect("checked replay");
        for record in self.remaining.by_ref().take(steps) {
            broker.broker.replay_finite_record(record, runtime)?;
        }
        self.broker = Some(broker);
        Ok(())
    }

    pub fn finish(self) -> Result<MemoryBroker, Error> {
        if !self.remaining.as_slice().is_empty() {
            return Err(Error::new("BROKER_FINITE_REPLAY_INCOMPLETE"));
        }
        self.broker
            .ok_or_else(|| Error::new("BROKER_FINITE_REPLAY_FAILED"))
    }
}

#[cfg(test)]
#[path = "tests/finite_replay.rs"]
mod finite_replay_tests;
