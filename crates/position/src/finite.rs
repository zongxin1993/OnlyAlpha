//! 单标的有限现金持仓。原始命令按段共享，外部仍编码完整 checkpoint2。
use crate::{Manager, model::*};
use onlyalpha_domain::execution_history::{ExecutionHistory, ReceiptIndex};
use serde_json::{Value, json};
use std::sync::{Arc, OnceLock};

pub(crate) const ITEM_LIMITS: onlyalpha_json::JsonLimits =
    onlyalpha_domain::execution_history::checkpoint_limits(16 << 10);

pub(crate) fn check_item(value: &Value) -> Result<(), Error> {
    onlyalpha_json::check_encoding_limits(value, &ITEM_LIMITS)
        .and_then(|()| onlyalpha_json::validate_record(value))
        .map_err(|_| err("POSITION_TECHNICAL_COMMAND_LIMIT"))
}

/// 由 Position 生成的连续原件前缀。外部只能读取，不能自行构造或追加。
#[derive(Clone, Debug)]
pub struct PositionPrefix {
    config: Arc<Value>,
    configuration: String,
    commands: ExecutionHistory,
    journal_digest: crate::checkpoint::JournalDigest,
    checkpoint_digest: OnceLock<String>,
    prefix: String,
    trade_digest: String,
    trades: ReceiptIndex<String, Value>,
}

impl PositionPrefix {
    fn new(config: &Value) -> Result<Self, Error> {
        let configuration = hash(config);
        Ok(Self {
            config: Arc::new(config.clone()),
            commands: ExecutionHistory::new("POSITION", config),
            journal_digest: crate::checkpoint::JournalDigest::new(config)?,
            checkpoint_digest: OnceLock::new(),
            prefix: hash(&json!(["POSITION", 1, configuration])),
            trade_digest: hash(&json!(["POSITION_TRADES", 1, configuration])),
            configuration,
            trades: ReceiptIndex::default(),
        })
    }

    pub(crate) fn append(
        &mut self,
        command: &Value,
        fact: &Value,
        applied: bool,
        version: u64,
    ) -> Result<(), Error> {
        self.journal_digest
            .append(command, self.commands.is_empty())?;
        self.checkpoint_digest.take();
        self.commands
            .try_push(Arc::new(command.clone()), None, version)?;
        self.prefix = hash(&json!([self.prefix, version, fact["input_fingerprint"]]));
        if applied && command["op"] == "TRADE" {
            let p = &command["payload"];
            let trade = id(&p["trade"])?;
            if self.trades.get(&trade).is_some() {
                return Err(err("POSITION_TRADE_RELATION_CONFLICT"));
            }
            let relation = crate::funding::account_trade_relation(command, fact);
            self.trade_digest = hash(&json!([self.trade_digest, trade, relation]));
            self.trades.bind(trade, relation)?;
        }
        Ok(())
    }

    pub(crate) fn trade_records(&self) -> Value {
        Value::Object(
            self.trades
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        )
    }

    pub(crate) fn matches_trades(
        &self,
        trades: &ReceiptIndex<String, Value>,
        checked: &mut onlyalpha_domain::execution_history::TradeRelationMatch,
    ) -> bool {
        checked.verify(&self.trades, trades)
    }

    pub(crate) fn reference(&self, checkpoint: &Value) -> Value {
        json!({"schema_version":1,"configuration":self.configuration,
            "first":usize::from(!self.commands.is_empty()),"last":self.commands.len(),
            "state_version":self.commands.len(),"prefix":self.prefix,
            "trade_lineage":self.trade_digest,"checkpoint":checkpoint})
    }

    /// 允许重复估值同一状态；新增事实只能接在逐项相同的原件之后。
    pub fn continues(&self, earlier: &Self) -> bool {
        if self.config != earlier.config || self.commands.len() < earlier.commands.len() {
            return false;
        }
        let Some(last) = earlier.commands.len().checked_sub(1) else {
            return true;
        };
        // 此处的私有历史仅由 append 逐条新建 Arc，不能替换或重用旧命令。
        // 共享同一末条说明克隆时已共享整个前缀。独立重放仍须逐条比较。
        if earlier
            .commands
            .get(last)
            .zip(self.commands.get(last))
            .is_some_and(|(a, b)| Arc::ptr_eq(a, b))
        {
            return true;
        }
        earlier
            .commands
            .iter()
            .zip(self.commands.iter())
            .all(|(a, b)| Arc::ptr_eq(a, b) || a == b)
    }

    /// 只包含一份连续原件。Account 以其独立绑定的配置摘要验证这份字典项。
    pub fn record(&self) -> Value {
        let mut entry = json!({"schema_version":1,"config":self.config.as_ref(),
            "last":self.commands.len(),"prefix":self.prefix});
        entry["segments"] = self.commands.segments();
        entry
    }
}

impl Manager {
    /// 仅由已核实的有限现金整笔成交模型选择，禁止按待恢复记录推断。
    pub fn new_finite_cash(config: Value) -> Result<Self, Error> {
        check_item(&config)?;
        let mut owner = Self::new(config)?;
        if owner.config["schema_version"] != 1
            || owner.clusters.len() != 1
            || owner.instruments.len() != 1
            || owner.instruments.values().any(|spec| spec.multiplier != 1)
        {
            return Err(err("POSITION_FINITE_CASH_CONFIG"));
        }
        owner.finite = Some(PositionPrefix::new(&owner.config)?);
        Ok(owner)
    }

    /// 返回与 `checkpoint` 相同的完整规范摘要。它本身不提供恢复原件或交易授权。
    pub fn checkpoint_fingerprint(&self) -> Result<String, Error> {
        if let Some(cached) = self.checkpoint_cache.get() {
            return Ok(cached.fingerprint.clone());
        }
        let Some(prefix) = &self.finite else {
            return self.checkpoint_record().map(|(_, digest)| digest);
        };
        if let Some(digest) = prefix.checkpoint_digest.get() {
            return Ok(digest.clone());
        }
        let digest = prefix.journal_digest.clone().finish(self)?;
        let _ = prefix.checkpoint_digest.set(digest.clone());
        Ok(digest)
    }

    pub(crate) fn journal(&self) -> impl DoubleEndedIterator<Item = &Value> {
        self.state
            .journal
            .iter()
            .chain(
                self.minute
                    .iter()
                    .flat_map(|history| history.iter().map(Arc::as_ref)),
            )
            .chain(
                self.finite
                    .iter()
                    .flat_map(|prefix| prefix.commands.iter().map(Arc::as_ref)),
            )
    }

    pub(crate) fn check_finite_capacity(&self) -> Result<(), Error> {
        let count = self
            .finite
            .as_ref()
            .ok_or_else(|| err("POSITION_HISTORY_FORMAT"))?
            .commands
            .len();
        if count != self.state.commands.len()
            || u64::try_from(count).ok() != Some(self.state.sequence)
        {
            return Err(err("POSITION_CHECKPOINT_COMMANDS"));
        }
        Ok(())
    }
}
