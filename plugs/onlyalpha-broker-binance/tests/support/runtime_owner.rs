//! 受控场所专项的 Runtime 持久化装配。经 Execution 协调器提交并投影原输入。
use onlyalpha_broker::{self as broker, Broker, BrokerCommand, Fact, RuntimeReader, Scope};
use onlyalpha_broker_binance::storage::FileJournal;
use onlyalpha_domain::{
    base::OnlyDomainModel,
    enums::{OnlyOrderSide, OnlyOrderType, OnlyTimeInForce},
    identifiers::OnlyInstrumentId,
    strategy::{NamedFactor, OrderIntent, ReadonlyAccountState},
    time::OnlyTimestamp,
    value::{OnlyPrice, OnlyQuantity},
};
use onlyalpha_execution::{CommitIntent, Components, Record, Store, coordinate, recover};
use onlyalpha_runtime::{
    Error, MarketBar, MarketSourcePosition, NamedFactorExpr, OnlyAlphaRuntime, RunConfiguration,
    StrategyPort, TradingCheckpointPosition, TradingEvent, TradingEventPort, TradingTask,
    durability::{RecoveryFacts, RuntimeFactPosition, TradingBinding},
    trading::execution::{
        Admission, AuthorizedLiveGateway, DurableEconomicOwner, EconomicOwner, LiveExecution,
        LiveInputSeal, LiveInputStart, LiveInputState,
    },
};
use serde_json::{Value, json};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
};

