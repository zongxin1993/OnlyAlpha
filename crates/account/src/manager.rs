use crate::model::*;
use bigdecimal::Zero;
use onlyalpha_domain::execution_history::{CommandJournal, ExecutionHistory, TradeRelationMatch};
use serde_json::{Value, json};
use std::{borrow::Cow, collections::BTreeMap, sync::Arc};

// 复演仍逐条归一化。仅当原文与规范命令相同才共享不可变记录。
fn journal_record(
    command: Cow<'_, Value>,
    original: Option<&Arc<Value>>,
) -> Result<Arc<Value>, Error> {
    match original {
        Some(raw)
            if std::ptr::eq(raw.as_ref(), command.as_ref()) || raw.as_ref() == command.as_ref() =>
        {
            Ok(Arc::clone(raw))
        }
        Some(_) => Err(err("PERFORMANCE_HISTORY_CONFLICT")),
        None => Ok(Arc::new(command.into_owned())),
    }
}

#[cfg(test)]
std::thread_local! {
    pub(crate) static ADMISSION_MEASUREMENTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn admission_command_size(command: &Value) -> usize {
    #[cfg(test)]
    ADMISSION_MEASUREMENTS.with(|count| count.set(count.get() + 1));
    onlyalpha_json::compact_len(command)
}

fn next_economic_version(value: u64) -> Result<u64, Error> {
    value
        .checked_add(1)
        .ok_or_else(|| err("ACCOUNT_ECONOMIC_VERSION_OVERFLOW"))
}

pub(crate) fn command_aliases(command: &Value) -> Result<Vec<SemanticKey>, Error> {
    let p = &command["payload"];
    Ok(match text(&command["op"])? {
        "TRADE" => ["trade", "execution", "venue_trade", "fee_instruction"]
            .iter()
            .map(|f| key(f, p[f].as_str().expect("validated ID")))
            .collect(),
        "RESERVE" => vec![key("reservation", text(&p["reservation"])?)],
        "SPOT_RESERVE" => vec![key("spot_reservation", text(&p["order"])?)],
        "SPOT_RELEASE" => vec![key("spot_release", text(&p["order"])?)],
        "SPOT_TRADE" => vec![key("spot_trade", text(&p["trade"])?)],
        "CASH_CHANGE" => vec![
            key("change", text(&p["change"])?),
            key("source_fact", text(&p["source_fact"])?),
        ],
        "ECONOMIC" => vec![
            key("cashflow", text(&p["cashflow"])?),
            key("source_fact", text(&p["source_fact"])?),
        ],
        "MARGIN" => vec![key("margin", text(&p["command"]["id"])?)],
        "SETTLE" => vec![key("settlement", text(&p["instruction"])?)],
        "VALUATION" => vec![key("valuation", text(&p["intent"]["valuation"])?)],
        "BROKER" => vec![key("broker", text(&p["snapshot"])?)],
        _ => vec![],
    })
}

pub(crate) fn command_semantic(command: &Value) -> Result<String, Error> {
    let bytes = onlyalpha_json::compact_without_root_member(command, "command_id")
        .map_err(|_| err("ACCOUNT_COMMAND_ENCODING"))?;
    Ok(digest(&bytes))
}

pub(crate) fn position_trade_record(command: &Value) -> Value {
    let p = &command["payload"];
    let mut record = json!({"position_evidence":p["position_evidence"],"cause":command["cause"],"time":command["time"],"order":p["order"],"execution":p["execution"],"venue_trade":p["venue_trade"],"sequence":p["sequence"]});
    if let Some(evidence) = p.get("trade_evidence") {
        record["trade_evidence"] = evidence.clone();
    }
    record
}

#[derive(Clone)]
pub struct Manager {
    pub(crate) config: Value,
    pub(crate) precision: u8,
    pub(crate) state: State,
    pub(crate) checkpoint_version: u8,
    pub(crate) position_prefix: Option<onlyalpha_position::PositionPrefix>,
    matched_trades: TradeRelationMatch,
    // 仅在本轮分钟永续复演内复用，不写入账户原件。新建、恢复及绩效复演均从空态开始。
    valuation_replay: onlyalpha_position::ValuationReplay,
    // 由装配方传入，恢复时不能从首笔保证金原件反选历史模式。
    minute_margin_pin: Option<Value>,
    // Rebuildable canonical byte count; neither state nor source authority.
    pub(crate) journal_bytes: usize,
    // Pure canonical encoding of this immutable state, never a source proof.
    pub(crate) checkpoint_cache:
        std::sync::OnceLock<std::sync::Arc<crate::recovery::CachedCheckpoint>>,
}
impl Manager {
    pub fn new(config: Value) -> Result<Self, Error> {
        Self::configured(config, 4)
    }
    fn configured(mut config: Value, checkpoint_version: u8) -> Result<Self, Error> {
        if checkpoint_version == 6 && config["schema_version"] != 2 {
            return Err(err("ACCOUNT_FINITE_CASH_CONFIG"));
        }
        if config["schema_version"] == 3 && checkpoint_version != 5 {
            return Err(err("ACCOUNT_PERPETUAL_CHECKPOINT_FORMAT"));
        }

        let p = validate_config(&config)?;
        let cash = nonnegative(&config["initial_cash"], p)?;
        config["initial_cash"] = json!(formatted(&cash, p));
        let mut state = if config["schema_version"] == 4 {
            if checkpoint_version != 5 {
                return Err(err("ACCOUNT_SPOT_CHECKPOINT_FORMAT"));
            }
            let balances = crate::spot::SpotBalances::initial(&config, &cash)?;
            config["spot_balances"] = balances.initial_records();
            let mut state = State::new(Decimal::zero());
            state.spot = Some(balances);
            state
        } else {
            State::new(cash)
        };
        state.perpetual = config["account_type"] == "LINEAR_PERPETUAL";
        if checkpoint_version == 6 {
            state.journal = CommandJournal::Segmented(ExecutionHistory::new("ACCOUNT", &config));
        }
        Ok(Self {
            config,
            precision: p,
            state,
            checkpoint_version,
            position_prefix: None,
            matched_trades: TradeRelationMatch::default(),
            valuation_replay: onlyalpha_position::ValuationReplay::default(),
            minute_margin_pin: None,
            journal_bytes: 0,
            checkpoint_cache: std::sync::OnceLock::new(),
        })
    }
    /// Explicit bounded self-contained dictionary format. Existing `new` stays schema4.
    pub fn new_checkpoint5(config: Value) -> Result<Self, Error> {
        Self::configured(config, 5)
    }
    /// 仅接受绑定 Position 配置的有限现金账户，恢复时不会按原件自报版本切换。
    pub fn new_checkpoint6(config: Value) -> Result<Self, Error> {
        crate::finite::check_item(&config)?;
        Self::configured(config, 6)
    }
    /// 仅由持有冻结分钟输入绑定的回测装配。V5 保留原有命令和字典的完整可复核表示。
    pub fn new_minute_replay(config: Value) -> Result<Self, Error> {
        if !matches!(config["schema_version"].as_u64(), Some(3 | 4)) {
            return Err(err("ACCOUNT_MINUTE_CONFIGURATION"));
        }
        let mut owner = Self::new_checkpoint5(config)?;
        owner.state.journal =
            CommandJournal::Segmented(ExecutionHistory::new("ACCOUNT", &owner.config));
        Ok(owner)
    }
    /// 仅供已绑定冻结输入、按页保留维持保证金记录的分钟永续回放。
    pub fn new_minute_perpetual(config: Value, pin: &Value) -> Result<Self, Error> {
        fingerprint(pin)?;
        let mut owner = Self::new_minute_replay(config)?;
        if !owner.state.perpetual {
            return Err(err("ACCOUNT_MINUTE_CONFIGURATION"));
        }
        owner.minute_margin_pin = Some(pin.clone());
        Ok(owner)
    }
    pub(crate) fn fresh(&self) -> Result<Self, Error> {
        if let Some(pin) = &self.minute_margin_pin {
            return Self::new_minute_perpetual(self.config.clone(), pin);
        }
        if self.checkpoint_version == 5 && self.state.journal.is_segmented() {
            return Self::new_minute_replay(self.config.clone());
        }
        Self::configured(self.config.clone(), self.checkpoint_version)
    }
    pub fn snapshot(&self) -> Value {
        self.snapshot_for(&self.state)
    }
    fn snapshot_for(&self, state: &State) -> Value {
        let mut snapshot = state.snapshot(self.precision);
        for field in [
            "engine",
            "runtime",
            "account",
            "gateway",
            "generation",
            "currency",
            "account_type",
        ] {
            snapshot[field] = self.config[field].clone();
        }
        if state.perpetual {
            let collateral = &state.cash + &state.market_value;
            let maintenance = state.margin_total("maintenance");
            snapshot["collateral"] = json!(formatted(&collateral, self.precision));
            let current = !state.flags.contains("MAINTENANCE_UNAVAILABLE");
            snapshot["maintenance_status"] = json!(if current { "CURRENT" } else { "UNAVAILABLE" });
            snapshot["last_confirmed_maintenance"] = state.last_confirmed_maintenance.clone();
            if !current {
                snapshot["maintenance_required"] = Value::Null;
            }
            snapshot["maintenance_to_equity"] = if current && collateral > Decimal::zero() {
                json!(
                    (maintenance / collateral)
                        .with_scale_round(8, bigdecimal::RoundingMode::HalfEven)
                        .to_plain_string()
                )
            } else {
                Value::Null
            };
        }
        snapshot
    }
    pub fn reservation(&self, id: &str) -> Option<Value> {
        self.state.reservation(id).map(|r| r.record(self.precision))
    }
    /// Original accepted valuation intents in journal order. This borrowed data
    /// query neither encodes a checkpoint nor supplies a source or Ready proof.
    pub fn valuation_intents(&self) -> impl Iterator<Item = &Value> {
        self.state
            .journal
            .iter()
            .filter(|command| command["op"] == "VALUATION")
            .map(|command| &command["payload"]["intent"])
    }
    fn position_trades(&self) -> impl Iterator<Item = (&str, &Value)> {
        self.state
            .position_trades
            .iter()
            .map(|(id, row)| (id.as_str(), row))
    }
    fn trade_lineage(&self) -> BTreeMap<&str, &Value> {
        self.position_trades().collect()
    }
    /// 经济核对只借用已确认的现货成交和释放命令。估值命令由账户逐笔独立复演。
    pub fn spot_reconciliation(&self) -> Result<(Value, Vec<&Value>), Error> {
        let balances = self
            .state
            .spot
            .as_ref()
            .ok_or_else(|| err("ACCOUNT_SPOT_CONFIGURATION"))?;
        let commands = self
            .state
            .journal
            .iter()
            .map(|entry| entry.as_ref())
            .filter(|row| matches!(row["op"].as_str(), Some("SPOT_RELEASE" | "SPOT_TRADE")))
            .collect();
        Ok((balances.reservations_record(), commands))
    }

    pub fn state(&self) -> Value {
        let mut state = json!({
            "schema_version":1, "snapshot":self.snapshot(),
            "reservations":self.state.reservations.iter().chain(self.state.terminal_reservations.iter())
                .map(|(k,r)|(k.clone(),r.record(self.precision))).collect::<BTreeMap<_,_>>(),
            "receivables":self.state.receivables.iter().map(|(k,v)|(k.clone(),formatted(v,self.precision))).collect::<BTreeMap<_,_>>(),
            "margin":self.state.margin,
            "position_trades":self.trade_lineage(),
            "semantic":self.state.semantic.iter().map(|(key, fingerprint)| (semantic_key_text(key), fingerprint)).collect::<BTreeMap<_,_>>(),
            "broker":self.state.broker, "broker_sequence":self.state.broker_sequence,
            "differences":self.state.differences
        });
        state["margin_owner"] = self
            .state
            .margin_owner
            .as_ref()
            .map_or(Value::Null, |owner| owner.checkpoint());
        state["receipts"] = self.state.receipts.record();
        if let Some(balances) = &self.state.spot {
            state["spot_reservations"] = balances.reservations_record();
        }
        state
    }
    /// 仅由绑定的 Position 和冻结的来源原件推导资金费流水。
    pub fn apply_funding(
        &mut self,
        input: &Value,
        effect: &onlyalpha_position::FundingEffect,
    ) -> Result<Outcome, Error> {
        let flow = effect.record();
        if input["op"] != "ECONOMIC"
            || self.config["position_configuration"] != effect.position_configuration()
            || self.config["account"] != flow["account"]
            || !self.state.perpetual
        {
            return Err(err("ACCOUNT_FUNDING_PRODUCER_SCOPE"));
        }
        let mut command = input.clone();
        command["payload"] = json!({"schema_version":1,"cashflow":flow["cashflow"],"source_fact":flow["source_fact"],"amount":flow["amount"],"funding_source":effect.reference(),"trade_lineage":effect.account_lineage()});
        command["payload"]["kind"] = json!("FUNDING");
        command["payload"]["instrument"] = flow["instrument"].clone();
        // 已保留的同一原命令先走原幂等路径，不以未来成交改写旧 Funding。
        let original = self
            .state
            .journal
            .iter()
            .find(|c| {
                c["op"] == "ECONOMIC"
                    && c["payload"]["kind"] == "FUNDING"
                    && c["payload"]["cashflow"] == flow["cashflow"]
            })
            .cloned();
        if let Some(original) = original {
            let mut retained = original.as_ref().clone();
            retained["command_id"] = command["command_id"].clone();
            if retained != command {
                return Err(err("ACCOUNT_FUNDING_IDENTITY_CONFLICT"));
            }
            return self.apply_inner(&command);
        }
        if self.state.journal.iter().any(|c| {
            c["op"] == "TRADE"
                && c["payload"]["instrument"] == flow["instrument"]
                && c["payload"]["trade"]
                    .as_str()
                    .is_none_or(|id| self.state.position_trades.get(id).is_none())
        }) || effect.account_lineage() != hash(&serde_json::to_value(self.trade_lineage())?)
        {
            return Err(err("ACCOUNT_FUNDING_SOURCE_RELATION"));
        }
        self.apply_inner(&command)
    }
    /// 显式永续 TRADE 的原输入身份只由实际已应用的 Position 成交签发。
    pub fn apply_position_trade(
        &mut self,
        input: &Value,
        original: &onlyalpha_position::TradeEvidence,
    ) -> Result<Outcome, Error> {
        let evidence = original
            .verify_projection(&self.config, input, false)
            .map_err(|e| Error(e.0))?;
        let mut command = input.clone();
        if command["payload"]
            .get("trade_evidence")
            .is_some_and(|old| old != evidence)
        {
            return Err(err("ACCOUNT_TRADE_EVIDENCE_CONFLICT"));
        }
        command["payload"]["trade_evidence"] = json!(evidence);
        self.apply_inner(&command)
    }
    pub fn apply(&mut self, input: &Value) -> Result<Outcome, Error> {
        if self.state.perpetual && input["op"] == "TRADE" {
            return Err(err("ACCOUNT_TRADE_PRODUCER_REQUIRED"));
        }
        if self.state.perpetual
            && input["op"] == "ECONOMIC"
            && input["payload"]["kind"] == "FUNDING"
        {
            return Err(err("ACCOUNT_FUNDING_PRODUCER_REQUIRED"));
        }

        if input["op"] == "VALUATION" {
            return Err(err("ACCOUNT_VALUATION_PRODUCER_REQUIRED"));
        }
        if input["op"] == "MARGIN" {
            return Err(err("ACCOUNT_MARGIN_PRODUCER_REQUIRED"));
        }
        self.apply_inner(input)
    }
    pub fn apply_valuation(
        &mut self,
        input: &Value,
        effect: &onlyalpha_position::ValuationEffect,
    ) -> Result<Outcome, Error> {
        if input["op"] != "VALUATION" {
            return Err(err("ACCOUNT_VALUATION_OP"));
        }
        if (self.checkpoint_version == 6) != effect.position_prefix().is_some() {
            return Err(err("ACCOUNT_VALUATION_FORMAT"));
        }
        if self.checkpoint_version == 6 {
            return self.apply_command(input, Some(effect));
        }
        let mut command = input.clone();
        command["payload"] = effect.replay_input();
        let original = Arc::new(command);
        self.apply_original(&original, Some(effect), Some(&original))
    }
    pub fn apply_margin(
        &mut self,
        input: &Value,
        effect: &onlyalpha_margin::Effect,
    ) -> Result<Outcome, Error> {
        if input["op"] != "MARGIN" {
            return Err(err("ACCOUNT_MARGIN_OP"));
        }
        let mut command = input.clone();
        command["payload"] = effect.replay_input();
        self.apply_inner(&command)
    }
    // Shared exact parser/normalizer for actual apply and a prospective budget read.
    pub(crate) fn checked_command<'a>(
        &self,
        input: &'a Value,
    ) -> Result<(Cow<'a, Value>, String, num_bigint::BigInt, String), Error> {
        if self.checkpoint_version == 6 {
            crate::finite::check_item(input)?;
        } else if onlyalpha_json::compact_len(input)
            > if input["op"] == "VALUATION" {
                32 * 1024 * 1024
            } else {
                16384
            }
        {
            return Err(err("ACCOUNT_COMMAND_BOUND"));
        }
        self.normalize_command(Cow::Borrowed(input))
    }
    fn normalize_command<'a>(
        &self,
        mut command: Cow<'a, Value>,
    ) -> Result<(Cow<'a, Value>, String, num_bigint::BigInt, String), Error> {
        let r = row(
            &command,
            &[
                "engine",
                "runtime",
                "account",
                "gateway",
                "generation",
                "command_id",
                "cause",
                "time",
                "op",
                "payload",
            ],
        )?;
        for f in ["engine", "runtime", "account", "gateway", "generation"] {
            if r[f] != self.config[f] {
                return Err(err("ACCOUNT_CONTEXT_CONFLICT"));
            }
        }
        let cid = id(&r["command_id"])?;
        fingerprint(&r["cause"])?;
        let t = time(&r["time"])?;
        let op = text(&r["op"])?.to_owned();
        if self.state.spot.is_some() != op.starts_with("SPOT_") {
            return Err(err("ACCOUNT_SPOT_PROFILE"));
        }
        if op == "TRADE" && self.state.perpetual != r["payload"].get("trade_evidence").is_some() {
            return Err(err("ACCOUNT_TRADE_EVIDENCE_PROFILE"));
        }
        if op == "VALUATION" {
            let source = if self.checkpoint_version == 6 {
                "position_ref"
            } else {
                "position"
            };
            row(&r["payload"], &[source, "intent"])?;
        } else if op == "MARGIN" {
            // 与估值一样，生产者原件没有可改写的金额字段。入账时由 margin_effect 逐项重演。
            row(
                &r["payload"],
                &["config", "capacity", "before_hash", "command", "after_hash"],
            )?;
        } else {
            let payload = normalize_payload(&op, &r["payload"], self.precision)?;
            command = Cow::Owned(crate::recovery::with_payload(&command, payload)?);
        }
        if self.checkpoint_version == 6
            && op == "TRADE"
            && command["payload"]["terminal_fill"] != true
        {
            return Err(err("ACCOUNT_FINITE_WHOLE_FILL_REQUIRED"));
        }
        Ok((command, cid, t, op))
    }
    fn require_admission_capacity(&self, command_bytes: usize) -> Result<(), Error> {
        let count = self.state.journal.len();
        if self.state.journal.is_segmented() {
            return self.check_finite_append(command_bytes);
        }
        if count >= MAX_COMMANDS {
            return Err(err("ACCOUNT_JOURNAL_BOUND"));
        }
        // Checkpoint expansion includes commas. Admission sums commands only.
        let net_bytes = self
            .journal_bytes
            .checked_sub(count.saturating_sub(1))
            .and_then(|size| size.checked_add(command_bytes));
        if net_bytes.is_none_or(|size| size > 4 * 1024 * 1024) {
            return Err(err("ACCOUNT_JOURNAL_BOUND"));
        }
        Ok(())
    }
    /// Capacity observation for a new RESERVE, not admission or commit permission.
    /// Uses the same command checks, normalization and journal limit as apply.
    pub fn check_new_reservation_capacity(&self, input: &Value) -> Result<(), Error> {
        let (command, cid, _, op) = self.checked_command(input)?;
        if op != "RESERVE" || self.state.receipts.get(&cid).is_some() {
            return Err(err("ACCOUNT_NEW_RESERVATION_REQUIRED"));
        }
        self.require_admission_capacity(admission_command_size(&command))
    }
    pub(crate) fn apply_inner(&mut self, input: &Value) -> Result<Outcome, Error> {
        self.apply_command(input, None)
    }
    fn apply_command(
        &mut self,
        input: &Value,
        valuation: Option<&onlyalpha_position::ValuationEffect>,
    ) -> Result<Outcome, Error> {
        self.apply_original(input, valuation, None)
    }
    pub(crate) fn replay_minute_command(
        &mut self,
        original: &std::sync::Arc<Value>,
    ) -> Result<Outcome, Error> {
        self.apply_original(original, None, Some(original))
    }
    fn apply_original(
        &mut self,
        input: &Value,
        valuation: Option<&onlyalpha_position::ValuationEffect>,
        original: Option<&std::sync::Arc<Value>>,
    ) -> Result<Outcome, Error> {
        #[cfg(test)]
        crate::recovery::ACCOUNT_COMMAND_REPLAYS.with(|count| count.set(count.get() + 1));
        let (checked, encoded) = if self.checkpoint_version == 6 && input["op"] == "VALUATION" {
            let mut command = Cow::Borrowed(input);
            if let Some(effect) = valuation
                && input.get("payload") != Some(effect.replay_input_ref())
            {
                // 即使调用方的占位内容会被替换，原命令也必须满足单件预算。
                crate::finite::check_item(input)?;
                command.to_mut()["payload"] = effect.replay_input();
            }
            // 只有这类命令的规范化不改写任何字段，受限编码即为回执原文。
            let encoded = crate::finite::encode_item(&command)?;
            (self.normalize_command(command)?, encoded)
        } else {
            let checked = self.checked_command(input)?;
            let encoded = onlyalpha_json::compact_bytes(&checked.0);
            (checked, encoded)
        };
        let (command, cid, t, operation) = checked;
        let op = operation.as_str();
        if self.checkpoint_version == 6 && encoded.len() > crate::finite::MAX_COMMAND {
            return Err(err("ACCOUNT_TECHNICAL_COMMAND_BYTES"));
        }
        let h = digest(&encoded);
        if let Some(old) = self.state.receipts.get(&cid) {
            return Ok(outcome(if old == &h {
                Status::Duplicate
            } else {
                Status::Conflict
            }));
        }
        let admission = matches!(op, "RESERVE" | "CASH_CHANGE" | "SPOT_RESERVE")
            || (op == "MARGIN" && command["payload"]["command"]["action"] == "RESERVE");
        if self.state.journal.is_segmented() && encoded.len() > MAX_CHECKPOINT {
            return Err(err("ACCOUNT_COMMAND_BOUND"));
        }
        if admission || self.state.journal.is_segmented() {
            self.require_admission_capacity(encoded.len())?;
        }
        let p = &command["payload"];
        let aliases = command_aliases(&command)?;
        // 现货估值只更新汇率和版本。校验期间不复制随历史增长的日志和回执页表。
        if op == "SPOT_VALUATION"
            && self.checkpoint_version == 5
            && self.state.journal.is_segmented()
            && self.state.spot.is_some()
            && aliases.is_empty()
        {
            let bytes = self
                .journal_bytes
                .checked_add(encoded.len())
                .and_then(|n| n.checked_add(usize::from(!self.state.journal.is_empty())))
                .ok_or_else(|| err("ACCOUNT_CHECKPOINT_BOUND"))?;
            let journal = std::mem::replace(
                &mut self.state.journal,
                CommandJournal::Continuous(Vec::new()),
            );
            let receipts = std::mem::take(&mut self.state.receipts);
            let mut candidate = self.state.clone();
            self.state.journal = journal;
            self.state.receipts = receipts;
            let status = Self::transition_spot(&mut candidate, op, p, &t)?;
            let sequence = self
                .state
                .sequence
                .checked_add(1)
                .ok_or_else(|| err("ACCOUNT_SEQUENCE_OVERFLOW"))?;
            candidate.now = Some(t);
            candidate.sequence = sequence;
            candidate.validate(false)?;
            let mut fact =
                json!({"schema_version":1,"sequence":sequence,"cause":input["cause"],"op":op});
            fact["snapshot"] = self.snapshot_for(&candidate);
            let record = journal_record(command, original)?;
            self.state.receipts.bind_after(cid, h, || {
                self.state.journal.try_push(record, None, sequence)
            })?;
            self.state.spot = candidate.spot;
            self.state.economic_version = candidate.economic_version;
            self.state.sequence = sequence;
            self.state.now = candidate.now;
            self.journal_bytes = bytes;
            self.checkpoint_cache = std::sync::OnceLock::new();
            return Ok(Outcome {
                status,
                fact: Some(fact),
            });
        }
        let sh = command_semantic(&command)?;
        let known: Vec<_> = aliases
            .iter()
            .filter_map(|a| self.state.semantic.get(a))
            .collect();
        if known.iter().any(|old| *old != &sh) {
            return Ok(outcome(Status::Conflict));
        }
        let duplicate = !known.is_empty();
        let mut candidate = Self {
            config: self.config.clone(),
            precision: self.precision,
            state: self.state.clone(),
            checkpoint_version: self.checkpoint_version,
            position_prefix: self.position_prefix.clone(),
            matched_trades: self.matched_trades.clone(),
            valuation_replay: self.valuation_replay.clone(),
            minute_margin_pin: self.minute_margin_pin.clone(),
            journal_bytes: self.journal_bytes,
            checkpoint_cache: std::sync::OnceLock::new(),
        };
        let status = if duplicate {
            Status::Duplicate
        } else {
            if op == "MARGIN" && candidate.state.perpetual {
                let cause = text(&command["cause"])?;
                if candidate
                    .state
                    .maintenance_origin
                    .as_ref()
                    .is_none_or(|(old, _)| old != cause)
                {
                    candidate.state.maintenance_origin = Some((
                        cause.into(),
                        candidate.state.last_confirmed_maintenance.clone(),
                    ));
                }
            }
            candidate.transition(op, p, &t, valuation)?
        };
        if op == "TRADE" && status == Status::Applied {
            candidate
                .state
                .position_trades
                .bind(id(&p["trade"])?, position_trade_record(&command))?;
        }
        if status != Status::Duplicate {
            candidate.state.sequence = candidate
                .state
                .sequence
                .checked_add(1)
                .ok_or_else(|| err("ACCOUNT_SEQUENCE_OVERFLOW"))?;
            candidate.state.now = Some(
                candidate
                    .state
                    .now
                    .as_ref()
                    .map_or(t.clone(), |old| old.max(&t).clone()),
            );
        }
        candidate.state.receipts.bind(cid, h)?;
        for a in aliases {
            candidate.state.semantic.bind(a, sh.clone())?;
        }
        candidate.journal_bytes = candidate
            .journal_bytes
            .checked_add(encoded.len())
            .and_then(|size| size.checked_add(usize::from(!candidate.state.journal.is_empty())))
            .ok_or_else(|| err("ACCOUNT_CHECKPOINT_BOUND"))?;
        candidate.state.journal.try_push(
            journal_record(command, original)?,
            None,
            candidate.state.sequence,
        )?;
        let perpetual = candidate.config["account_type"] == "LINEAR_PERPETUAL";
        if perpetual {
            if candidate.state.available() < Decimal::zero()
                || &candidate.state.cash + &candidate.state.market_value
                    < candidate.state.margin_total("maintenance")
            {
                candidate.state.flags.insert("INSUFFICIENT_MARGIN".into());
            } else {
                candidate.state.flags.remove("INSUFFICIENT_MARGIN");
            }
        }
        candidate.state.validate(perpetual)?;
        if candidate.checkpoint_version == 5 && !candidate.state.journal.is_segmented() {
            crate::recovery::check_expanded_size(
                &candidate.config,
                &candidate.state(),
                candidate.journal_bytes,
            )?;
        }
        if candidate.checkpoint_version == 6 {
            // 这两类命令已校验预留编号且不改写原编号。卖出成交没有现金预留。
            if status == Status::Applied
                && matches!(op, "RELEASE" | "TRADE")
                && let Some(id) = input["payload"]["reservation"].as_str()
            {
                candidate.state.archive_terminal_reservation(id)?;
            }
            candidate.check_finite_indexes()?;
        } else if admission {
            candidate.state.validate_admission()?;
            if !candidate.state.journal.is_segmented()
                && candidate.checkpoint()?.0.len() > MAX_CHECKPOINT
            {
                return Err(err("ACCOUNT_CHECKPOINT_BOUND"));
            }
        }

        let fact = if status == Status::Applied {
            let mut fact = json!({"schema_version":1,"sequence":candidate.state.sequence,"cause":input["cause"],"op":op});
            fact["snapshot"] = candidate.snapshot();
            Some(fact)
        } else {
            None
        };
        *self = candidate;
        Ok(Outcome { status, fact })
    }
    fn transition_spot(
        state: &mut State,
        op: &str,
        p: &Value,
        t: &num_bigint::BigInt,
    ) -> Result<Status, Error> {
        if state.now.as_ref().is_some_and(|old| t < old) {
            return Err(err("ACCOUNT_TIME_REGRESSION"));
        }
        let spot = state
            .spot
            .as_mut()
            .ok_or_else(|| err("ACCOUNT_SPOT_PROFILE"))?;
        spot.apply(op, p)?;
        state.economic_version = next_economic_version(state.economic_version)?;
        Ok(Status::Applied)
    }

    fn transition(
        &mut self,
        op: &str,
        p: &Value,
        t: &num_bigint::BigInt,
        valuation: Option<&onlyalpha_position::ValuationEffect>,
    ) -> Result<Status, Error> {
        if self.state.spot.is_some() {
            return Self::transition_spot(&mut self.state, op, p, t);
        }
        if op != "TRADE" && op != "BROKER" && self.state.now.as_ref().is_some_and(|old| t < old) {
            return Err(err("ACCOUNT_TIME_REGRESSION"));
        }
        match op {
            "MARGIN" => self.margin_effect(p)?,
            "RESERVE" => self.reserve(p)?,
            "STAGE" => self.stage(p)?,
            "RELEASE" => return self.release(p),
            "TRADE" => return self.trade(p, t),
            "BROKER" => return self.observe_broker(p, t),
            "CASH_CHANGE" => {
                let amount = nonnegative(&p["amount"], self.precision)?;
                match text(&p["kind"])? {
                    "DEPOSIT" => self.state.cash += amount,
                    "WITHDRAWAL" => {
                        if !self.state.flags.is_empty() || amount > self.state.withdrawable() {
                            return Err(err("ACCOUNT_WITHDRAWAL_BLOCKED"));
                        }
                        self.state.cash -= amount;
                    }
                    _ => return Err(err("ACCOUNT_CASH_CHANGE_KIND")),
                }
                self.state.economic_version = next_economic_version(self.state.economic_version)?;
            }
            "ECONOMIC" => {
                let amount = money(&p["amount"], self.precision)?;
                match text(&p["kind"])? {
                    "REALIZED_PNL" | "VARIATION_MARGIN" => self.state.realized += &amount,
                    "FUNDING" => {}
                    _ => return Err(err("ACCOUNT_ECONOMIC_KIND")),
                }
                self.state.cash += amount;
                self.state.economic_version = next_economic_version(self.state.economic_version)?;
            }
            "SETTLE" => {
                let source = text(&p["source_trade"])?;
                let amount = nonnegative(&p["amount"], self.precision)?;
                let left = self
                    .state
                    .receivables
                    .get_mut(source)
                    .ok_or_else(|| err("ACCOUNT_SETTLEMENT_SOURCE_UNKNOWN"))?;
                if amount <= Decimal::zero() || amount > *left {
                    return Err(err("ACCOUNT_SETTLEMENT_AMOUNT"));
                }
                *left -= amount;
                self.state.economic_version = next_economic_version(self.state.economic_version)?;
            }
            "VALUATION" => {
                let restored;
                let result = if self.checkpoint_version == 6 {
                    let effect =
                        valuation.ok_or_else(|| err("ACCOUNT_VALUATION_PRODUCER_REQUIRED"))?;
                    let prefix = effect
                        .position_prefix()
                        .ok_or_else(|| err("ACCOUNT_VALUATION_FORMAT"))?;
                    if self
                        .position_prefix
                        .as_ref()
                        .is_some_and(|old| !prefix.continues(old))
                    {
                        return Err(err("ACCOUNT_POSITION_PREFIX_CONFLICT"));
                    }
                    let fields = effect
                        .finite_valuation_for(&self.state.position_trades, &mut self.matched_trades)
                        .ok_or_else(|| err("ACCOUNT_VALUATION_SOURCE_RELATION"))?;
                    self.position_prefix = Some(prefix.clone());
                    fields
                } else {
                    let effect = if self.state.perpetual && self.state.journal.is_segmented() {
                        self.valuation_replay.rederive(p)
                    } else {
                        onlyalpha_position::ValuationEffect::rederive(p)
                    };
                    restored = effect.map_err(|e| err(&e.to_string()))?.record();
                    &restored
                };
                let intent = &result["intent"];
                for f in [
                    "engine",
                    "runtime",
                    "account",
                    "gateway",
                    "generation",
                    "currency",
                ] {
                    if result["scope"][f] != self.config[f] {
                        return Err(err("ACCOUNT_VALUATION_OWNER"));
                    }
                }
                if result["configuration"] != self.config["position_configuration"]
                    || (self.checkpoint_version != 6
                        && !result["trades"].as_object().is_some_and(|trades| {
                            trades.len() == self.state.position_trades.len()
                                && self
                                    .position_trades()
                                    .all(|(id, trade)| trades.get(id) == Some(trade))
                        }))
                {
                    return Err(err("ACCOUNT_VALUATION_SOURCE_RELATION"));
                }
                let v = uint(&intent["version"])?;
                if v <= self.state.valuation_version
                    || uint(&intent["economic_version"])? != self.state.economic_version
                    || time(&intent["time"])? != *t
                {
                    return Err(err("ACCOUNT_VALUATION_BASIS"));
                }
                self.state.market_value = if self.config["account_type"] == "LINEAR_PERPETUAL" {
                    money(&result["market_value"], self.precision)?
                } else {
                    nonnegative(&result["market_value"], self.precision)?
                };
                self.state.unrealized = analytical(&result["unrealized_pnl"])?;
                self.state.valuation_version = v;
                self.state.position_evidence = Some(text(&intent["position_evidence"])?.into());
            }
            _ => return Err(err("ACCOUNT_OP_UNSUPPORTED")),
        }
        Ok(Status::Applied)
    }
    fn trade(&mut self, p: &Value, t: &num_bigint::BigInt) -> Result<Status, Error> {
        let seq = uint(&p["sequence"])?;
        if self.state.trade_sequence.is_some_and(|old| seq <= old)
            || self.state.now.as_ref().is_some_and(|old| t < old)
        {
            self.state.flags.insert("STALE_TRADE".into());
            return Ok(Status::Stale);
        }
        let notional = nonnegative(&p["notional"], self.precision)?;
        let charges = nonnegative(&p["charges"], self.precision)?;
        let rebates = nonnegative(&p["rebates"], self.precision)?;
        let fee = &charges - &rebates;
        let realized = analytical(&p["realized_pnl_delta"])?;
        let credit = if self.state.perpetual {
            if !p["reservation"].is_null() {
                self.consume(p, &charges)?;
            }
            let credit = &realized - &fee;
            self.state.cash += &credit;
            credit
        } else {
            match text(&p["side"])? {
                "BUY" => {
                    if realized != Decimal::zero() {
                        return Err(err("ACCOUNT_BUY_REALIZED_PNL"));
                    }
                    let principal = notional.clone();
                    let debit = &principal + &fee;
                    self.consume(p, &(&principal + &charges))?;
                    self.state.cash -= &debit;
                    -debit
                }
                "SELL" => {
                    if !p["reservation"].is_null() {
                        return Err(err("ACCOUNT_SELL_CASH_RESERVATION"));
                    }
                    let credit = &notional - &fee;
                    self.state.cash += &credit;
                    credit
                }
                _ => return Err(err("ACCOUNT_TRADE_SIDE")),
            }
        };
        if !boolean(&p["cash_withdrawable"])? && credit > Decimal::zero() {
            self.state.receivables.insert(id(&p["trade"])?, credit);
        }
        self.state.realized += realized;
        self.state.fees += fee;
        self.state.market_value += money(&p["market_value_delta"], self.precision)?;
        self.state.unrealized = analytical(&p["unrealized_pnl"])?;
        self.state.realized_rounding_adjustment = analytical(&p["realized_rounding_adjustment"])?;
        self.state.position_evidence = Some(text(&p["position_evidence"])?.into());
        self.state.trade_sequence = Some(seq);
        self.state.economic_version = next_economic_version(self.state.economic_version)?;
        Ok(Status::Applied)
    }
}

