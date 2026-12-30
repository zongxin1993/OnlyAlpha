#[cfg(test)]
std::thread_local! { pub(crate) static DATA_FORKS:std::cell::Cell<u64>=const {std::cell::Cell::new(0)}; }
use crate::model::*;
use onlyalpha_domain::{
    base::OnlyDomainModel,
    calendar::OnlyTradingCalendar,
    numeric::OnlyDecimal,
    value::{OnlyCurrency, OnlyQuantity},
};
use serde_json::{Value, json};
use std::sync::Arc;
#[cfg(test)]
std::thread_local! {
    pub(crate) static PAYLOAD_CAPTURE_BYTES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    pub(crate) static FULL_STATE_CONSTRUCTIONS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    pub(crate) static PROJECTION_RESTORES: std::cell::Cell<[u64;6]> = const { std::cell::Cell::new([0;6]) };
    pub(crate) static METADATA_CHECKPOINT_DECODERS: std::cell::Cell<[u64; 3]> = const { std::cell::Cell::new([0; 3]) };
    pub(crate) static SETTLEMENT_RESTORES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static MARGIN_RESTORES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
/// Unpublished whole-fill owners. Their complete records are materialized at
/// observation and reconciliation, never restored from a previous event's JSON.
#[derive(Clone)]
pub(crate) struct CashOwners {
    pub fee: Arc<onlyalpha_fee::Manager>,
    pub settlement: Arc<onlyalpha_settlement::Authority>,
}
impl CashOwners {
    pub(crate) fn capture(&self, meta: &mut Value) {
        meta["fee_authority"] = self.fee.checkpoint();
        meta["settlement_authority"] = self.settlement.checkpoint();
    }
}

// Runtime 核对原面板、逐根输入以及券商来源。Execution 仍须独立核对收到的
// 绑定结构，避免两个缺字段都经 Value 索引读为 null，重算摘要后相互通过。
fn check_next_open_records(run: &Value, frozen: &Value) -> Result<(), Error> {
    let invalid = || err("EXECUTION_NEXT_OPEN_BINDING");
    let has_fields = |value: &Value, keys: &[&str]| {
        value.as_object().is_some_and(|object| {
            object.len() == keys.len() && keys.iter().all(|key| object.contains_key(*key))
        })
    };
    let panel = &frozen["panel"];
    let venue = &frozen["venue"];
    let settings = &frozen["policy_settings"];
    let policy = &settings["policy"];
    let matching = &venue["settings"]["matching"];
    row(
        frozen,
        &[
            "kind",
            "configuration",
            "policy_settings",
            "initial_ns",
            "cluster",
            "resolver",
            "initial_factor_state",
            "venue",
            "panel",
        ],
    )?;
    row(
        policy,
        &[
            "kind",
            "quantity",
            "buy_multiplier",
            "sell_multiplier",
            "start_ns",
            "end_ns",
        ],
    )?;
    if !has_fields(
        run,
        &[
            "schema_version",
            "configuration",
            "kernel_artifact",
            "input_pin",
            "strategy_revision",
            "strategy_definition",
            "callback_execution",
            "execution",
        ],
    ) || !has_fields(panel, &["snapshot", "content", "warmup"])
        || !has_fields(venue, &["artifact", "source", "settings"])
        || !has_fields(&venue["settings"], &["matching"])
        || !has_fields(matching, &["type", "buy_multiplier", "sell_multiplier"])
        || !has_fields(
            settings,
            &[
                "schema_version",
                "execution",
                "calendar",
                "instrument",
                "policy",
            ],
        )
        || !settings["instrument"].is_null()
        || run["strategy_definition"] != run["strategy_revision"]
        || frozen["resolver"]["kind"]
            .as_str()
            .is_none_or(str::is_empty)
    {
        return Err(invalid());
    }
    fp(&panel["snapshot"])?;
    fp(&panel["content"])?;
    let nanos = |v: &Value| {
        v.as_str()
            .and_then(|s| {
                s.parse::<i64>()
                    .ok()
                    .filter(|n| *n >= 0 && n.to_string() == s)
            })
            .ok_or_else(invalid)
    };
    let initial = nanos(&frozen["initial_ns"])?;
    let start = nanos(&policy["start_ns"])?;
    let end = nanos(&policy["end_ns"])?;
    let quantity = OnlyQuantity::from_record(&policy["quantity"])?;
    let multiplier = |v: &Value| {
        v.as_str()
            .filter(|s| s.len() <= 36 && s.bytes().all(|c| c.is_ascii_digit() || c == b'.'))
            .and_then(|s| s.parse::<OnlyDecimal>().ok())
            .filter(|n| n.fractional_precision() <= 18 && !n.is_zero())
            .ok_or_else(invalid)
    };
    let one: OnlyDecimal = "1".parse().expect("unit multiplier");
    if initial > start
        || start >= end
        || uint(&panel["warmup"])? >= 65_536
        || quantity.to_record() != policy["quantity"]
        || quantity.value().is_zero()
        || json!(quantity.precision())
            != frozen["configuration"]["instruments"][0]["quantity_precision"]
        || multiplier(&policy["buy_multiplier"])? < one
        || multiplier(&policy["sell_multiplier"])? > one
        || OnlyTradingCalendar::from_record(&settings["calendar"])?.to_record()
            != settings["calendar"]
    {
        return Err(invalid());
    }
    Ok(())
}

// 仅用于有限收尾。Ledger 归因需要完整日志，其余只保留对账和结果所需的状态。
pub(crate) struct CompletionRecords {
    pub(crate) position: Arc<Value>,
    pub(crate) account: Arc<Value>,
    pub(crate) ledger: LedgerEvidence,
    risk: Value,
}

pub(crate) enum LedgerEvidence {
    Complete(Arc<Value>),
    State { config: Value, state: Value },
}

impl LedgerEvidence {
    pub(crate) fn fields(&self) -> (&Value, &Value) {
        match self {
            Self::Complete(record) => (&record["config"], &record["state"]),
            Self::State { config, state } => (config, state),
        }
    }
}

impl CompletionRecords {
    fn validate_states(&self) -> Result<(), Error> {
        if [
            &self.account["state"],
            &self.position["state"],
            self.ledger.fields().1,
            &self.risk,
        ]
        .into_iter()
        .all(Value::is_object)
        {
            Ok(())
        } else {
            Err(err("EXECUTION_CHECKPOINT_COMPONENTS"))
        }
    }

    pub(crate) fn into_replay_checkpoint(self) -> Result<Arc<Value>, Error> {
        self.validate_states()?;
        Ok(self.account)
    }
}

/// Technical component composition. Queries fail while a committed projection prefix is incomplete.
pub struct Components {
    pub(crate) projection_data: bool,
    pub(crate) config: Arc<Value>,
    pub(crate) precision: u8,
    pub(crate) perpetual_market: Option<Arc<crate::perpetual::PerpetualMarket>>,
    pub(crate) order: Arc<onlyalpha_order::Manager>,
    pub(crate) position: Arc<onlyalpha_position::Manager>,
    pub(crate) account: Arc<onlyalpha_account::Manager>,
    pub(crate) ledger: Arc<onlyalpha_strategy_ledger::Manager>,
    pub(crate) risk: Arc<onlyalpha_risk::Manager>,
    pub(crate) meta: Arc<Value>,
    // Only a finite cash session keeps the last owner and its exact record.
    pub(crate) working_settlement: Option<(Value, onlyalpha_settlement::Authority)>,
    // 仅当前投影及其分钟候选可复用匹配原件的独立副本。普通分叉和恢复从原件开始。
    pub(crate) working_margin: Option<(Value, onlyalpha_margin::Manager)>,
    pub(crate) minute_marks: Option<Arc<crate::perpetual::MinuteMarks>>,
    pub(crate) cash_owners: Option<CashOwners>,
    // Supplied only after checking the original Run, venue, inputs and policy.
    pub(crate) next_open_model: Option<Arc<Value>>,
    pub(crate) sequence: u64,
    pub(crate) pending: Option<(String, usize)>,
    // One optional pure-data result, never a source/Ready/reconciliation proof.
    pub(crate) reconciliation_data:
        Arc<std::sync::Mutex<Option<Arc<crate::reconciliation::ReconciliationData>>>>,
    payload_cache: std::sync::OnceLock<(std::sync::Arc<Vec<Value>>, Vec<String>)>,
    // Configuration-derived data only; never Store/source or Ready authority.
    genesis_cache: Arc<std::sync::OnceLock<(Arc<Value>, Vec<String>)>>,
}
impl Components {
    /// 接受独占或共享的配置原文。每次装配仍独立校验配置并建立组件状态。
    pub fn new(config: impl Into<Arc<Value>>) -> Result<Self, Error> {
        Self::build(config.into(), None)
    }
    /// Same immutable, previously verified composition with no event history.
    /// Only used to reconstruct the opening ledger in a completed transcript.
    pub(crate) fn transcript_genesis(&self) -> Result<Self, Error> {
        // 仅从当前已验组件取同一份不可变配置及索引。经济状态从初值独立重建。
        Self::build_frozen(
            Arc::clone(&self.config),
            self.next_open_model.clone(),
            Some(self),
        )
    }
    pub(super) fn for_next_open(
        config: Value,
        run: &Value,
        frozen: &Value,
        input_pin: &str,
        policy: &Value,
    ) -> Result<Self, Error> {
        check_next_open_records(run, frozen)?;
        let settings = &frozen["policy_settings"];
        let resolver = &frozen["resolver"];
        let matching = &frozen["venue"]["settings"]["matching"];
        let cluster = id(&frozen["cluster"])?;
        // 公开入口可能直接收到重封的原件，先按 Runtime 相同的绑定预算计量。
        onlyalpha_json::measure(frozen, 128 * 1024 * 1024)
            .map_err(|_| err("EXECUTION_NEXT_OPEN_BINDING"))?;
        if frozen["configuration"] != config || settings["execution"] != config {
            return Err(err("EXECUTION_NEXT_OPEN_BINDING"));
        }
        let mut expected_policy = resolver.clone();
        let model = json!({"schema_version":1,"kind":"GUARANTEED_WHOLE_FILL","runtime_kind":"BACKTEST",
            "maximum_fill_count":1,"configuration_fingerprint":hash(&config),"policy_fingerprint":hash(resolver)});
        expected_policy["execution_model"] = model.clone();
        for key in [
            "kernel_artifact",
            "input_pin",
            "strategy_revision",
            "strategy_definition",
            "callback_execution",
        ] {
            fp(&run[key])?;
        }
        fp(&frozen["venue"]["source"])?;
        fp(&frozen["venue"]["artifact"])?;
        if config["schema_version"] != 5
            || run["schema_version"] != 2
            || run["input_pin"] != input_pin
            || run["configuration"] != hash(&config)
            || run["execution"] != hash(frozen)
            || run["strategy_revision"] != config["profiles"][cluster]["revision"]
            || frozen["kind"] != "FINITE_BACKTEST"
            || frozen["initial_factor_state"] != "GENESIS"
            || settings["schema_version"] != 2
            || settings["policy"]["kind"] != "NEXT_OPEN_LONG_ONLY_V1"
            || resolver["schema_version"] != 1
            || resolver.get("execution_model").is_some()
            || resolver["configuration"] != run["configuration"]
            || resolver["reference_policy"] != "MODEL_NEXT_OPEN"
            || !resolver["settlement_policy"].is_object()
            || matching["type"] != settings["policy"]["kind"]
            || matching["buy_multiplier"] != settings["policy"]["buy_multiplier"]
            || matching["sell_multiplier"] != settings["policy"]["sell_multiplier"]
            || policy != &expected_policy
        {
            return Err(err("EXECUTION_NEXT_OPEN_BINDING"));
        }
        Self::build(Arc::new(config), Some(Arc::new(model)))
    }
    fn build(config: Arc<Value>, next_open_model: Option<Arc<Value>>) -> Result<Self, Error> {
        Self::build_frozen(config, next_open_model, None)
    }
    fn build_frozen(
        config: Arc<Value>,
        next_open_model: Option<Arc<Value>>,
        same_run: Option<&Self>,
    ) -> Result<Self, Error> {
        let fields = [
            "engine",
            "runtime",
            "account",
            "gateway",
            "generation",
            "runtime_kind",
            "currency",
            "initial_cash",
            "capitals",
            "profiles",
            "instruments",
        ];
        // 装配方固定完整分钟回放输入。检查点和恢复请求不能自行选择分段账本。
        let minute = config.get("minute_input_pin").is_some();
        if minute {
            fp(&config["minute_input_pin"])?;
            if config["runtime_kind"] != "BACKTEST"
                || !(config["schema_version"] == 4
                    || (config["schema_version"] == 3
                        && config["perpetual"]["funding_replay"].is_object()))
            {
                return Err(err("EXECUTION_MINUTE_BINDING"));
            }
        }
        let account_version = match config["schema_version"].as_u64() {
            Some(5) if next_open_model.is_some() => {
                let mut shape = config.as_ref().clone();
                shape["schema_version"] = json!(1);
                let fields = fields
                    .into_iter()
                    .chain(["account_checkpoint_version", "admission_limits"])
                    .collect::<Vec<_>>();
                row(&shape, &fields)?;
                if config["account_checkpoint_version"] != 6
                    || config["runtime_kind"] != "BACKTEST"
                    || config["admission_limits"]
                        != json!({"schema_version":1,"kind":"NO_CUMULATIVE_LIMIT"})
                {
                    return Err(err("EXECUTION_NEXT_OPEN_CONFIGURATION"));
                }
                6
            }
            Some(5) => return Err(err("EXECUTION_NEXT_OPEN_BINDING_REQUIRED")),
            Some(1) => {
                row(&config, &fields)?;
                4
            }
            Some(4) => {
                let mut shape = config.as_ref().clone();
                if minute {
                    shape
                        .as_object_mut()
                        .ok_or_else(|| err("EXECUTION_RECORD"))?
                        .remove("minute_input_pin");
                }
                shape["schema_version"] = json!(1);
                let fields = fields
                    .into_iter()
                    .chain([
                        "account_checkpoint_version",
                        "spot_balances",
                        "spot_base_currencies",
                    ])
                    .collect::<Vec<_>>();
                row(&shape, &fields)?;
                if config["account_checkpoint_version"] != 5 || config["runtime_kind"] != "BACKTEST"
                {
                    return Err(err("EXECUTION_SPOT_CONFIGURATION"));
                }
                5
            }
            Some(2 | 3) => {
                let r = config.as_object().ok_or_else(|| err("EXECUTION_RECORD"))?;
                let perpetual = config["schema_version"] == 3;
                let observation_budget = perpetual && r.contains_key("margin_observation_capacity");
                if observation_budget
                    && !config["margin_observation_capacity"]
                        .as_u64()
                        .is_some_and(|n| (1..=512).contains(&n))
                {
                    return Err(err("EXECUTION_MARGIN_OBSERVATION_CAPACITY"));
                }
                if r.len()
                    != fields.len()
                        + 2
                        + usize::from(perpetual)
                        + usize::from(observation_budget)
                        + usize::from(minute)
                    || (perpetual && !r.contains_key("perpetual"))
                    || fields.iter().any(|field| !r.contains_key(*field))
                    || !r.contains_key("account_checkpoint_version")
                {
                    return Err(err("EXECUTION_FIELDS"));
                }
                if config["account_checkpoint_version"] != 5 || config["runtime_kind"] != "BACKTEST"
                {
                    return Err(err("EXECUTION_ACCOUNT_CHECKPOINT_FORMAT"));
                }
                5
            }
            _ => return Err(err("EXECUTION_FIELDS")),
        };
        for f in ["engine", "runtime", "account", "gateway", "generation"] {
            id(&config[f])?;
        }
        fp(&config["generation"])?;
        let currency = OnlyCurrency::from_record(&config["currency"])?;
        if currency.to_record() != config["currency"] {
            return Err(err("EXECUTION_CURRENCY"));
        }
        if !matches!(text(&config["runtime_kind"])?, "BACKTEST" | "SIM" | "LIVE") {
            return Err(err("EXECUTION_RUNTIME_KIND"));
        }
        let profiles = config["profiles"]
            .as_object()
            .filter(|r| !r.is_empty())
            .ok_or_else(|| err("EXECUTION_PROFILES"))?;
        if config["capitals"]
            .as_object()
            .map(|r| r.keys().collect::<Vec<_>>())
            != Some(profiles.keys().collect())
        {
            return Err(err("EXECUTION_CAPITAL_SCOPE"));
        }
        let instruments = config["instruments"]
            .as_array()
            .filter(|a| !a.is_empty())
            .ok_or_else(|| err("EXECUTION_INSTRUMENTS"))?;
        let finite = next_open_model.is_some();
        // 仅冻结分钟回放和有限现金回放分段保留历史，撮合和经济规则仍由各自的模型决定。
        let segmented = finite || minute;
        if finite
            && (profiles.len() != 1
                || instruments.len() != 1
                || profiles.iter().any(|(cluster, profile)| {
                    profile["instruments"] != json!([instruments[0]["id"]])
                        || config["capitals"][cluster] != config["initial_cash"]
                }))
        {
            return Err(err("EXECUTION_NEXT_OPEN_SCOPE"));
        }
        for i in instruments {
            if config["schema_version"] != 3 && i["multiplier"] != "1" {
                return Err(err("EXECUTION_T0_MULTIPLIER"));
            }
        }
        let known: std::collections::BTreeSet<_> =
            instruments.iter().map(|i| i["id"].as_str()).collect();
        for profile in profiles.values() {
            let entries = profile["instruments"]
                .as_array()
                .ok_or_else(|| err("EXECUTION_PROFILE_INSTRUMENTS"))?;
            if entries.iter().any(|i| !known.contains(&i.as_str())) {
                return Err(err("EXECUTION_PROFILE_INSTRUMENTS"));
            }
        }
        if config["initial_cash"]
            != money(&nonnegative(&config["initial_cash"])?, currency.precision())?
        {
            return Err(err("EXECUTION_CONFIG_NONCANONICAL"));
        }
        for amount in config["capitals"]
            .as_object()
            .expect("validated capitals")
            .values()
        {
            if *amount != money(&nonnegative(amount)?, currency.precision())? {
                return Err(err("EXECUTION_CONFIG_NONCANONICAL"));
            }
        }
        let perpetual = config["schema_version"] == 3;
        let perpetual_market =
            if let Some(verified) = same_run.filter(|owner| Arc::ptr_eq(&owner.config, &config)) {
                verified.perpetual_market.clone()
            } else {
                perpetual
                    .then(|| crate::perpetual::validate_config(&config).map(Arc::new))
                    .transpose()?
            };
        let base = json!({"schema_version":1,"engine":config["engine"],"runtime":config["runtime"],"account":config["account"],"generation":config["generation"]});
        let mut pc = base.clone();
        pc["gateway"] = config["gateway"].clone();
        pc["currency"] = config["currency"].clone();
        pc["clusters"] = json!(profiles.keys().collect::<Vec<_>>());
        pc["instruments"] = config["instruments"].clone();
        if config["schema_version"] == 4 {
            crate::spot::configure_position(&config, &mut pc)?;
        }
        if perpetual {
            pc["schema_version"] = json!(2);
            let t = &config["perpetual"];
            pc["funding_rules"] = json!({"source_cut_sha256":t["source_cut_sha256"],"source":t["source"],"data_version":t["data_version"],"instrument":t["instrument"],"cluster":t["cluster"],"schedule":t["funding_schedule"],"market_binding":t["market_binding"],"revision":config["profiles"][t["cluster"].as_str().expect("validated")]["revision"]});
            if let Some(replay) = t.get("funding_replay") {
                pc["funding_rules"]["funding_replay"] = replay.clone();
            }
        }
        let mut ac = base.clone();
        ac["gateway"] = config["gateway"].clone();
        ac["currency"] = config["currency"].clone();
        ac["schema_version"] = json!(2);
        ac["position_configuration"] = json!(hash(&pc));
        ac["account_type"] = json!(if perpetual {
            "LINEAR_PERPETUAL"
        } else {
            "CASH"
        });
        if perpetual {
            ac["schema_version"] = json!(3);
        }
        ac["initial_cash"] = config["initial_cash"].clone();
        if config["schema_version"] == 4 {
            ac["schema_version"] = json!(4);
            ac["account_type"] = json!("SPOT");
            ac["spot_balances"] = config["spot_balances"].clone();
        }
        let mut lc = base.clone();
        if perpetual {
            lc["schema_version"] = json!(2);
            lc["position_configuration"] = json!(hash(&pc));
        }
        if config["schema_version"] == 4 {
            lc["schema_version"] = json!(3);
            lc["position_configuration"] = json!(hash(&pc));
        }
        lc["runtime_kind"] = config["runtime_kind"].clone();
        lc["currency"] = config["currency"].clone();
        lc["account_initial_cash"] = config["initial_cash"].clone();
        lc["capitals"] = config["capitals"].clone();
        let mut rc = base;
        rc["runtime_kind"] = config["runtime_kind"].clone();
        rc["currency"] = config["currency"].clone();
        rc["clusters"] = config["profiles"].clone();
        rc["admission_limits"] = if finite {
            config["admission_limits"].clone()
        } else if minute {
            json!({"schema_version":1,"kind":"NO_CUMULATIVE_LIMIT"})
        } else {
            json!({"schema_version":1,"commands":4096,"journal_bytes":8388608,"checkpoint_bytes":33554432,"reservations":1024})
        };
        let mut meta = json!({"schema_version":5,"orders":{},"inputs":{},"sources":{},"fee_authority":fee_owner(&config)?.checkpoint(),"margin_authority":boundary(onlyalpha_margin::Manager::new(margin_config(&config),512))?.checkpoint(),"settlement_authority":settlement_authority(&config)?.checkpoint(),"markets":{},"valuations":{},"last_runtime_sequence":0,"transactions":{},"marks":{},"valuation_marks":{},"valuation_sources":{}});
        if perpetual {
            meta["schema_version"] = json!(6);
            meta["perpetual"] = json!({"marks":{},"funding":{},"boundaries":{},"broker_facts":{},"latest_mark":null,"last_disposition":null});
        }
        if config["schema_version"] == 4 {
            meta["schema_version"] = json!(7);
            meta["spot"] = json!({"fills":{},"terminals":{}});
        }
        let oc = json!({"schema_version":1,"engine_id":config["engine"],"runtime_id":config["runtime"],"gateway_id":config["gateway"],"generation":config["generation"]});
        Ok(Self {
            projection_data: false,
            precision: currency.precision(),
            perpetual_market,
            order: Arc::new(boundary(if segmented {
                onlyalpha_order::Manager::new_finite_cash(oc)
            } else {
                onlyalpha_order::Manager::new(oc)
            })?),
            position: Arc::new(boundary(if finite {
                onlyalpha_position::Manager::new_finite_cash(pc)
            } else if minute {
                onlyalpha_position::Manager::new_minute_replay(pc)
            } else {
                onlyalpha_position::Manager::new(pc)
            })?),
            account: Arc::new(boundary(match account_version {
                6 => onlyalpha_account::Manager::new_checkpoint6(ac),
                5 if paged_margin(&config) => onlyalpha_account::Manager::new_minute_perpetual(
                    ac,
                    &config["minute_input_pin"],
                ),
                5 if minute => onlyalpha_account::Manager::new_minute_replay(ac),
                5 => onlyalpha_account::Manager::new_checkpoint5(ac),
                _ => onlyalpha_account::Manager::new(ac),
            })?),
            ledger: Arc::new(boundary(if finite {
                onlyalpha_strategy_ledger::Manager::new_finite_cash(lc)
            } else if minute {
                onlyalpha_strategy_ledger::Manager::new_minute_replay(lc)
            } else {
                onlyalpha_strategy_ledger::Manager::new(lc)
            })?),
            risk: Arc::new(boundary(if segmented {
                onlyalpha_risk::Manager::new_finite_cash(rc)
            } else {
                onlyalpha_risk::Manager::new(rc)
            })?),
            next_open_model,
            config,
            meta: Arc::new(meta),
            working_settlement: None,
            working_margin: None,
            minute_marks: None,
            cash_owners: None,
            sequence: 0,
            pending: None,
            reconciliation_data: Arc::new(std::sync::Mutex::new(None)),
            payload_cache: std::sync::OnceLock::new(),
            genesis_cache: std::sync::Arc::new(std::sync::OnceLock::new()),
        })
    }
    /// Borrowed canonical configuration only; this supplies no source or Ready proof.
    pub fn configuration(&self) -> &Value {
        &self.config
    }
    /// 冻结分钟参考行情的分页只改变内存布局。配置身份仍按原数组的完整有序字节计算。
    pub fn configuration_fingerprint(&self) -> Result<String, Error> {
        use onlyalpha_domain::execution_history::{economic_page_rows, record_digest};
        use onlyalpha_json::compact_bytes;
        use sha2::{Digest, Sha256};
        let config = self.configuration();
        if config["schema_version"] != 3 || config.get("minute_input_pin").is_none() {
            return Ok(record_digest(config));
        }
        fn object(
            hash: &mut Sha256,
            value: &Value,
            field: &str,
            mut emit: impl FnMut(&mut Sha256, &Value) -> Result<(), Error>,
        ) -> Result<(), Error> {
            let entries = value.as_object().ok_or_else(|| err("EXECUTION_RECORD"))?;
            hash.update(b"{");
            for (index, (key, item)) in entries.iter().enumerate() {
                if index != 0 {
                    hash.update(b",");
                }
                hash.update(compact_bytes(&json!(key)));
                hash.update(b":");
                if key == field {
                    emit(hash, item)?;
                } else {
                    hash.update(compact_bytes(item));
                }
            }
            hash.update(b"}");
            Ok(())
        }
        let mut hash = Sha256::new();
        object(&mut hash, config, "perpetual", |hash, terms| {
            object(hash, terms, "source_rows", |hash, pages| {
                let count = boundary(usize::try_from(uint(&pages["count"])?))?;
                hash.update(b"[");
                let invalid = |_| err("EXECUTION_SOURCE_CUT");
                for (i, row) in economic_page_rows(pages, count)
                    .map_err(invalid)?
                    .enumerate()
                {
                    if i != 0 {
                        hash.update(b",");
                    }
                    hash.update(compact_bytes(&row.map_err(invalid)?));
                }
                hash.update(b"]");
                Ok(())
            })
        })?;
        Ok(digest_hex(&hash.finalize()))
    }
    pub(crate) fn require_store_profile(config: &Value) -> Result<(), Error> {
        if config["schema_version"] == 5 {
            return Err(err("EXECUTION_NEXT_OPEN_STORE_UNSUPPORTED"));
        }
        if config["schema_version"] == 4 {
            return Err(err("EXECUTION_SPOT_ORIGINAL_REPLAY_REQUIRED"));
        }
        Ok(())
    }
    /// Independent data only; callers still prove their current owning Store.
    pub(crate) fn clone_data(&self) -> Self {
        #[cfg(test)]
        DATA_FORKS.with(|n| n.set(n.get() + 1));
        Self {
            projection_data: self.projection_data,
            config: self.config.clone(),
            precision: self.precision,
            perpetual_market: self.perpetual_market.clone(),
            order: self.order.clone(),
            position: self.position.clone(),
            account: self.account.clone(),
            ledger: self.ledger.clone(),
            risk: self.risk.clone(),
            meta: self.meta.clone(),
            next_open_model: self.next_open_model.clone(),
            working_settlement: None,
            working_margin: None,
            minute_marks: self.minute_marks.clone(),
            cash_owners: self.cash_owners.clone(),
            sequence: self.sequence,
            pending: self.pending.clone(),
            reconciliation_data: Arc::clone(&self.reconciliation_data),
            payload_cache: self.payload_cache.clone(),
            genesis_cache: std::sync::Arc::clone(&self.genesis_cache),
        }
    }
    /// Copy an actual reconciled Ready head without a checkpoint round trip.
    /// This is neither persisted recovery nor a grant for another Store/head.
    pub fn fork_ready<S: crate::Store>(&self, store: &S) -> Result<Self, Error> {
        if self.pending.is_some() || store.head()? != self.sequence {
            return Err(err("EXECUTION_FORK_UNREADY"));
        }
        self.reconcile(store)?;
        Ok(self.clone_data())
    }
    pub(crate) fn ready_source<S: crate::Store>(&self, store: &S) -> Result<(), Error> {
        let _ = self.payload_hashes()?;
        let genesis = self.cached_genesis_payload_hashes()?;
        self.ready_source_with_genesis(store, &genesis)
    }
    pub(crate) fn cached_genesis_payload_hashes(&self) -> Result<Vec<String>, Error> {
        if let Some((configuration, hashes)) = self.genesis_cache.get()
            && configuration == &self.config
        {
            return Ok(hashes.clone());
        }
        let hashes = Self::genesis_payload_hashes(&self.config)?;
        if self.genesis_cache.get().is_none() {
            let _ = self
                .genesis_cache
                .set((self.config.clone(), hashes.clone()));
        }
        Ok(hashes)
    }
    pub(crate) fn genesis_payload_hashes(config: &Value) -> Result<Vec<String>, Error> {
        Ok(Self::new(config.clone())?.payload_hashes()?.to_vec())
    }
    // Images are derived here from the same immutably borrowed owners. They
    // are data only; actual Store facts are still checked on every invocation.
    pub(crate) fn ready_source_with_genesis<S: crate::Store>(
        &self,
        store: &S,
        genesis: &[String],
    ) -> Result<(), Error> {
        let current = self.payload_hashes()?;
        if self.pending.is_some() || store.head()? != self.sequence {
            return Err(err("EXECUTION_NOT_PROJECTION_READY"));
        }
        let expected = Self::ready_prefix_with_genesis(
            store,
            &self.config,
            self.sequence,
            genesis.to_vec(),
            self.projection_data,
        )?;
        if expected.as_slice() != current {
            return Err(err("EXECUTION_READY_SOURCE_CONFLICT"));
        }
        Ok(())
    }
    pub(crate) fn ready_prefix<S: crate::Store>(
        store: &S,
        config: &Value,
        sequence: u64,
    ) -> Result<Vec<String>, Error> {
        Self::ready_prefix_with_genesis(
            store,
            config,
            sequence,
            Self::genesis_payload_hashes(config)?,
            false,
        )
    }
    pub(crate) fn ready_prefix_with_genesis<S: crate::Store>(
        store: &S,
        config: &Value,
        sequence: u64,
        mut previous: Vec<String>,
        projection_data: bool,
    ) -> Result<Vec<String>, Error> {
        Self::require_store_profile(config)?;
        let configuration_hash = hash(config);
        match store.read_prefix(sequence)? {
            Some(records) => {
                if u64::try_from(records.len()).ok() != Some(sequence) {
                    return Err(err("EXECUTION_READY_SOURCE_CONFLICT"));
                }
                for (index, record) in records.iter().enumerate() {
                    Self::validate_ready_prefix_record(
                        record,
                        config,
                        &configuration_hash,
                        index as u64 + 1,
                        &mut previous,
                        projection_data,
                    )?;
                }
            }
            None => {
                // Keep each default get immediately followed by its original
                // validation. A later callback/error cannot overtake a bad row.
                for n in 1..=sequence {
                    let record = store
                        .get(n)?
                        .ok_or_else(|| err("EXECUTION_READY_SOURCE_MISSING"))?;
                    Self::validate_ready_prefix_record(
                        &record,
                        config,
                        &configuration_hash,
                        n,
                        &mut previous,
                        projection_data,
                    )?;
                }
            }
        }
        Ok(previous)
    }
    fn validate_ready_prefix_record(
        record: &crate::Record,
        config: &Value,
        configuration_hash: &str,
        n: u64,
        previous: &mut [String],
        projection_data: bool,
    ) -> Result<(), Error> {
        let prepared = record.prepared();
        if !projection_data && config["schema_version"] == 3 && prepared.input()["op"] == "FUNDING"
        {
            return Err(err("EXECUTION_ORIGINAL_FUNDING_STORE_REQUIRED"));
        }
        Self::require_account_checkpoint_version(config, prepared.account_checkpoint_version())?;
        if !record.ready()
            || prepared.sequence() != n
            || prepared.configuration_fingerprint() != configuration_hash
        {
            return Err(err("EXECUTION_READY_SOURCE_CONFLICT"));
        }
        for (i, prior) in previous.iter_mut().enumerate() {
            let (before, after) = &prepared.projection_hashes()[i];
            if before != prior {
                return Err(err("EXECUTION_READY_LINEAGE_CONFLICT"));
            }
            prior.clone_from(after);
        }
        Ok(())
    }
    /// Read-only proposed Order from the current owner for fee binding. Not admission or dispatch authority.
    pub fn fee_order_preview<S: crate::Store>(
        &self,
        store: &S,
        cluster: &str,
        request: &Value,
        at: u64,
    ) -> Result<onlyalpha_domain::execution::OnlyOrderSnapshot, Error> {
        self.ready_source(store)?;
        let (checkpoint, _) = boundary(self.order.checkpoint_record())?;
        Self::fee_order_preview_checkpoint(&self.config, &checkpoint, cluster, request, at)
    }
    /// Pure original-owner preview for a checkpoint supplied by the owning Ready
    /// source. It returns no admission, Prepared transaction or dispatch identity.
    pub fn fee_order_preview_checkpoint(
        configuration: &Value,
        checkpoint: &Value,
        cluster: &str,
        request: &Value,
        at: u64,
    ) -> Result<onlyalpha_domain::execution::OnlyOrderSnapshot, Error> {
        Self::require_store_profile(configuration)?;
        if onlyalpha_json::compact_len(request) > 65536 {
            return Err(err("EXECUTION_INPUT_BOUND"));
        }
        bound_decimal_leaves(request)?;
        if configuration["profiles"].get(cluster).is_none() {
            return Err(err("EXECUTION_PREVIEW_SCOPE"));
        }
        let mut order=onlyalpha_order::Manager::new(json!({"schema_version":1,"engine_id":configuration["engine"],"runtime_id":configuration["runtime"],"gateway_id":configuration["gateway"],"generation":configuration["generation"]})).map_err(|e|err(&e.to_string()))?;
        order
            .restore_record(checkpoint, &hash(checkpoint))
            .map_err(|e| err(&e.to_string()))?;
        let result=order.apply(&json!({"schema_version":1,"op":"CREATE","cluster_id":cluster,"account_id":configuration["account"],"request":request,"cause":hash(request),"at":at})).map_err(|e|err(&e.to_string()))?;
        if result.result != onlyalpha_order::ApplyResult::Applied {
            return Err(err("EXECUTION_PREVIEW_REQUEST_CONFLICT"));
        }
        result
            .snapshot
            .ok_or_else(|| err("EXECUTION_PREVIEW_MISSING"))
    }
    /// Owning read for Broker composition: no snapshot is available from an unready lineage.
    pub fn order_snapshot<S: crate::Store>(
        &self,
        store: &S,
        cluster: &str,
        order: &str,
    ) -> Result<onlyalpha_domain::execution::OnlyOrderSnapshot, Error> {
        self.ready_source(store)?;
        boundary(self.order.get(cluster, order))
    }
    /// Current owning submission lifecycle, used with the Ready intent and Order snapshot.
    /// A historical ADMIT alone cannot authorize a second external submit.
    pub fn order_submission<S: crate::Store>(
        &self,
        store: &S,
        cluster: &str,
        order: &str,
    ) -> Result<String, Error> {
        self.ready_source(store)?;
        Ok(boundary(self.order.submission(cluster, order))?.to_owned())
    }
    /// Exact Ready records through this component's applied head. These are read evidence,
    /// never new CommitIntent authoring authority and never an unready Store tail.
    pub fn ready_records<S: crate::Store>(&self, store: &S) -> Result<Vec<crate::Record>, Error> {
        self.ready_source(store)?;
        (1..=self.sequence)
            .map(|n| {
                store
                    .get(n)?
                    .ok_or_else(|| err("EXECUTION_READY_SOURCE_MISSING"))
            })
            .collect()
    }
    /// Current owning data only; the same full Ready/source guard as state().
    /// Position identity is its complete canonical checkpoint SHA, not metadata.
    pub fn position_order_view<S: crate::Store>(&self, store: &S) -> Result<Value, Error> {
        self.ready_source(store)?;
        self.position_order_data()
    }
    pub(crate) fn current_cash_exposure(&self) -> Result<Value, Error> {
        let cluster = self.config["profiles"]
            .as_object()
            .filter(|profiles| profiles.len() == 1)
            .and_then(|profiles| profiles.keys().next())
            .ok_or_else(|| err("EXECUTION_ORDER_VIEW_RELATION"))?;
        let mut active = Vec::new();
        for snapshot in self.order.open(cluster) {
            let id = snapshot.order_id().value();
            if self.meta["orders"][id]["cluster"] != cluster.as_str()
                || self.config["runtime"] != snapshot.runtime_id().value()
                || self.config["account"] != snapshot.account_id().value()
                || !Self::order_snapshot_is_active(&snapshot)
            {
                return Err(err("EXECUTION_ORDER_VIEW_RELATION"));
            }
            active.push(id.to_owned());
        }
        active.sort();
        let position = self.position.current_exposure();
        Ok(
            json!({"active_order_ids":active, "position_accounts":position["accounts"],
            "position_allocations":position["allocations"],
            "economic_version":self.account.snapshot()["economic_version"]}),
        )
    }
    fn verified_active_order_ids(&self) -> Result<Vec<String>, Error> {
        let relations = self.meta["orders"]
            .as_object()
            .ok_or_else(|| err("EXECUTION_ORDER_VIEW_RELATION"))?;
        for (id, relation) in relations {
            let cluster = text(&relation["cluster"])?;
            let snapshot = boundary(self.order.get(cluster, id))?;
            if snapshot.order_id().value() != id.as_str()
                || snapshot.cluster_id().value() != cluster
            {
                return Err(err("EXECUTION_ORDER_VIEW_RELATION"));
            }
        }
        let mut active = Vec::new();
        let mut seen = std::collections::BTreeSet::new();
        for snapshot in self.order.snapshots() {
            let id = snapshot.order_id().value();
            let cluster = snapshot.cluster_id().value();
            if !seen.insert(id)
                || relations
                    .get(id)
                    .is_none_or(|relation| relation["cluster"] != cluster)
                || self.config["profiles"].get(cluster).is_none()
                || Some(snapshot.runtime_id().value()) != self.config["runtime"].as_str()
                || Some(snapshot.account_id().value()) != self.config["account"].as_str()
            {
                return Err(err("EXECUTION_ORDER_VIEW_RELATION"));
            }
            if Self::order_snapshot_is_active(snapshot) {
                active.push(id.to_owned());
            }
        }
        if seen.len() != relations.len() {
            return Err(err("EXECUTION_ORDER_VIEW_RELATION"));
        }
        active.sort();
        Ok(active)
    }
    pub(crate) fn verify_position_orders(&self) -> Result<(), Error> {
        // 收尾也逐一核对终态订单及仓位指纹，无须再复制历史订单视图。
        self.verified_active_order_ids()?;
        self.payload_digest(1)?;
        Ok(())
    }
    pub(crate) fn position_order_data(&self) -> Result<Value, Error> {
        let active = self.verified_active_order_ids()?;
        let position = self.position.current_exposure();
        let account = self.account.snapshot();
        Ok(
            json!({"schema_version":2,"orders":self.meta["orders"],"active_order_ids":active,
            "position_accounts":position["accounts"],"position_allocations":position["allocations"],
            "economic_version":account["economic_version"],"position_checkpoint_fingerprint":self.payload_digest(1)?}),
        )
    }
    /// Pure status classification of an already validated Domain snapshot.
    /// This supplies no source, Ready or dispatch authority.
    pub fn order_snapshot_is_active(
        snapshot: &onlyalpha_domain::execution::OnlyOrderSnapshot,
    ) -> bool {
        !matches!(
            snapshot.status().as_str(),
            "FILLED" | "CANCELLED" | "REJECTED" | "EXPIRED" | "FAILED"
        )
    }
    pub fn state<S: crate::Store>(&self, store: &S) -> Result<Value, Error> {
        self.ready_source(store)?;
        #[cfg(test)]
        FULL_STATE_CONSTRUCTIONS.with(|count| count.set(count.get() + 1));
        Ok(self.state_data())
    }
    pub(crate) fn state_data(&self) -> Value {
        let mut state = self.component_states();
        state["execution"] = self.meta.as_ref().clone();
        state
    }
    pub(crate) fn into_state_data(self) -> Value {
        let mut state = self.component_states();
        state["execution"] = Arc::unwrap_or_clone(self.meta);
        state
    }
    fn component_states(&self) -> Value {
        Self::assemble_states(
            self.sequence,
            self.account.state(),
            self.position.state(),
            self.ledger.state(),
            self.risk.state(),
        )
    }
    fn assemble_states(
        sequence: u64,
        account: Value,
        position: Value,
        ledger: Value,
        risk: Value,
    ) -> Value {
        let mut state = json!({"schema_version":1,"execution_sequence":sequence});
        state["account"] = account;
        state["position"] = position;
        state["ledger"] = ledger;
        state["risk"] = risk;
        state
    }
    // 仍按原顺序计算全部六个组件的完整检查点摘要。导出或恢复原件只走 capture_owner_records。
    pub(crate) fn completion_records(&self, attribution: bool) -> Result<CompletionRecords, Error> {
        let (position, _) = self.owner_checkpoint_record(1)?;
        let (account, _) = self.owner_checkpoint_record(2)?;
        let ledger = if attribution {
            LedgerEvidence::Complete(self.owner_checkpoint_record(3)?.0)
        } else {
            let (config, state, _) = self.ledger.checkpoint_state();
            LedgerEvidence::State {
                config: config.clone(),
                state,
            }
        };
        let (risk, _) = self.risk.checkpoint_state();
        self.require_account_checkpoint(&account)?;
        let _ = hash(&self.meta);
        Ok(CompletionRecords {
            position,
            account,
            ledger,
            risk,
        })
    }

    pub(crate) fn into_completed_state(
        self,
        records: CompletionRecords,
    ) -> Result<(Value, Arc<Value>), Error> {
        records.validate_states()?;
        fn take_state(record: Arc<Value>) -> Value {
            match Arc::try_unwrap(record) {
                Ok(mut owned) => owned["state"].take(),
                Err(shared) => shared["state"].clone(),
            }
        }
        let sequence = self.sequence;
        let meta = Arc::clone(&self.meta);
        drop(self);
        let ledger = match records.ledger {
            LedgerEvidence::Complete(record) => take_state(record),
            LedgerEvidence::State { state, .. } => state,
        };
        let mut state = Self::assemble_states(
            sequence,
            records.account["state"].clone(),
            take_state(records.position),
            ledger,
            records.risk,
        );
        state["execution"] = Arc::unwrap_or_clone(meta);
        Ok((state, records.account))
    }
    fn require_account_checkpoint_for_config(config: &Value, value: &Value) -> Result<(), Error> {
        Self::require_account_checkpoint_version(config, value["schema_version"].as_u64())
    }
    pub(crate) fn require_account_checkpoint_version(
        config: &Value,
        version: Option<u64>,
    ) -> Result<(), Error> {
        let expected = match config["schema_version"].as_u64() {
            Some(1) => 4,
            Some(2..=4) => 5,
            Some(5) => 6,
            _ => return Err(err("EXECUTION_ACCOUNT_CHECKPOINT_FORMAT")),
        };
        if version != Some(expected) {
            return Err(err("EXECUTION_ACCOUNT_CHECKPOINT_FORMAT"));
        }
        Ok(())
    }
    pub(crate) fn require_account_checkpoint(&self, value: &Value) -> Result<(), Error> {
        Self::require_account_checkpoint_for_config(&self.config, value)
    }
    pub(crate) fn invalidate_payloads(&mut self) {
        let _ = self.payload_cache.take();
    }
    // Reuse only an exact six-owner codec image at the end of a typed install.
    // Arc identity binds immutable local data; it never proves source or Ready.
    fn reuse_typed_payloads(&mut self, prepared: &Prepared, after: &Self) -> bool {
        if !Arc::ptr_eq(&self.order, &after.order)
            || !Arc::ptr_eq(&self.position, &after.position)
            || !Arc::ptr_eq(&self.account, &after.account)
            || !Arc::ptr_eq(&self.ledger, &after.ledger)
            || !Arc::ptr_eq(&self.risk, &after.risk)
            || !Arc::ptr_eq(&self.meta, &after.meta)
        {
            return false;
        }
        let Some((values, hashes)) = after.payload_cache.get() else {
            return false;
        };
        if values.len() != 6 || hashes.len() != 6 {
            return false;
        }
        for index in 0..6 {
            let projection = &prepared.value()["projections"][index];
            if values[index] != projection["result"] || hashes[index] != projection["result_hash"] {
                return false;
            }
        }
        if self.require_account_checkpoint(&values[2]).is_err() {
            return false;
        }
        let _ = self.payload_cache.take();
        let _ = self.payload_cache.set((Arc::clone(values), hashes.clone()));
        true
    }

    pub(crate) fn payloads(&self) -> Result<std::sync::Arc<Vec<Value>>, Error> {
        if let Some(payloads) = self.payload_cache.get() {
            self.require_account_checkpoint(&payloads.0[2])?;
            return Ok(std::sync::Arc::clone(&payloads.0));
        }
        let (records, fingerprints) = self.capture_owner_records()?;
        let payloads = Arc::new(
            records
                .iter()
                .map(|record| record.as_ref().clone())
                .collect(),
        );
        let _ = self.payload_cache.set((payloads, fingerprints));
        Ok(Arc::clone(
            &self.payload_cache.get().expect("codec image initialized").0,
        ))
    }

    // 终态核对同样读取全部六份原件和摘要，但无需再构造可独立修改的投影副本。
    pub(crate) fn capture_owner_records(&self) -> Result<([Arc<Value>; 6], Vec<String>), Error> {
        let mut fingerprints = Vec::with_capacity(6);
        let mut capture = |index| -> Result<_, Error> {
            let (record, fingerprint) = self.owner_checkpoint_record(index)?;
            #[cfg(test)]
            PAYLOAD_CAPTURE_BYTES.with(|count| {
                count.set(count.get() + record.to_string().len() as u64);
            });
            fingerprints.push(fingerprint);
            Ok(record)
        };
        let records = [
            capture(0)?,
            capture(1)?,
            capture(2)?,
            capture(3)?,
            capture(4)?,
            Arc::clone(&self.meta),
        ];
        #[cfg(test)]
        PAYLOAD_CAPTURE_BYTES
            .with(|count| count.set(count.get() + self.meta.to_string().len() as u64));
        self.require_account_checkpoint(&records[2])?;
        // Each actual owner already hashed its exact canonical bytes above.
        // Metadata has no separate encoder and retains its complete value hash.
        fingerprints.push(hash(&records[5]));
        Ok((records, fingerprints))
    }
    pub(crate) fn payload_hashes(&self) -> Result<&[String], Error> {
        let _ = self.payloads()?;
        Ok(&self.payload_cache.get().expect("codec image initialized").1)
    }
    pub(crate) fn payload_digest(&self, index: usize) -> Result<String, Error> {
        if index >= 6 {
            return Err(err("EXECUTION_PROJECTION_INDEX"));
        }
        if let Some((owners, hashes)) = self.payload_cache.get() {
            self.require_account_checkpoint(&owners[2])?;
            return Ok(hashes[index].clone());
        }
        // A partial installation invalidates the whole codec image. Read only
        // this actual owner here; completion still captures all six owners.
        if index == 1 && self.config["schema_version"] == 5 {
            return boundary(self.position.checkpoint_fingerprint());
        }
        if index == 5 {
            #[cfg(test)]
            PAYLOAD_CAPTURE_BYTES
                .with(|count| count.set(count.get() + self.meta.to_string().len() as u64));
            return Ok(hash(&self.meta));
        }
        let (record, fingerprint) = self.owner_checkpoint_record(index)?;
        #[cfg(test)]
        PAYLOAD_CAPTURE_BYTES.with(|count| {
            count.set(count.get() + record.to_string().len() as u64);
        });
        if index == 2 {
            self.require_account_checkpoint(record.as_ref())?;
        }
        Ok(fingerprint)
    }
    fn owner_checkpoint_record(
        &self,
        index: usize,
    ) -> Result<(std::sync::Arc<Value>, String), Error> {
        match index {
            0 => boundary(self.order.checkpoint_record()),
            1 => boundary(self.position.checkpoint_record()),
            2 => boundary(self.account.checkpoint_record()),
            3 => boundary(self.ledger.checkpoint_record()),
            4 => boundary(self.risk.checkpoint_record()),
            _ => Err(err("EXECUTION_PROJECTION_INDEX")),
        }
    }
    pub fn checkpoint(&self) -> Result<Value, Error> {
        let mut checkpoint = json!({"schema_version":1,"config":self.configuration(),"sequence":self.sequence,"pending":self.pending.as_ref().map(|(id,i)|json!([id,i]))});
        checkpoint
            .as_object_mut()
            .expect("checkpoint object")
            .insert(
                "components".into(),
                Value::Array(self.payloads()?.as_ref().clone()),
            );
        Ok(checkpoint)
    }
    pub fn restore(&mut self, v: &Value, expected: &str) -> Result<(), Error> {
        Self::require_store_profile(&self.config)?;
        if hash(v) != expected {
            return Err(err("EXECUTION_CHECKPOINT_DIGEST"));
        }
        row(v, &["config", "sequence", "pending", "components"])?;
        if v["config"] != *self.config {
            return Err(err("EXECUTION_CHECKPOINT_CONTEXT"));
        }
        let ps = v["components"]
            .as_array()
            .filter(|a| a.len() == 6)
            .ok_or_else(|| err("EXECUTION_CHECKPOINT_COMPONENTS"))?;
        let mut fresh = Self::build(Arc::clone(&self.config), None)?;
        for (i, p) in ps.iter().enumerate() {
            fresh.install_payload(i, p)?;
        }
        fresh.sequence = uint(&v["sequence"])?;
        fresh.pending = if v["pending"].is_null() {
            None
        } else {
            let a = v["pending"]
                .as_array()
                .filter(|a| a.len() == 2)
                .ok_or_else(|| err("EXECUTION_CHECKPOINT_PENDING"))?;
            let i =
                usize::try_from(uint(&a[1])?).map_err(|_| err("EXECUTION_CHECKPOINT_PENDING"))?;
            if i > 6 {
                return Err(err("EXECUTION_CHECKPOINT_PENDING"));
            }
            Some((text(&a[0])?.into(), i))
        };
        if fresh
            .pending
            .as_ref()
            .is_none_or(|(_, installed)| *installed == 6)
        {
            fresh.validate_valuation_metadata(&fresh.meta)?;
        }
        if fresh.checkpoint()? != *v {
            return Err(err("EXECUTION_CHECKPOINT_NONCANONICAL"));
        }
        *self = fresh;
        Ok(())
    }
    fn install_payload(&mut self, i: usize, p: &Value) -> Result<(), Error> {
        self.invalidate_payloads();
        #[cfg(test)]
        PROJECTION_RESTORES.with(|counts| {
            let mut actual = counts.get();
            if let Some(count) = actual.get_mut(i) {
                *count += 1;
            }
            counts.set(actual);
        });
        let h = hash(p);
        match i {
            0 => boundary(Arc::make_mut(&mut self.order).restore_record(p, &h))?,
            1 => boundary(Arc::make_mut(&mut self.position).restore_record(p, &h))?,
            2 => {
                self.require_account_checkpoint(p)?;
                if self.config["schema_version"] == 3 {
                    let cut = self.funding_cut()?;
                    boundary(
                        Arc::make_mut(&mut self.account).restore_record_with_funding(
                            p,
                            &h,
                            &self.position,
                            &cut,
                        ),
                    )?;
                } else {
                    boundary(Arc::make_mut(&mut self.account).restore_record(p, &h))?;
                }
            }
            3 => {
                if self.config["schema_version"] == 3 {
                    let cut = self.funding_cut()?;
                    boundary(Arc::make_mut(&mut self.ledger).restore_record_with_funding(
                        p,
                        &h,
                        &self.position,
                        &cut,
                    ))?;
                } else {
                    boundary(Arc::make_mut(&mut self.ledger).restore_record(p, &h))?;
                }
            }
            4 => boundary(Arc::make_mut(&mut self.risk).restore_record(p, &h))?,
            5 => {
                let perpetual = self.config["schema_version"] == 3;
                if p["schema_version"] != if perpetual { 6 } else { 5 } {
                    return Err(err("EXECUTION_ECONOMIC_METADATA_SCHEMA"));
                }
                let mut shape = p.clone();
                shape["schema_version"] = json!(1);
                if perpetual {
                    shape
                        .as_object_mut()
                        .ok_or_else(|| err("EXECUTION_METADATA"))?
                        .remove("perpetual");
                    let market = self
                        .perpetual_market
                        .as_deref()
                        .expect("validated perpetual market");
                    crate::perpetual::validate_metadata(&self.config, market, &p["perpetual"])?;
                }
                row(
                    &shape,
                    &[
                        "orders",
                        "inputs",
                        "sources",
                        "fee_authority",
                        "settlement_authority",
                        "margin_authority",
                        "markets",
                        "valuations",
                        "last_runtime_sequence",
                        "transactions",
                        "marks",
                        "valuation_marks",
                        "valuation_sources",
                    ],
                )?;
                for f in ["orders", "inputs", "sources", "markets", "valuations"] {
                    if !p[f].is_object() {
                        return Err(err("EXECUTION_METADATA"));
                    }
                }
                if p["fee_authority"] != self.meta["fee_authority"] {
                    #[cfg(test)]
                    METADATA_CHECKPOINT_DECODERS.with(|counts| {
                        let mut observed = counts.get();
                        observed[0] += 1;
                        counts.set(observed);
                    });
                    let mut fee = fee_owner(&self.config)?;
                    boundary(fee.restore(
                        &p["fee_authority"],
                        &onlyalpha_fee::digest(&p["fee_authority"]),
                    ))?;
                }
                if p["settlement_authority"] != self.meta["settlement_authority"] {
                    #[cfg(test)]
                    METADATA_CHECKPOINT_DECODERS.with(|counts| {
                        let mut observed = counts.get();
                        observed[1] += 1;
                        counts.set(observed);
                    });
                    let mut settlement = settlement_authority(&self.config)?;
                    boundary(settlement.restore(
                        &p["settlement_authority"],
                        &onlyalpha_settlement::digest(&p["settlement_authority"]),
                    ))?;
                }
                if p["margin_authority"] != self.meta["margin_authority"] {
                    #[cfg(test)]
                    METADATA_CHECKPOINT_DECODERS.with(|counts| {
                        let mut observed = counts.get();
                        observed[2] += 1;
                        counts.set(observed);
                    });
                    let mut margin = boundary(onlyalpha_margin::Manager::new(
                        margin_config(&self.config),
                        512,
                    ))?;
                    boundary(margin.restore(
                        &p["margin_authority"],
                        &onlyalpha_margin::digest(&p["margin_authority"]),
                    ))?;
                }
                self.meta = Arc::new(p.clone());
            }
            _ => return Err(err("EXECUTION_PROJECTION_INDEX")),
        }
        Ok(())
    }
    pub(crate) fn validated_typed_after(p: &Prepared, i: usize) -> Result<Option<&Self>, Error> {
        if i >= 6 {
            return Err(err("EXECUTION_PROJECTION_INDEX"));
        }
        let projection = &p.value()["projections"][i];
        let typed_after = p.typed_after();
        if let Some(after) = typed_after {
            if !p.is_planned() {
                return Err(err("EXECUTION_TYPED_AFTER_ORIGIN"));
            }
            if hash(&after.config) != p.value()["config_hash"] {
                return Err(err("EXECUTION_TYPED_AFTER_CONFLICT"));
            }
            let (actual, actual_hash) = if i == 5 {
                (Arc::clone(&after.meta), hash(&after.meta))
            } else {
                after.owner_checkpoint_record(i)?
            };
            if i == 2 {
                after.require_account_checkpoint(actual.as_ref())?;
            }
            if actual.as_ref() != &projection["result"] || actual_hash != projection["result_hash"]
            {
                return Err(err("EXECUTION_TYPED_AFTER_CONFLICT"));
            }
        }
        Ok(typed_after)
    }
    pub(crate) fn check_projection_scope(&self, p: &Prepared) -> Result<(), Error> {
        Self::require_store_profile(&self.config)?;
        if !self.projection_data
            && self.config["schema_version"] == 3
            && (p.input()["op"] == "FUNDING"
                || self.meta["perpetual"]["funding"]
                    .as_object()
                    .is_some_and(|f| !f.is_empty())
                || p.value()["projections"][5]["result"]["perpetual"]["funding"]
                    .as_object()
                    .is_some_and(|f| !f.is_empty()))
        {
            return Err(err("EXECUTION_ORIGINAL_FUNDING_STORE_REQUIRED"));
        }
        Ok(())
    }
    pub fn install_projection<S: crate::Store>(
        &mut self,
        store: &S,
        p: &Prepared,
        i: usize,
    ) -> Result<(), Error> {
        self.check_projection_scope(p)?;
        if !self.projection_data && self.config["schema_version"] == 3 {
            Self::ready_prefix(store, &self.config, p.sequence() - 1)?;
        }
        let committed = store
            .get(p.sequence())?
            .ok_or_else(|| err("EXECUTION_COMMIT_REQUIRED"))?;
        if committed.prepared() != p {
            return Err(err("EXECUTION_COMMIT_PAYLOAD_CONFLICT"));
        }
        if p.sequence() > 1 && !store.get(p.sequence() - 1)?.is_some_and(|v| v.ready()) {
            return Err(err("EXECUTION_PREDECESSOR_UNREADY"));
        }
        if p.value()["config_hash"] != hash(&self.config)
            || p.value()["predecessor"] != self.sequence
        {
            return Err(err("EXECUTION_PROJECTION_SCOPE_OR_SEQUENCE"));
        }
        if i >= 6 {
            return Err(err("EXECUTION_PROJECTION_INDEX"));
        }
        let next = match &self.pending {
            None => 0,
            Some((id, next)) if id == p.id() => *next,
            _ => return Err(err("EXECUTION_PENDING_CONFLICT")),
        };
        if i > next {
            return Err(err("EXECUTION_PROJECTION_ORDER"));
        }
        let projection = &p.value()["projections"][i];
        if i == 2 {
            self.require_account_checkpoint(&projection["result"])?;
        }
        let typed_after = Self::validated_typed_after(p, i)?;
        let h = self.payload_digest(i)?;
        if i < next {
            if projection["result_hash"] != h {
                return Err(err("EXECUTION_RESULT_CONFLICT"));
            }
            return Ok(());
        }
        if projection["result_hash"] != h {
            if projection["before_hash"] != h {
                return Err(err("EXECUTION_BEFORE_CONFLICT"));
            }
            if self.pending.is_none() {
                self.pending = Some((p.id().into(), 0));
            }
            if let Some(after) = typed_after.filter(|_| i < 5) {
                self.invalidate_payloads();
                match i {
                    0 => self.order = after.order.clone(),
                    1 => self.position = after.position.clone(),
                    2 => self.account = after.account.clone(),
                    3 => self.ledger = after.ledger.clone(),
                    4 => self.risk = after.risk.clone(),
                    _ => return Err(err("EXECUTION_PROJECTION_INDEX")),
                }
            } else if matches!(i, 2 | 3) && self.config["schema_version"] != 3 {
                // The actual owning before-hash was proved above. Extend
                // only that exact reconstructed journal; arbitrary cold
                // Components::restore still uses install_payload.
                let fingerprint = text(&projection["result_hash"])?;
                self.invalidate_payloads();
                #[cfg(test)]
                PROJECTION_RESTORES.with(|count| {
                    let mut counts = count.get();
                    counts[i] += 1;
                    count.set(counts);
                });
                if i == 2 {
                    boundary(
                        Arc::make_mut(&mut self.account)
                            .restore_record_extension(&projection["result"], fingerprint),
                    )?;
                } else {
                    boundary(
                        Arc::make_mut(&mut self.ledger)
                            .restore_record_extension(&projection["result"], fingerprint),
                    )?;
                }
            } else if i == 5 && p.has_validated_transition_data() {
                // The same immutable metadata already passed every owner
                // checkpoint decoder in a completed canonical transition.
                // Current source, before/result and valuation checks still run.
                self.invalidate_payloads();
                self.meta = Arc::new(projection["result"].clone());
            } else {
                self.install_payload(i, &projection["result"])?;
            }
        }
        if i == 5 {
            self.validate_valuation_metadata(&self.meta)?;
            if let Some(after) = typed_after {
                // The original metadata decoder and valuation checks above
                // still run. Share only their now-identical immutable value.
                if self.meta.as_ref() == after.meta.as_ref() {
                    self.meta = Arc::clone(&after.meta);
                }
                let _ = self.reuse_typed_payloads(p, after);
            }
        }
        self.pending = Some((p.id().into(), i + 1));
        Ok(())
    }
    /// Technical acknowledgement after the owning Store has durably marked Ready.
    pub fn complete<S: crate::Store>(&mut self, store: &S, p: &Prepared) -> Result<(), Error> {
        self.check_projection_scope(p)?;
        if !self.projection_data && self.config["schema_version"] == 3 {
            Self::ready_prefix(store, &self.config, p.sequence() - 1)?;
        }
        let ready = store
            .get(p.sequence())?
            .ok_or_else(|| err("EXECUTION_READY_REQUIRED"))?;
        if !ready.ready() || ready.prepared() != p {
            return Err(err("EXECUTION_READY_REQUIRED"));
        }
        if self.pending.as_ref() != Some(&(p.id().into(), 6))
            || p.value()["predecessor"] != self.sequence
        {
            return Err(err("EXECUTION_INCOMPLETE"));
        }
        for (i, fingerprint) in self.payload_hashes()?.iter().enumerate() {
            if p.value()["projections"][i]["result_hash"] != *fingerprint {
                return Err(err("EXECUTION_COMPLETION_RESULT_CONFLICT"));
            }
        }
        self.validate_valuation_metadata(&self.meta)?;
        self.sequence = p.sequence();
        self.pending = None;
        Ok(())
    }
}

pub(crate) fn paged_margin(config: &Value) -> bool {
    config["schema_version"] == 3
        && config.get("minute_input_pin").is_some()
        && config.get("margin_observation_capacity").is_none()
}

pub(crate) fn margin_config(config: &Value) -> Value {
    let mut v = settlement_config(config);
    if config["schema_version"] == 3 {
        if paged_margin(config) {
            v["minute_input_pin"] = config["minute_input_pin"].clone();
        }
        v["entry_profile"] = json!("LINEAR_NETTING_CROSS");
        v["model_notional_limit"] = config["perpetual"]["margin_segments"]
            .as_array()
            .expect("validated segments")
            .last()
            .expect("nonempty segments")["upper_bound"]
            .clone();
        v["observation_capacity"] = json!(
            config["margin_observation_capacity"]
                .as_u64()
                .unwrap_or(512)
        );
    }
    v
}

pub(crate) fn fee_owner(config: &Value) -> Result<onlyalpha_fee::Manager, Error> {
    let scope = json!({"engine":config["engine"],"runtime":config["runtime"],"account":config["account"],"gateway":config["gateway"],"runtime_kind":config["runtime_kind"],"generation":config["generation"]});
    boundary(if config["schema_version"] == 5 {
        onlyalpha_fee::Manager::new_finite_cash(scope)
    } else {
        onlyalpha_fee::Manager::new(scope, 4096)
    })
}
pub(crate) fn settlement_authority(
    config: &Value,
) -> Result<onlyalpha_settlement::Authority, Error> {
    let scope = settlement_config(config);
    boundary(if config["schema_version"] == 5 {
        onlyalpha_settlement::Authority::new_finite_cash(scope)
    } else {
        onlyalpha_settlement::Authority::new(scope, 512)
    })
}
pub(crate) fn settlement_config(config: &Value) -> Value {
    let mut value = json!({"currency":config["currency"]});
    for key in [
        "engine",
        "runtime",
        "account",
        "gateway",
        "generation",
        "runtime_kind",
    ] {
        value[key] = config[key].clone();
    }
    value
}

#[cfg(test)]
#[path = "tests/payload_codec_tests.rs"]
mod payload_codec_tests;

#[cfg(test)]
#[path = "tests/position_order_view_tests.rs"]
mod position_order_view_tests;

#[cfg(test)]
#[path = "tests/prefix_read_tests.rs"]
mod prefix_read_tests;

#[cfg(test)]
#[path = "tests/components_cow_tests.rs"]
mod components_cow_tests;