type Result<T> = std::result::Result<T, Error>;
fn fail(reason: impl ToString) -> Error {
    Error(reason.to_string())
}
fn broker_error(reason: impl ToString) -> broker::Error {
    broker::Error::new(&reason.to_string())
}
fn string(v: &Value) -> Result<&str> {
    v.as_str().ok_or_else(|| fail("RUNTIME_FILE_TEXT"))
}
fn uint(v: &Value) -> Result<u64> {
    v.as_u64().ok_or_else(|| fail("RUNTIME_FILE_INTEGER"))
}
fn currency() -> Value {
    json!({"schema_version":1,"code":"USDT","precision":8,"currency_type":"CRYPTO"})
}
const ASSET: &str = "BTCUSDT.BINANCE";
const LIMIT: u64 = 16 * 1024 * 1024;
struct Database {
    root: PathBuf,
    _exclusive: File,
    binding: String,
    relation: Value,
    healthy: bool,
}
impl Database {
    fn open(root: &Path, binding: &str) -> Result<Self> {
        let dir = root.join("runtime");
        fs::create_dir_all(&dir).map_err(fail)?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(dir.join("owner.lock"))
            .map_err(fail)?;
        lock.try_lock().map_err(fail)?;
        let mut db = Self {
            root: dir,
            _exclusive: lock,
            binding: binding.into(),
            relation: Value::Null,
            healthy: true,
        };
        if !db.root.join("snapshot").try_exists().map_err(fail)? {
            if db.root.join("initialized").try_exists().map_err(fail)? {
                return Err(fail("RUNTIME_HISTORY_MISSING"));
            }
            File::create_new(db.root.join("initialized"))
                .and_then(|f| f.sync_all())
                .map_err(fail)?;
            db.write(&json!({"version":1,"binding":binding,"rows":[],"marker":null}))?;
        }
        db.read()?;
        Ok(db)
    }
    fn read(&self) -> Result<Value> {
        if !self.healthy {
            return Err(fail("RUNTIME_STORE_UNCERTAIN"));
        }
        let mut data = Vec::new();
        File::open(self.root.join("snapshot"))
            .map_err(fail)?
            .take(LIMIT + 1)
            .read_to_end(&mut data)
            .map_err(fail)?;
        if data.len() as u64 > LIMIT {
            return Err(fail("RUNTIME_STORE_LIMIT"));
        }
        let (digest, record): (String, Value) = serde_json::from_slice(&data).map_err(fail)?;
        if broker::digest(&record) != digest
            || record["binding"] != self.binding
            || record["version"] != 1
            || !record["rows"].is_array()
            || record.get("marker").is_none()
        {
            return Err(fail("RUNTIME_STORE_CORRUPT"));
        }
        Ok(record)
    }
    fn write(&mut self, record: &Value) -> Result<()> {
        let bytes = serde_json::to_vec(&(broker::digest(record), record)).map_err(fail)?;
        if bytes.len() as u64 > LIMIT {
            return Err(fail("RUNTIME_STORE_LIMIT"));
        }
        let tmp = self.root.join("pending");
        let mut f = File::create(&tmp).map_err(fail)?;
        f.write_all(&bytes)
            .and_then(|_| f.sync_all())
            .map_err(fail)?;
        self.healthy = false;
        fs::rename(tmp, self.root.join("snapshot"))
            .and_then(|_| File::open(&self.root)?.sync_all())
            .map_err(fail)?;
        self.healthy = true;
        Ok(())
    }
    fn records(&self) -> Result<Vec<Record>> {
        self.read()?["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| Record::decode(&r["record"]))
            .collect()
    }
}
impl Store for Database {
    fn head(&self) -> Result<u64> {
        Ok(self.read()?["rows"].as_array().unwrap().len() as u64)
    }
    fn get(&self, n: u64) -> Result<Option<Record>> {
        let index = n.checked_sub(1).ok_or_else(|| fail("RUNTIME_SEQUENCE"))? as usize;
        self.read()?["rows"]
            .get(index)
            .map(|r| Record::decode(&r["record"]))
            .transpose()
    }
    fn commit(&mut self, intent: &CommitIntent) -> Result<Record> {
        let mut data = self.read()?;
        let marker = data["marker"].clone();
        let rows = data["rows"].as_array_mut().unwrap();
        if intent.prepared().sequence() != rows.len() as u64 + 1 || rows.len() >= 32 {
            return Err(fail("RUNTIME_STORE_SEQUENCE"));
        }
        let row = Record::new(intent);
        rows.push(json!({"record":row.record(),"input_marker":marker,"venue_fact":self.relation}));
        self.write(&data)?;
        self.get(row.prepared().sequence())?
            .ok_or_else(|| fail("RUNTIME_COMMIT_MISSING"))
    }
    fn mark_ready(&mut self, n: u64) -> Result<()> {
        let mut data = self.read()?;
        let row = data["rows"]
            .get_mut(n.checked_sub(1).ok_or_else(|| fail("RUNTIME_SEQUENCE"))? as usize)
            .ok_or_else(|| fail("RUNTIME_SEQUENCE"))?;
        row["record"]["ready"] = json!(true);
        self.write(&data)
    }
    fn acknowledge(&mut self, _: u64) -> Result<()> {
        Err(fail("RUNTIME_OUTBOX_NOT_CONFIGURED"))
    }
}
fn fact_cut(p: &RuntimeFactPosition) -> Value {
    json!({"binding":p.binding,"sequence":p.sequence,"transaction":p.transaction,"hash":p.payload_fingerprint})
}
fn parse_cut(v: &Value) -> Result<RuntimeFactPosition> {
    Ok(RuntimeFactPosition {
        binding: string(&v["binding"])?.into(),
        sequence: uint(&v["sequence"])?,
        transaction: serde_json::from_value(v["transaction"].clone())?,
        payload_fingerprint: serde_json::from_value(v["hash"].clone())?,
    })
}
fn checkpoint(p: &TradingCheckpointPosition) -> Value {
    json!({"events":p.events,"timestamp":p.timestamp.as_ref().map(OnlyDomainModel::to_record)})
}
fn parse_checkpoint(v: &Value) -> Result<TradingCheckpointPosition> {
    Ok(TradingCheckpointPosition {
        events: uint(&v["events"])?,
        timestamp: if v["timestamp"].is_null() {
            None
        } else {
            Some(OnlyTimestamp::from_record(&v["timestamp"]).map_err(fail)?)
        },
    })
}
fn start_record(p: &LiveInputStart) -> Value {
    json!({"binding":p.binding,"stream":p.source.stream(),"sequence":p.source.sequence(),"input":p.source.input(),"previous":checkpoint(&p.previous),"facts":fact_cut(&p.facts_before)})
}
fn parse_start(v: &Value) -> Result<LiveInputStart> {
    // 此夹具只驱动单标的现货订单，不接受组合策略的输入证据。
    if !v["portfolio"].is_null() {
        return Err(fail("INPUT_START_CONFLICT"));
    }
    Ok(LiveInputStart {
        binding: string(&v["binding"])?.into(),
        source: MarketSourcePosition::new(
            string(&v["stream"])?.into(),
            uint(&v["sequence"])?,
            string(&v["input"])?.into(),
        )?,
        previous: parse_checkpoint(&v["previous"])?,
        facts_before: parse_cut(&v["facts"])?,
        portfolio: None,
    })
}
pub struct FileOwner {
    db: Database,
    scope: Scope,
    binding: TradingBinding,
    journal: FileJournal,
    components: Components,
    head: RuntimeFactPosition,
    opened: Option<LiveInputStart>,
    order: SpotOrder,
    pub(super) interrupt_second_admission: bool,
}
impl FileOwner {
    pub fn open(root: &Path, scope: Scope, journal: FileJournal) -> Result<Self> {
        Self::open_for_order(
            root,
            scope,
            journal,
            SpotOrder {
                instrument: ASSET.parse().map_err(fail)?,
                quantity: OnlyQuantity::new("4".parse().map_err(fail)?, 0).map_err(fail)?,
                reference: OnlyPrice::new("10.00".parse().map_err(fail)?, 2).map_err(fail)?,
                order_type: OnlyOrderType::Limit,
                at_ns: 1_000_000_000,
            },
            "1000.00000000",
        )
    }
    pub(super) fn open_for_order(
        root: &Path,
        scope: Scope,
        journal: FileJournal,
        order: SpotOrder,
        available_cash: &str,
    ) -> Result<Self> {
        let mut config = scope.record();
        let instrument = order.instrument.to_string();
        let settings = json!({"schema_version":1,"currency":currency(),"initial_cash":available_cash,"capitals":{"cluster":available_cash},"profiles":{"cluster":{"schema_version":1,"revision":"revision","instruments":[instrument],"rules":[]}},"instruments":[{"schema_version":1,"id":instrument,"price_precision":order.reference.precision(),"quantity_precision":order.quantity.precision(),"multiplier":"1"}]});
        config
            .as_object_mut()
            .unwrap()
            .extend(settings.as_object().unwrap().clone());
        let mut components = Components::new(config.clone())?;
        let binding = TradingBinding::new(RunConfiguration::from_record(config)?, &"b".repeat(64))
            .map_err(fail)?;
        let mut db = Database::open(root, binding.fingerprint())?;
        recover(&mut db, &mut components)?;
        let rows = db.records()?;
        let recovered =
            RecoveryFacts::from_records(&binding, binding.fingerprint(), rows.len() as u64, rows)
                .map_err(fail)?;
        let head = recovered.confirmed_position().map_err(fail)?;
        let mut owner = Self {
            db,
            scope,
            binding,
            journal,
            components,
            head,
            opened: None,
            order,
            interrupt_second_admission: false,
        };
        if let LiveInputState::Open(s) = owner.live_input_state()? {
            owner.opened = Some(s)
        }
        Ok(owner)
    }
    /// 对原订单持久提交撤单准入，调用方再将原命令交给 Gateway。
    pub fn admit_cancel(&mut self, submit: &BrokerCommand, at_ns: i64) -> Result<BrokerCommand> {
        if submit.scope() != &self.scope || submit.operation() != broker::Operation::Submit {
            return Err(fail("CANCEL_ORIGINAL_COMMAND"));
        }
        let local = self
            .order_view(submit)
            .map_err(fail)?
            .ok_or_else(|| fail("CANCEL_ORDER_VIEW"))?;
        if local.record()["request"] != submit.record()["request"] {
            return Err(fail("CANCEL_REQUEST_MISMATCH"));
        }
        let id = format!("cancel-{}", submit.order());
        let reason = "operator-cancel";
        let payload =
            json!({"schema_version":1,"order":submit.order(),"request_id":id,"reason":reason});
        let request = json!({"schema_version":1,"request_id":{"schema_version":1,"value":id},
            "order_id":{"schema_version":1,"value":submit.order()},"reason":reason,"metadata":{}});
        let command = BrokerCommand::decode(
            &json!({"schema_version":1,"scope":self.scope.record(),"operation":"CANCEL",
            "command_id":id,"order":submit.order(),"client":submit.client(),"request":request}),
        )
        .map_err(fail)?;
        self.commit(self.input("CANCEL", payload, &id, at_ns, &id), None)?;
        Ok(command)
    }
    fn recovered(&self) -> Result<RecoveryFacts> {
        let rows = self.db.records()?;
        RecoveryFacts::from_records(
            &self.binding,
            self.binding.fingerprint(),
            rows.len() as u64,
            rows,
        )
        .map_err(fail)
    }
    fn observation_source(&self, fact: &Fact) -> std::result::Result<String, broker::Error> {
        if fact.scope() != self.scope {
            return Err(broker_error("WRONG_VENUE_SCOPE"));
        }
        let original =
            Broker::recover(self.scope.clone(), &self.journal, 512)?.observed(fact.identity())?;
        if original.fact().record() != fact.record() {
            return Err(broker_error("RUNTIME_ORIGINAL_FACT_CONFLICT"));
        }
        let intent = original.intent().record();
        let admitted = self
            .db
            .records()
            .map_err(broker_error)?
            .into_iter()
            .find(|r| r.ready() && r.prepared().id() == intent["transaction"])
            .ok_or_else(|| broker_error("RUNTIME_ORIGINAL_ADMISSION_MISSING"))?;
        if admitted.prepared().payload_fingerprint() != intent["payload_hash"]
            || admitted.prepared().input()["op"] != "ADMIT"
            || admitted.prepared().input()["payload"]["order"] != intent["command"]["order"]
        {
            return Err(broker_error("RUNTIME_ORIGINAL_INTENT_CONFLICT"));
        }
        Ok(broker::digest(&json!([
            self.scope.record(),
            original.source(),
            fact.identity()
        ])))
    }
    fn commit(&mut self, input: Value, fact: Option<&Fact>) -> Result<()> {
        let p = self.components.prepare(&self.db, &input)?;
        self.db.relation = fact.map_or(Value::Null, Fact::record);
        let result = coordinate(&mut self.db, &mut self.components, &p);
        self.db.relation = Value::Null;
        result?;
        self.head = self.confirmed_fact_position()?;
        Ok(())
    }
    fn input(&self, op: &str, payload: Value, id: &str, time: i64, source: &str) -> Value {
        let mut v = self.scope.record();
        let date = OnlyTimestamp::from_unix_nanos(time.into())
            .to_datetime()
            .unwrap()
            .date();
        let day_index = time.div_euclid(86_400_000_000_000) + 1;
        let attrs = json!({"schema_version":1,"cluster":"cluster","revision":"revision","input_id":id,"time":time,"runtime_sequence":self.head.sequence+1,"trading_day":date.to_string(),"day_index":day_index,"source_ref":source,"op":op,"payload":payload});
        v.as_object_mut()
            .unwrap()
            .extend(attrs.as_object().unwrap().clone());
        v
    }
}
fn collateral() -> Value {
    json!({"schema_version":1,"kind":"NONE","instruction":null,"close_allocation":null})
}
fn fee_contract(
    mut contract: Value,
    order: &onlyalpha_domain::execution::OnlyOrderSnapshot,
    at: &OnlyTimestamp,
    scope_record: &Value,
    reference: &OnlyPrice,
) -> Result<Value> {
    use onlyalpha_domain::{
        fee::{OnlyOrderFeeApplicabilityScopeIdentity, OnlyOrderFeePolicyBinding},
        value::OnlyCurrency,
    };
    let c = OnlyCurrency::from_record(&currency()).map_err(fail)?;
    let mut fields = OnlyOrderFeePolicyBinding::from_record(&contract["binding"])
        .map_err(fail)?
        .input();
    let mut scope = fields.applicability_scope.input();
    scope.instrument_id = order.instrument_id().clone();
    scope.charge_currency = c.clone();
    scope.fingerprint.clear();
    fields.applicability_scope =
        OnlyOrderFeeApplicabilityScopeIdentity::create(scope).map_err(fail)?;
    fields.instrument_id = order.instrument_id().clone();
    fields.order_id = order.order_id().clone();
    fields.runtime_id = string(&scope_record["runtime"])?.parse().map_err(fail)?;
    fields.bound_at = at.clone();
    fields.charge_currency = c;
    fields.fingerprint.clear();
    let binding = OnlyOrderFeePolicyBinding::create(fields).map_err(fail)?;
    contract["binding"] = binding.to_record();
    for key in ["expected", "maximum"] {
        let entry = &mut contract["estimate"][key];
        entry["binding"] = binding.to_record();
        entry["subject"]["order_id"] = order.order_id().to_record();
        entry["subject"]["instrument_id"] = order.instrument_id().to_record();
        for money in ["total_charges", "total_rebates"] {
            entry[money]["currency"] = currency()
        }
    }
    for money in ["reservation_charge", "estimated_rebate"] {
        contract["estimate"][money]["currency"] = currency()
    }
    contract["funding"]["binding_fingerprint"] = json!(binding.fingerprint());
    contract["funding"]["order_id"] = order.order_id().to_record();
    let exact = onlyalpha_domain::numeric::only_multiply(
        reference.value(),
        order.quantity().as_ref().unwrap().value(),
    )
    .map_err(fail)?;
    let notional =
        onlyalpha_domain::numeric::only_quantize(&exact, &"0.00000001".parse().map_err(fail)?)
            .map_err(fail)?
            .to_string();
    for money in ["principal_reservation", "total_reservation"] {
        contract["funding"][money]["amount"] = json!(notional);
    }
    for money in [
        "principal_reservation",
        "total_reservation",
        "fee_reservation",
    ] {
        contract["funding"][money]["currency"] = currency()
    }
    Ok(contract)
}
impl EconomicOwner for FileOwner {
    fn scope(&self) -> &Scope {
        &self.scope
    }
    fn account(&self, at: &OnlyTimestamp) -> Result<ReadonlyAccountState> {
        let state = self.components.state(&self.db)?;
        let acc = &state["account"]["snapshot"];
        if !self.components.position_order_view(&self.db)?["position_allocations"]
            .as_array()
            .is_some_and(Vec::is_empty)
        {
            return Err(fail("EXPECTED_CASH_ONLY"));
        }
        ReadonlyAccountState::new(
            at.clone(),
            string(&acc["trade_available"])?.parse().map_err(fail)?,
            string(&acc["equity"])?.parse().map_err(fail)?,
            Vec::new(),
        )
        .map_err(fail)
    }
    fn admit(&mut self, intent: &OrderIntent, at: &OnlyTimestamp) -> Result<Admission> {
        let Some(start) = self.opened.clone() else {
            return Err(fail("INPUT_REQUIRED"));
        };
        let data: Value = serde_json::from_str(include_str!(
            "../../../../test-data/execution/domain-inputs.json"
        ))?;
        let mut r = data["request"].clone();
        if intent.instrument() != &self.order.instrument
            || intent.side() != OnlyOrderSide::Buy
            || intent.order_type() != self.order.order_type
            || intent.time_in_force() != OnlyTimeInForce::Gtc
            || intent.quantity() != Some(self.order.quantity.value())
            || intent.limit_price() != self.order.limit_price()
        {
            return Err(fail("EXPECTED_FROZEN_SPOT_ORDER"));
        }
        r["instrument_id"] = intent.instrument().to_record();
        r["account_id"] = json!({"schema_version":1,"value":self.scope.record()["account"]});
        r["quantity"] = self.order.quantity.to_record();
        r["price"] = self
            .order
            .limit_price()
            .map_or(Value::Null, |_| self.order.reference.to_record());
        r["order_type"] = json!(self.order.order_type.as_str());
        r["time_in_force"] = json!("GTC");
        r["request_id"]["value"] = json!(format!("request-{}", self.head.sequence + 1));
        let time = i64::try_from(at.unix_nanos()).map_err(fail)?;
        let order = self.components.fee_order_preview(
            &self.db,
            "cluster",
            &r,
            time.try_into().map_err(fail)?,
        )?;
        if self.interrupt_second_admission && order.order_id().value() == "runtime-ORDER-000002" {
            return Err(fail("INTERRUPTED_BEFORE_SECOND_ADMISSION"));
        }
        let contract = fee_contract(
            data["fee_contract"].clone(),
            &order,
            at,
            &self.scope.record(),
            &self.order.reference,
        )?;
        let command=BrokerCommand::decode(&json!({"schema_version":1,"scope":self.scope.record(),"operation":"SUBMIT","command_id":format!("submit-{}",order.order_id()),"order":order.order_id().value(),"client":order.client_order_id().value(),"request":r})).map_err(fail)?;
        let id = broker::digest(&json!([start.source.input(), command.id()]));
        let mut p = json!({"schema_version":1,"request":r,"fee_contract":contract,"fee_budget":"0","market":{"schema_version":1,"verdict":"ACCEPT","source_ref":format!("market-{id}"),"request_digest":broker::digest(&r),"notional":contract["funding"]["principal_reservation"],"rounding":"HALF_EVEN"},"order":order.order_id().value(),"collateral":collateral()});
        if intent.order_type() == OnlyOrderType::Market {
            p["market"]["reference_price"] = self.order.reference.to_record();
        }
        self.commit(self.input("ADMIT", p, &id, time, &id), None)?;
        Ok(Admission {
            facts: vec![command.record()],
            command: Some(command),
        })
    }
    fn apply_venue(&mut self, fact: &Fact) -> Result<()> {
        if fact.scope() != self.scope {
            return Err(fail("WRONG_VENUE_SCOPE"));
        }
        if self.application_receipt(fact).map_err(fail)?.is_some() {
            return Ok(());
        }
        let row = fact.record();
        let body = &row["payload"];
        let (op, p) = match string(&row["kind"])? {
            "ACCEPTED" => (
                "ACCEPT",
                json!({"schema_version":1,"order":body["order"],"venue_order":body["venue"]}),
            ),
            "TRADE" => (
                "FILL",
                super::live::capacity::fill_input(&self.scope, &self.db.records()?, fact)?,
            ),
            "CANCELLED" | "REJECTED" | "EXPIRED" => (
                "TERMINAL",
                json!({"schema_version":1,"order":body["order"],"outcome":row["kind"],"collateral":collateral()}),
            ),
            _ => return Err(fail("UNSUPPORTED_ECONOMIC_OBSERVATION")),
        };
        let time = row["ts_event"].as_i64().ok_or_else(|| fail("VENUE_TIME"))?;
        self.commit(
            self.input(
                op,
                p,
                fact.identity(),
                time,
                &self.observation_source(fact).map_err(fail)?,
            ),
            Some(fact),
        )
    }
}
impl RuntimeReader for FileOwner {
    fn ready_intent(
        &self,
        c: &BrokerCommand,
    ) -> std::result::Result<broker::ReadyIntent, broker::Error> {
        self.recovered()
            .map_err(broker_error)?
            .ready_broker_intent(c, 0)
            .map_err(broker_error)
    }
    fn application_receipt(
        &self,
        fact: &Fact,
    ) -> std::result::Result<Option<broker::ApplicationReceipt>, broker::Error> {
        let source = self.observation_source(fact)?;
        let data = self.db.read().map_err(broker_error)?;
        for entry in data["rows"].as_array().unwrap() {
            if entry["venue_fact"].is_null() {
                continue;
            }
            let stored = Fact::decode(&entry["venue_fact"])?;
            if stored.identity() != fact.identity() {
                continue;
            }
            let row = Record::decode(&entry["record"]).map_err(broker_error)?;
            let p = row.prepared();
            if !row.ready()
                || stored.record() != fact.record()
                || p.input()["source_ref"] != source
                || p.input()["input_id"] != stored.identity()
                || p.input()["payload"]["order"] != stored.record()["payload"]["order"]
            {
                return Err(broker_error("RUNTIME_RECEIPT_RELATION"));
            }
            return broker::ApplicationReceipt::new(
                &stored,
                p.id().into(),
                p.payload_fingerprint().into(),
                broker::ApplicationStatus::Applied,
            )
            .map(Some);
        }
        Ok(None)
    }
    fn order_view(
        &self,
        c: &BrokerCommand,
    ) -> std::result::Result<Option<broker::OrderView>, broker::Error> {
        if c.scope() != &self.scope {
            return Err(broker_error("WRONG_SCOPE"));
        }
        let rows = self.db.records().map_err(broker_error)?;
        let Some(input) = rows
            .iter()
            .map(|r| r.prepared().input())
            .find(|v| v["op"] == "ADMIT" && v["payload"]["order"] == c.order())
        else {
            return Ok(None);
        };
        // 撤单的本地 PendingCancel 与最后已确认的场所状态可以同时存在。
        let Some(applied) = rows.iter().rev().find(|r| {
            let p = r.prepared().input();
            r.ready()
                && matches!(p["op"].as_str(), Some("ACCEPT" | "TERMINAL" | "FILL"))
                && p["payload"]["order"] == c.order()
        }) else {
            return Ok(None);
        };
        let projected = applied
            .prepared()
            .order_snapshot_data()
            .as_array()
            .and_then(|orders| {
                orders
                    .iter()
                    .map(|entry| &entry["snapshot"])
                    .find(|s| s["order_id"]["value"] == c.order())
            })
            .ok_or_else(|| broker_error("RUNTIME_PROJECTED_ORDER_MISSING"))?;
        let s = onlyalpha_domain::execution::OnlyOrderSnapshot::from_record(projected)
            .map_err(broker_error)?;
        let Some(venue) = s.venue_order_id() else {
            return Ok(None);
        };
        broker::OrderView::decode(&json!({"scope":self.scope.record(),"order":s.order_id().value(),"client":s.client_order_id().value(),"request":input["payload"]["request"],"venue":venue.value(),"filled":s.filled_quantity().value().to_string(),"status":s.status().as_str()})).map(Some)
    }
}
impl DurableEconomicOwner for FileOwner {
    fn binding(&self) -> &TradingBinding {
        &self.binding
    }
    fn confirmed_fact_position(&self) -> Result<RuntimeFactPosition> {
        self.recovered()?.confirmed_position().map_err(fail)
    }
    fn confirmed_recovery_facts(&self) -> Result<RecoveryFacts> {
        self.recovered()
    }
    fn confirmed_admission_input(&self, tx: &str, hash: &str) -> Result<Option<LiveInputStart>> {
        for e in self.db.read()?["rows"].as_array().unwrap() {
            let row = Record::decode(&e["record"])?;
            let p = row.prepared();
            if row.ready()
                && p.id() == tx
                && p.payload_fingerprint() == hash
                && p.input()["op"] == "ADMIT"
            {
                return parse_start(&e["input_marker"]["open"]).map(Some);
            }
        }
        Ok(None)
    }
    fn matches_dispatch_cut(
        &self,
        p: &RuntimeFactPosition,
        s: Option<&LiveInputStart>,
    ) -> Result<bool> {
        Ok(self.db.healthy && &self.head == p && s.is_none_or(|s| self.opened.as_ref() == Some(s)))
    }
    fn live_input_state(&self) -> Result<LiveInputState> {
        let v = self.db.read()?;
        let m = &v["marker"];
        if m.is_null() {
            return Ok(LiveInputState::Empty);
        }
        if let Some(s) = m.get("open") {
            return Ok(LiveInputState::Open(parse_start(s)?));
        }
        let s = &m["sealed"];
        let mut broker = Broker::recover(self.scope.clone(), &self.journal, 64).map_err(fail)?;
        let prefix = broker
            .journal_prefix(&self.journal, Some(uint(&s["broker_sequence"])?))
            .map_err(fail)?;
        if s["broker_hash"] != prefix.fingerprint() {
            return Err(fail("BROKER_PREFIX_CONFLICT"));
        }
        Ok(LiveInputState::Sealed(LiveInputSeal {
            start: parse_start(&s["start"])?,
            position: parse_checkpoint(&s["position"])?,
            checkpoint: s["checkpoint"].clone(),
            checkpoint_sha256: string(&s["checkpoint_sha256"])?.into(),
            broker_prefix: prefix,
            facts_after: parse_cut(&s["after"])?,
        }))
    }
    fn begin_live_input(&mut self, start: &LiveInputStart) -> Result<()> {
        if start.portfolio.is_some()
            || self.opened.is_some()
            || self.confirmed_fact_position()? != start.facts_before
        {
            return Err(fail("INPUT_START_CONFLICT"));
        }
        let mut data = self.db.read()?;
        data["marker"] = json!({"open":start_record(start)});
        self.db.write(&data)?;
        self.opened = Some(start.clone());
        Ok(())
    }
    fn seal_live_input(&mut self, s: &LiveInputSeal) -> Result<()> {
        if self.opened.as_ref() != Some(&s.start)
            || self.confirmed_fact_position()? != s.facts_after
        {
            return Err(fail("INPUT_SEAL_CONFLICT"));
        }
        let mut data = self.db.read()?;
        if data["marker"]["open"] != start_record(&s.start) {
            return Err(fail("INPUT_START_CONFLICT"));
        }
        data["marker"] = json!({"sealed":{"start":start_record(&s.start),"position":checkpoint(&s.position),"checkpoint":s.checkpoint,"checkpoint_sha256":s.checkpoint_sha256,"broker_sequence":s.broker_prefix.sequence(),"broker_hash":s.broker_prefix.fingerprint(),"after":fact_cut(&s.facts_after)}});
        self.db.write(&data)?;
        self.opened = None;
        Ok(())
    }
}
#[derive(Clone)]
pub(super) struct SpotOrder {
    pub instrument: OnlyInstrumentId,
    pub quantity: OnlyQuantity,
    pub reference: OnlyPrice,
    pub order_type: OnlyOrderType,
    pub at_ns: i64,
}
impl SpotOrder {
    fn limit_price(&self) -> Option<&onlyalpha_domain::numeric::OnlyDecimal> {
        (self.order_type == OnlyOrderType::Limit).then(|| self.reference.value())
    }
    fn market_record(&self) -> Value {
        json!({"instrument":self.instrument.to_string(),"at":self.at_ns,"close":self.reference.value().to_string()})
    }
}
pub struct Source {
    path: PathBuf,
    order: SpotOrder,
    pulled: bool,
}
impl Source {
    pub(super) fn has_pulled(&self) -> bool {
        self.pulled
    }
    fn original(&self) -> Result<MarketBar> {
        let bytes = fs::read(&self.path).map_err(fail)?;
        let value: Value = serde_json::from_slice(&bytes)?;
        if value != self.order.market_record() {
            return Err(fail("UNCONFIRMED_MARKET_INPUT"));
        }
        let position = MarketSourcePosition::new(
            onlyalpha_execution::digest(b"controlled-spot-bars"),
            1,
            onlyalpha_execution::digest(&bytes),
        )?;
        Ok(MarketBar::new(
            OnlyTimestamp::from_unix_nanos(uint(&value["at"])?.into()),
            vec![(
                string(&value["instrument"])?.parse().map_err(fail)?,
                [(
                    "close".into(),
                    Some(string(&value["close"])?.parse().map_err(fail)?),
                )]
                .into(),
            )],
        )?
        .with_source_position(position))
    }
}
impl TradingEventPort for Source {
    fn next_event(&mut self) -> Result<Option<TradingEvent>> {
        if self.pulled {
            return Ok(None);
        }
        self.pulled = true;
        Ok(Some(TradingEvent::Market(self.original()?)))
    }
    fn verify_market_input(&self, bar: &MarketBar) -> Result<()> {
        let old = self.original()?;
        if bar.source_position() != old.source_position()
            || bar.instruments() != old.instruments()
            || bar.cohort() != old.cohort()
            || bar.timestamp() != old.timestamp()
        {
            return Err(fail("MARKET_INPUT_MISMATCH"));
        }
        Ok(())
    }
    fn resume_after(&mut self, p: &MarketSourcePosition) -> Result<()> {
        if self.original()?.source_position() != Some(p) {
            return Err(fail("MARKET_PREFIX_MISMATCH"));
        }
        self.pulled = true;
        Ok(())
    }
}
pub struct Strategy(SpotOrder, usize);
impl StrategyPort for Strategy {
    fn decide(
        &self,
        instrument: &OnlyInstrumentId,
        _: &[NamedFactor],
        _: &ReadonlyAccountState,
    ) -> Result<Vec<OrderIntent>> {
        Ok(vec![
            OrderIntent::new(
                instrument.clone(),
                OnlyOrderSide::Buy,
                self.0.order_type,
                self.0.quantity.value().clone(),
                self.0.limit_price().cloned(),
                OnlyTimeInForce::Gtc,
                "spot-contract"
            )
            .map_err(fail)?;
            self.1
        ])
    }
}
pub fn assemble<G: AuthorizedLiveGateway<FileOwner>>(
    owner: FileOwner,
    gateway: G,
    count: usize,
) -> Result<TradingTask<Source, Strategy, LiveExecution<FileOwner, G>>> {
    let path = owner.db.root.join("source-bar");
    let order = owner.order.clone();
    if matches!(owner.live_input_state()?, LiveInputState::Empty)
        && !path.try_exists().map_err(fail)?
    {
        let mut f = File::create_new(&path).map_err(fail)?;
        f.write_all(&serde_json::to_vec(&order.market_record())?)
            .and_then(|_| f.sync_all())
            .map_err(fail)?;
    }
    let binding = owner.binding.clone();
    OnlyAlphaRuntime::new()?.live(
        &binding,
        vec![order.instrument.clone()],
        vec![NamedFactorExpr::compile("close", "$close")?],
        Source {
            path,
            order: order.clone(),
            pulled: false,
        },
        Strategy(order, count),
        LiveExecution::new(owner, gateway)?,
    )
}
