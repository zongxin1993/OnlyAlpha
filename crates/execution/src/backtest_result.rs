use crate::{Components, Store, model::*};
use onlyalpha_domain::{base::OnlyDomainModel, time::OnlyTimestamp};
use serde_json::{Value, json};
use std::{borrow::Cow, collections::BTreeSet, sync::Arc};

/// Immutable finalization of an explicitly declared Execution transcript.
/// This is not market-driver exhaustion, Runtime admission or an Evidence publication.
/// ```compile_fail
/// use onlyalpha_execution::BacktestResult;
/// let forged = BacktestResult { value: serde_json::json!({"run":{"status":"COMPLETED"}}) };
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BacktestResult {
    value: Value,
}
/// 根据给定行重算出的统计与明细。候选数据没有封存、结果指纹或结果身份。
#[derive(Debug, PartialEq, Eq)]
pub struct TranscriptDraft {
    value: Value,
}
impl TranscriptDraft {
    pub fn record(&self) -> Value {
        self.value.clone()
    }
    pub fn into_record(self) -> Value {
        self.value
    }
}
impl BacktestResult {
    pub fn into_record(self) -> Value {
        self.value
    }
    pub fn record(&self) -> Value {
        self.value.clone()
    }
    pub fn encode(&self) -> Result<Vec<u8>, Error> {
        Ok(onlyalpha_json::compact_bytes(&self.value))
    }
}
fn timestamp(v: &Value) -> Result<OnlyTimestamp, Error> {
    if onlyalpha_json::compact_len(v) > 100 {
        return Err(err("RESULT_TIME_BOUND"));
    }
    let t = OnlyTimestamp::from_record(v)?;
    if t.to_record() != *v {
        return Err(err("RESULT_TIME_NONCANONICAL"));
    }
    Ok(t)
}
fn diagnostic(code: &str, details: Value) -> Value {
    json!({"severity":"ERROR","code":code,"details":details})
}
pub(crate) fn cluster_summary(snapshot: &Value) -> Value {
    Value::Object(
        [
            "initial_capital",
            "equity",
            "net_pnl",
            "realized_pnl",
            "unrealized_pnl",
            "fees",
            "simple_return",
            "high_water_mark",
            "drawdown",
            "maximum_drawdown",
            "external_cash_flow",
            "flags",
        ]
        .into_iter()
        .map(|key| (key.into(), snapshot[key].clone()))
        .collect(),
    )
}

// 仅在收尾内部使用。还没有完整事实、成交或账户表现，不能作为结果返回。
pub(crate) struct TranscriptParts {
    header: TranscriptHeader,
    orders: TranscriptOrders,
}

pub(crate) enum TranscriptOrders {
    Record(Arc<Value>),
    Rows(Value),
}

impl TranscriptOrders {
    pub(crate) fn capture(owner: &onlyalpha_order::Manager) -> Self {
        if let Some((record, _)) = owner.cached_checkpoint_record() {
            Self::Record(record)
        } else {
            Self::Rows(owner.checkpoint_orders().0)
        }
    }

    fn rows(&self) -> &Value {
        match self {
            Self::Record(record) => &record["state"]["orders"],
            Self::Rows(rows) => rows,
        }
    }
}

pub(crate) struct TranscriptHeader {
    value: Value,
    expected: usize,
}

impl TranscriptParts {
    pub(crate) fn into_header(mut self) -> TranscriptHeader {
        // 释放订单组件后可直接移交数组，复演账户时不必留存整份订单日志。
        self.header.value["orders"] = match self.orders {
            TranscriptOrders::Record(record) => match Arc::try_unwrap(record) {
                Ok(mut owned) => owned["state"]["orders"].take(),
                Err(shared) => shared["state"]["orders"].clone(),
            },
            TranscriptOrders::Rows(rows) => rows,
        };
        self.header
    }
}