impl Manager {
    fn margin_effect(&mut self, proof: &Value) -> Result<(), Error> {
        if proof["config"].get("observation_capacity").is_some() != self.state.perpetual
            || proof["config"].get("minute_input_pin") != self.minute_margin_pin.as_ref()
        {
            return Err(err("ACCOUNT_MARGIN_CONFIGURATION"));
        }
        let capacity = usize::try_from(uint(&proof["capacity"])?)
            .map_err(|_| err("ACCOUNT_MARGIN_CAPACITY"))?;
        // 只从本账户的已验证状态继续。冷恢复仍从空账户按原命令重建，
        // 不能直接采用提交方提供的保证金快照或计算结果。
        let mut owner = match self.state.margin_owner.as_deref() {
            Some(previous) if previous.matches_context(&proof["config"], capacity) => {
                previous.clone()
            }
            previous => {
                let initial = onlyalpha_margin::Manager::new(proof["config"].clone(), capacity)
                    .map_err(|e| err(&e.to_string()))?;
                if previous.is_some() {
                    return Err(err("MARGIN_CHECKPOINT_CONTEXT"));
                }
                initial
            }
        };
        if proof["before_hash"] != owner.checkpoint_digest() {
            return Err(err("ACCOUNT_MARGIN_PRODUCER_BEFORE"));
        }
        let effect = owner
            .apply(&proof["command"])
            .map_err(|e| err(&e.to_string()))?;
        if proof["after_hash"] != owner.checkpoint_digest() {
            return Err(err("ACCOUNT_MARGIN_PRODUCER_AFTER"));
        }
        let result = effect.record();
        self.margin_projection(
            &json!({"before":result["projection_before"],"after":result["projection_after"]}),
        )?;
        if self.state.perpetual {
            if matches!(
                proof["command"]["action"].as_str(),
                Some("MARK_MAINTENANCE" | "RELEASE_OCCUPIED")
            ) && self
                .state
                .margin
                .values()
                .all(|r| r.get("observation_gap").is_none())
            {
                self.state.flags.remove("MAINTENANCE_UNAVAILABLE");
            }
            if result["after"]["observation_gap"].is_object()
                && self.state.flags.insert("MAINTENANCE_UNAVAILABLE".into())
            {
                // Earlier reservations in this same input may already have been repriced.
                self.state.last_confirmed_maintenance = self
                    .state
                    .maintenance_origin
                    .as_ref()
                    .expect("validated Margin cause")
                    .1
                    .clone();
            }
            if !self.state.flags.contains("MAINTENANCE_UNAVAILABLE")
                && matches!(
                    proof["command"]["action"].as_str(),
                    Some("OCCUPY" | "RELEASE_OCCUPIED" | "MARK_MAINTENANCE")
                )
            {
                self.state.last_confirmed_maintenance = json!({"amount":formatted(&self.state.margin_total("maintenance"),self.precision),"time":proof["command"]["time"],"source_ref":proof["command"]["source_ref"]});
            }
        }
        self.state.margin_owner = Some(std::sync::Arc::new(owner));
        Ok(())
    }
    // Only called with a projection re-derived by the canonical Margin producer.
    // Margin owns decimal/conservation/version/quantity checks; Account owns
    // owner/currency binding and account-wide funding admission.
    fn margin_projection(&mut self, p: &Value) -> Result<(), Error> {
        let after = &p["after"];
        for field in ["engine", "runtime", "account", "gateway", "generation"] {
            if after["scope"][field] != self.config[field] {
                return Err(err("ACCOUNT_MARGIN_OWNER"));
            }
        }
        if after["currency"] != self.config["currency"] {
            return Err(err("ACCOUNT_MARGIN_CONTEXT"));
        }
        let key = text(&after["id"])?;
        let before = self.state.margin.get(key).cloned().unwrap_or(Value::Null);
        if p["before"] != before {
            return Err(err("ACCOUNT_MARGIN_BEFORE"));
        }
        if before.is_null()
            && (!self.state.flags.is_empty()
                || nonnegative(&after["reserved"], self.precision)? > self.state.withdrawable())
        {
            return Err(err("ACCOUNT_MARGIN_ADMISSION"));
        }
        self.state.margin.insert(key.into(), after.clone());
        self.state.economic_version = next_economic_version(self.state.economic_version)?;
        Ok(())
    }
}