impl TranscriptHeader {
    pub(crate) fn with_counts(
        self,
        runtime_performance: Value,
        observed: usize,
        trade_count: usize,
    ) -> Value {
        let mut value = self.value;
        value["closure"] = json!({"complete":observed == self.expected,"observed":observed,"expected":self.expected});
        value["execution"]["transaction_count"] = json!(observed);
        value["execution"]["trade_count"] = json!(trade_count);
        value["runtime_performance"] = runtime_performance;
        value
    }

    pub(crate) fn assemble(
        self,
        runtime_performance: Value,
        facts: Vec<Value>,
        trades: Vec<Value>,
    ) -> TranscriptDraft {
        let mut value = self.with_counts(runtime_performance, facts.len(), trades.len());
        value["account_equity_timeline"] = value["runtime_performance"]["timeline"].clone();
        value["trades"] = Value::Array(trades);
        value["facts"] = Value::Array(facts);
        TranscriptDraft { value }
    }
}

impl Components {
    // 从已验证的配置直接生成目录。完整配置仍是指纹、交易及独立复演的唯一输入。
    pub(crate) fn transcript_scope(&self) -> Result<Cow<'_, Value>, Error> {
        let config = self.configuration();
        if config["schema_version"] != 3 || config.get("minute_input_pin").is_none() {
            return Ok(Cow::Borrowed(config));
        }
        fn replace(record: &Value, key: &str, replacement: Value) -> Result<Value, Error> {
            let fields = record
                .as_object()
                .ok_or_else(|| err("RESULT_FINITE_SCOPE"))?;
            let mut result = fields
                .iter()
                .filter(|(name, _)| name.as_str() != key)
                .map(|(name, value)| (name.clone(), value.clone()))
                .collect::<serde_json::Map<_, _>>();
            result.insert(key.into(), replacement);
            Ok(Value::Object(result))
        }
        let terms = &config["perpetual"];
        let directory = onlyalpha_domain::execution_history::verified_page_reference(
            "configuration.perpetual.source_rows",
            &terms["source_rows"],
        )
        .map_err(|_| err("RESULT_FINITE_SCOPE"))?;
        let projected = replace(terms, "source_rows", directory)?;
        Ok(Cow::Owned(replace(config, "perpetual", projected)?))
    }

    /// Caller declares the immutable input pin, exact artifact, config and complete ordered
    /// transaction-input hashes. Only the admitted Runtime driver can bind these to a Dataset
    /// and prove its market/Broker/Event drain; this library grants no such authority.
    pub fn backtest_result<S: Store>(
        &self,
        store: &S,
        manifest: &Value,
        outcome: &Value,
    ) -> Result<BacktestResult, Error> {
        if self.projection_data {
            return Err(err("RESULT_ORIGINAL_READY_REQUIRED"));
        }
        let mut value = self
            .transcript_draft(store, manifest, outcome)?
            .into_record();
        value["final_seal"] = json!({"kind":"READ_ONLY_OBSERVATION","time":manifest["final_time"],"source":value["source"]});
        let fingerprint = hash(&value);
        value["determinism_fingerprint"] = json!(fingerprint);
        value["result_fingerprint"] = json!(fingerprint);
        value["id"] = json!(format!("BTR-{}", hash(&value)));
        Ok(BacktestResult { value })
    }

    pub(crate) fn transcript_draft<S: Store>(
        &self,
        store: &S,
        manifest: &Value,
        outcome: &Value,
    ) -> Result<TranscriptDraft, Error> {
        row(
            manifest,
            &[
                "configuration",
                "kernel_artifact",
                "input_pin",
                "initial_time",
                "final_time",
                "inputs",
            ],
        )?;
        row(outcome, &["status", "reason"])?;
        if self.config["runtime_kind"] != "BACKTEST"
            || manifest["configuration"] != self.configuration_fingerprint()?
        {
            return Err(err("RESULT_CONFIGURATION"));
        }
        for f in ["configuration", "kernel_artifact", "input_pin"] {
            fp(&manifest[f])?;
        }
        let initial = timestamp(&manifest["initial_time"])?;
        let final_time = timestamp(&manifest["final_time"])?;
        if final_time < initial {
            return Err(err("RESULT_TIME_ORDER"));
        }
        let requested = text(&outcome["status"])?;
        if !matches!(
            requested,
            "COMPLETED" | "FAILED" | "CANCELLED" | "INCOMPLETE" | "UNKNOWN"
        ) {
            return Err(err("RESULT_OUTCOME"));
        }
        if requested == "COMPLETED" {
            if !outcome["reason"].is_null() {
                return Err(err("RESULT_COMPLETION_REASON"));
            }
        } else {
            text(&outcome["reason"])?;
        }
        let expected = manifest["inputs"]
            .as_array()
            .filter(|a| a.len() <= 65536)
            .ok_or_else(|| err("RESULT_MANIFEST_INPUTS"))?;
        let mut unique = BTreeSet::new();
        for v in expected {
            fp(v)?;
            if !unique.insert(text(v)?) {
                return Err(err("RESULT_DUPLICATE_INPUT"));
            }
        }
        let mut facts = Vec::new();
        let mut trades = Vec::new();
        let source = self.verified_source(store, |record| {
            let prepared = record.prepared();
            let input = prepared.input();
            if expected.get(facts.len()) != Some(&json!(hash(input))) {
                return Err(err("RESULT_INPUT_PREFIX"));
            }
            let t = timestamp(&json!({"schema_version":1,"unix_nanos":input["time"]}))?;
            if t < initial || t > final_time {
                return Err(err("RESULT_INPUT_TIME"));
            }
            let fact =
                json!({"sequence":prepared.sequence(),"transaction":prepared.id(),"input":input});
            if input["op"] == "FILL" {
                trades.push(fact.clone());
            }
            facts.push(fact);
            Ok(())
        })?;
        let complete = facts.len() == expected.len();
        if requested == "COMPLETED" && !complete {
            return Err(err("RESULT_TRANSCRIPT_INCOMPLETE"));
        }
        let reconciliation = self.reconcile(store)?.record();
        let performance = self.performance(store, &initial)?.record();
        if reconciliation["source"] != source || performance["source"] != source {
            return Err(err("RESULT_SOURCE_CHANGED"));
        }
        let runtime_performance = performance["performance"].clone();
        Ok(self
            .transcript_parts(
                manifest,
                outcome,
                &self.position.state(),
                TranscriptOrders::Record(boundary(self.order.checkpoint_record())?.0),
                source,
                reconciliation,
            )?
            .into_header()
            .assemble(runtime_performance, facts, trades))
    }

    pub(crate) fn transcript_parts(
        &self,
        manifest: &Value,
        outcome: &Value,
        position: &Value,
        orders: TranscriptOrders,
        source: Value,
        reconciliation: Value,
    ) -> Result<TranscriptParts, Error> {
        let requested = text(&outcome["status"])?;
        let expected = manifest["inputs"]
            .as_array()
            .ok_or_else(|| err("RESULT_MANIFEST_INPUTS"))?;
        let account = self.account.snapshot();
        let genesis = self.transcript_genesis()?;
        let mut diagnostics = Vec::new();
        if requested != "COMPLETED" {
            diagnostics.push(diagnostic("DRIVER_TERMINATION", outcome.clone()));
        }
        if reconciliation["status"] != "MATCHED" {
            diagnostics.push(diagnostic(
                "LEDGER_RECONCILIATION_MISMATCH",
                reconciliation["differences"].clone(),
            ));
        }
        if account["status"] != "ACTIVE"
            || exact(&account["reserved"])? != 0
            || exact(&account["reserved_margin"])? != 0
        {
            diagnostics.push(diagnostic("ACCOUNT_NOT_FINAL", account.clone()));
        }
        if !position["stale"]
            .as_object()
            .ok_or_else(|| err("RESULT_POSITION_STATE"))?
            .is_empty()
        {
            diagnostics.push(diagnostic(
                "POSITION_RECONCILIATION_REQUIRED",
                position["stale"].clone(),
            ));
        }
        let mut clusters = Vec::new();
        let mut timelines = Vec::new();
        let mut final_ledgers = Vec::new();
        for cluster in self.config["capitals"]
            .as_object()
            .expect("validated capitals")
            .keys()
        {
            let snapshot = boundary(self.ledger.snapshot(cluster))?;
            let risk = boundary(self.risk.snapshot(cluster))?;
            let open = self
                .order
                .open(cluster)
                .iter()
                .map(OnlyDomainModel::to_record)
                .collect::<Vec<_>>();
            if !open.is_empty() {
                diagnostics.push(diagnostic(
                    "UNRESOLVED_ORDER",
                    json!({"cluster":cluster,"orders":open}),
                ));
            }
            if risk["active_count"] != 0 {
                diagnostics.push(diagnostic("RISK_HOLDS_REMAIN", risk));
            }
            if !snapshot["flags"]
                .as_array()
                .ok_or_else(|| err("RESULT_LEDGER_STATE"))?
                .is_empty()
            {
                diagnostics.push(diagnostic(
                    "LEDGER_RECONCILIATION_REQUIRED",
                    snapshot.clone(),
                ));
            }
            let mut timeline = vec![
                json!({"timeline_sequence":0,"source":"LEDGER_CREATED","time":manifest["initial_time"],"snapshot":boundary(genesis.ledger.snapshot(cluster))?}),
            ];
            for point in self.ledger.equity_occurrences() {
                if point["cluster"] == *cluster {
                    timeline.push(json!({"timeline_sequence":timeline.len(),"source":"LEDGER_OCCURRENCE","point":point}));
                }
            }
            let summary = cluster_summary(&snapshot);
            clusters.push(json!({"cluster":cluster,"revision":self.config["profiles"][cluster]["revision"],"cluster_performance":{"authority":"STRATEGY_LEDGER","summary":summary},"final_ledger":snapshot}));
            let mut series = json!({"cluster":cluster});
            series["points"] = Value::Array(timeline);
            timelines.push(series);
            final_ledgers.push(snapshot);
        }
        let blocked = diagnostics
            .iter()
            .any(|d| d["code"] != "DRIVER_TERMINATION");
        let status =
            if reconciliation["status"] == "MISMATCHED" || (requested == "COMPLETED" && blocked) {
                "FAILED"
            } else if requested == "UNKNOWN" {
                "INCOMPLETE"
            } else {
                requested
            };
        let mut value = json!({"schema_version":1,"semantic_version":"BACKTEST_RESULT@1","completion_scope":"EXECUTION_TRANSCRIPT","manifest":manifest,
            "run":{"status":status,"requested_outcome":outcome,"initial_time":manifest["initial_time"],"final_time":manifest["final_time"]},
            "execution":{"order_count":orders.rows().as_array().ok_or_else(||err("RESULT_ORDER_STATE"))?.len()}});
        value["scope"] = self.transcript_scope()?.into_owned();
        value["final_account"] = account;
        value["final_positions"] = position["accounts"].clone();
        value["final_allocations"] = position["allocations"].clone();
        value["final_ledgers"] = Value::Array(final_ledgers);
        value["cluster_results"] = Value::Array(clusters);
        value["cluster_equity_timelines"] = Value::Array(timelines);
        value["diagnostics"] = Value::Array(diagnostics);
        value["source"] = source;
        value["reconciliation"] = reconciliation;
        Ok(TranscriptParts {
            header: TranscriptHeader {
                value,
                expected: expected.len(),
            },
            orders,
        })
    }
}
