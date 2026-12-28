use crate::model::*;
use num_bigint::BigInt;
use onlyalpha_domain::{
    base::OnlyDomainModel,
    enums::OnlyOrderStatus as Status,
    execution::{
        OnlyCancelOrderRequest, OnlyOrderFailure, OnlyOrderFill, OnlyOrderRejection,
        OnlyOrderRequest, OnlyOrderSnapshot, OnlyOrderSnapshotInput,
    },
    execution_history::{CommandJournal, ExecutionHistory, HistoryError, ReceiptIndex},
    fee::{OnlyOrderFeeEstimate, OnlyOrderFeePolicyBinding, OnlyOrderFundingPlan},
    identifiers::{
        OnlyAccountId, OnlyClientOrderId, OnlyClusterId, OnlyEngineId, OnlyIdentifier, OnlyOrderId,
        OnlyRuntimeId, OnlyVenueOrderId,
    },
    numeric::{only_add, only_multiply},
    value::OnlyQuantity,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

fn history_error(error: HistoryError) -> Error {
    Error(format!("ORDER_HISTORY_{error:?}"))
}

#[derive(Clone, Debug)]
pub(crate) struct Entity {
    pub snapshot: OnlyOrderSnapshot,
    pub creation: Value,
    pub outcome: String,
    pub spot_fee_budget: Option<String>,
}

// 页只用于候选共享。订单号按原字典序检索，创建次序与页边界无关。
const ORDERS_PER_PAGE: usize = 64;
type OrderPage = Arc<Vec<Arc<Entity>>>;

#[derive(Clone, Debug)]
pub struct Manager {
    pub(crate) config: Value,
    pub(crate) orders: ReceiptIndex<String, usize>,
    creation: Vec<OrderPage>,
    active: BTreeMap<u64, String>,
    clients: ReceiptIndex<String, (u64, String)>,
    issued: u64,
    requests: ReceiptIndex<String>,
    cancels: BTreeMap<String, Value>,
    receipts: ReceiptIndex<(String, String)>,
    venues: ReceiptIndex<(String, String)>,
    pub(crate) journal: CommandJournal,
    journal_bytes: usize,
    pub(crate) sequence: u64,
    // Pure canonical representation of this state, never source or Ready proof.
    pub(crate) checkpoint_cache: Arc<OnceLock<crate::recovery::CachedCheckpoint>>,
}
impl Manager {
    #[cfg(test)]
    pub(crate) fn assert_shared_receipt_prefix(&self, candidate: &Self) {
        assert!(!self.receipts.is_empty());
        for (key, original) in self.receipts.iter() {
            assert!(std::ptr::eq(original, candidate.receipts.get(key).unwrap()));
        }
    }

    /// 两类订单日志都按单条完整命令的紧凑 JSON 字节数检查此上限。
    pub const MAX_COMMAND_BYTES: usize = crate::model::MAX_COMMAND_BYTES;

    /// 按入账顺序借用命令原文，不构造检查点或复制历史。
    pub fn recorded_commands(&self) -> impl Iterator<Item = &Value> {
        self.journal.iter().map(Arc::as_ref)
    }

    /// 由有限现金或冻结分钟回放装配方显式选择。原始 Order 记录不决定准入方式。
    pub fn new_finite_cash(config: Value) -> Result<Self, Error> {
        let mut owner = Self::new(config)?;
        owner.journal = CommandJournal::Segmented(ExecutionHistory::new("ORDER", &owner.config));
        Ok(owner)
    }

    pub fn new(config: Value) -> Result<Self, Error> {
        let r = row(
            &config,
            &["engine_id", "runtime_id", "gateway_id", "generation"],
        )?;
        OnlyEngineId::new(text(r, "engine_id")?)?;
        OnlyRuntimeId::new(text(r, "runtime_id")?)?;
        OnlyIdentifier::new(text(r, "gateway_id")?)?;
        for key in ["engine_id", "runtime_id", "gateway_id"] {
            if OnlyIdentifier::new(text(r, key)?)?.value() != text(r, key)? {
                return Err(err("ORDER_NONCANONICAL_CONFIG_ID"));
            }
        }
        fingerprint(text(r, "generation")?)?;
        Ok(Self {
            config,
            orders: ReceiptIndex::default(),
            creation: Vec::new(),
            active: BTreeMap::new(),
            clients: ReceiptIndex::default(),
            issued: 0,
            requests: ReceiptIndex::default(),
            cancels: BTreeMap::new(),
            receipts: ReceiptIndex::default(),
            venues: ReceiptIndex::default(),
            journal: CommandJournal::Continuous(Vec::new()),
            journal_bytes: 2,
            sequence: 0,
            checkpoint_cache: Arc::default(),
        })
    }
    fn at(&self, index: usize) -> &Entity {
        &self.creation[index / ORDERS_PER_PAGE][index % ORDERS_PER_PAGE]
    }

    fn created(&self) -> impl DoubleEndedIterator<Item = &Entity> {
        self.creation
            .iter()
            .flat_map(|page| page.iter().map(Arc::as_ref))
    }

    // 创建和更新都先在独立页上构造结果。日志提交失败时丢弃该页。
    fn candidate_page(&self, index: usize, entity: Entity) -> Result<OrderPage, Error> {
        let mut page = Vec::new();
        page.try_reserve_exact(ORDERS_PER_PAGE)
            .map_err(|_| history_error(HistoryError::Allocation))?;
        if let Some(old) = self.creation.get(index / ORDERS_PER_PAGE) {
            page.extend(old.iter().cloned());
        }
        if index == self.orders.len() {
            page.push(Arc::new(entity));
        } else {
            page[index % ORDERS_PER_PAGE] = Arc::new(entity);
        }
        Ok(Arc::new(page))
    }

    fn locate(&self, cluster: &str, order: &str) -> Result<(usize, &Entity), Error> {
        let index = *self
            .orders
            .get(order)
            .ok_or_else(|| err("ORDER_NOT_FOUND"))?;
        let entity = self.at(index);
        if entity.snapshot.cluster_id().value() != cluster {
            return Err(err("ORDER_SCOPE_MISMATCH"));
        }
        Ok((index, entity))
    }

    pub fn get(&self, cluster: &str, order: &str) -> Result<OnlyOrderSnapshot, Error> {
        Ok(self.locate(cluster, order)?.1.snapshot.clone())
    }
    /// Complete immutable current owner inventory, including terminal Orders.
    /// This is data only; the caller retains its owning source/authority checks.
    pub fn snapshots(&self) -> impl Iterator<Item = &OnlyOrderSnapshot> {
        self.orders
            .iter()
            .map(|(_, &index)| &self.at(index).snapshot)
    }
    pub fn submission(&self, cluster: &str, order: &str) -> Result<&str, Error> {
        Ok(&self.locate(cluster, order)?.1.outcome)
    }
    pub fn open(&self, cluster: &str) -> Vec<OnlyOrderSnapshot> {
        self.active
            .values()
            .filter_map(|id| self.orders.get(id).map(|&index| self.at(index)))
            .filter(|e| e.snapshot.cluster_id().value() == cluster && is_open(*e.snapshot.status()))
            .map(|e| e.snapshot.clone())
            .collect()
    }
    pub fn recent(&self, cluster: &str, limit: usize) -> Result<Vec<OnlyOrderSnapshot>, Error> {
        if limit == 0 || limit > MAX_ORDERS {
            return Err(err("ORDER_QUERY_BOUND"));
        }
        Ok(self
            .created()
            .rev()
            .filter(|e| e.snapshot.cluster_id().value() == cluster)
            .take(limit)
            .map(|e| e.snapshot.clone())
            .collect())
    }
    pub fn find_by_client(
        &self,
        cluster: &str,
        client: &str,
    ) -> Result<Option<OnlyOrderSnapshot>, Error> {
        match self.clients.get(client) {
            Some((_, id)) => self.get(cluster, id).map(Some),
            None => Ok(None),
        }
    }
    pub fn executable_remaining(&self, cluster: &str, order: &str) -> Result<OnlyQuantity, Error> {
        let s = self.get(cluster, order)?;
        if is_open(*s.status()) {
            s.remaining_quantity()
                .clone()
                .ok_or_else(|| err("ORDER_QUOTE_BUDGET_HAS_NO_BASE_REMAINDER"))
        } else {
            Ok(OnlyQuantity::new(
                "0".parse()?,
                s.fill_quantity_precision(),
            )?)
        }
    }
    pub fn apply(&mut self, value: &Value) -> Result<Outcome, Error> {
        let size = onlyalpha_json::compact_len(value);
        if size > Self::MAX_COMMAND_BYTES {
            return Err(err("ORDER_COMMAND_BOUND"));
        }
        let object = value
            .as_object()
            .ok_or_else(|| err("ORDER_RECORD_REQUIRED"))?;
        let op = text(object, "op")?;
        if op == "CREATE" {
            return self.create_order(value, size);
        }
        let extra: &[&str] = match op {
            "FEE" => &["contract"],
            "SPOT_FEE" => &["budget_fingerprint"],
            "BEGIN_SUBMIT" | "RECONCILE" => &[],
            "SUBMIT_RESULT" => &["outcome"],
            "CANCEL" => &["request"],
            "FAIL" => &["failure"],
            "ACCEPT" => &[
                "runtime_id",
                "gateway_id",
                "generation",
                "account_id",
                "event_at",
                "event_id",
                "sequence",
                "venue_order_id",
            ],
            "FILL" => &[
                "runtime_id",
                "gateway_id",
                "generation",
                "account_id",
                "event_at",
                "event_id",
                "sequence",
                "fill",
            ],
            "CANCELLED" | "EXPIRED" | "FILLED" => &[
                "runtime_id",
                "gateway_id",
                "generation",
                "account_id",
                "event_at",
                "event_id",
                "sequence",
            ],
            "REJECTED" => &[
                "runtime_id",
                "gateway_id",
                "generation",
                "account_id",
                "event_at",
                "event_id",
                "sequence",
                "rejection",
            ],
            "FAILED" => &[
                "runtime_id",
                "gateway_id",
                "generation",
                "account_id",
                "event_at",
                "event_id",
                "sequence",
                "failure",
            ],
            _ => return Err(err("ORDER_OPERATION_UNKNOWN")),
        };
        let mut fields = vec!["op", "cluster_id", "order_id", "at"];
        fields.extend(extra);
        let r = row(value, &fields)?;
        let cluster = text(r, "cluster_id")?;
        let id = text(r, "order_id")?;
        let (index, current) = self.locate(cluster, id)?;
        let at = time(r, "at")?;
        let mut entity = current.clone();
        let before = &current.snapshot;
        let mut s = before.input();
        let mut receipt_keys = Vec::new();
        let mut external_fingerprint = None;
        let mut venue = None;
        let mut cancel_identity = None;
        let external = matches!(
            op,
            "ACCEPT" | "FILL" | "CANCELLED" | "REJECTED" | "EXPIRED" | "FILLED" | "FAILED"
        );
        let mut external_sequence = None;
        let unchanged = |result| Ok(Outcome::unchanged(result, Some(before.clone())));
        if external {
            for key in ["runtime_id", "gateway_id", "generation"] {
                if r[key] != self.config[key] {
                    return Err(err("ORDER_EXTERNAL_CONTEXT_MISMATCH"));
                }
            }
            if text(r, "account_id")? != s.account_id.value() {
                return Err(err("ORDER_ACCOUNT_SCOPE_MISMATCH"));
            }
            let event_time = time(r, "event_at")?;
            if at < event_time || event_time < s.created_at {
                return Err(err("ORDER_EXTERNAL_TIME_INVALID"));
            }
            let event = text(r, "event_id")?;
            if OnlyIdentifier::new(event)?.value() != event {
                return Err(err("ORDER_NONCANONICAL_EVENT_ID"));
            }
            if !r["sequence"].is_null() {
                let seq = integer(&r["sequence"])?;
                if seq < BigInt::from(0) {
                    return Err(err("ORDER_SEQUENCE_INVALID"));
                }
                external_sequence = Some(seq);
            }
            receipt_keys.push((s.account_id.to_string(), format!("EVENT:{event}")));
            if op == "ACCEPT" {
                venue = Some(OnlyVenueOrderId::new(text(r, "venue_order_id")?)?);
            }
            if op == "FILL" {
                let f = OnlyOrderFill::from_record(&r["fill"])?;
                if f.to_record() != r["fill"]
                    || f.order_id() != &s.order_id
                    || f.ts_event() != &event_time
                    || f.ts_init() != &at
                    || f.external_sequence() != &external_sequence
                    || f.external_event_id().as_deref() != Some(event)
                {
                    return Err(err("ORDER_FILL_ENVELOPE_MISMATCH"));
                }
                decimal_bound(f.price().value())?;
                decimal_bound(f.quantity().value())?;
                venue = f.venue_order_id().clone();
                receipt_keys.push((s.account_id.to_string(), format!("TRADE:{}", f.trade_id())));
                if let Some(t) = f.venue_trade_id() {
                    receipt_keys.push((s.account_id.to_string(), format!("VENUE_TRADE:{t}")));
                }
            }
            let fp = hash(value);
            let mut matched = false;
            for key in &receipt_keys {
                if let Some(old) = self.receipts.get(key) {
                    if old != &fp {
                        return unchanged(ApplyResult::Conflict);
                    }
                    matched = true;
                }
            }
            if matched {
                return unchanged(ApplyResult::Duplicate);
            }
            external_fingerprint = Some(fp);
            if let Some(v) = &venue
                && (s.venue_order_id.as_ref().is_some_and(|old| old != v)
                    || self
                        .venues
                        .get(&(s.account_id.to_string(), v.to_string()))
                        .is_some_and(|owner| owner != id))
            {
                return unchanged(ApplyResult::Conflict);
            }
            if let (Some(previous), Some(incoming)) =
                (&s.last_external_sequence, &external_sequence)
            {
                if incoming < previous {
                    return unchanged(ApplyResult::Stale);
                }
                if incoming == previous {
                    return unchanged(ApplyResult::Conflict);
                }
            }
            if matches!(entity.outcome.as_str(), "NOT_DISPATCHED" | "SUPPRESSED") {
                return unchanged(ApplyResult::Invalid);
            }
        }
        match op {
            "FEE" => {
                let c = row(&r["contract"], &["binding", "estimate", "funding"])?;
                fee_amount_bounds(&r["contract"])?;
                let binding = OnlyOrderFeePolicyBinding::from_record(&c["binding"])?;
                let estimate = OnlyOrderFeeEstimate::from_record(&c["estimate"])?;
                let funding = OnlyOrderFundingPlan::from_record(&c["funding"])?;
                if s.status != Status::Created
                    || entity.outcome != "NOT_DISPATCHED"
                    || entity.spot_fee_budget.is_some()
                {
                    return unchanged(ApplyResult::Invalid);
                }
                if s.fee_policy_binding.is_some() {
                    return unchanged(
                        if s.fee_policy_binding.as_ref() == Some(&binding)
                            && s.fee_estimate.as_ref() == Some(&estimate)
                            && s.funding_plan.as_ref() == Some(&funding)
                        {
                            ApplyResult::Duplicate
                        } else {
                            ApplyResult::Conflict
                        },
                    );
                }
                if binding.bound_at() < &s.created_at || binding.bound_at() > &at {
                    return Err(err("ORDER_FEE_TIME_INVALID"));
                }
                s.fee_policy_binding = Some(binding);
                s.fee_estimate = Some(estimate);
                s.funding_plan = Some(funding);
            }
            "SPOT_FEE" => {
                let budget = text(r, "budget_fingerprint")?;
                fingerprint(budget)?;
                if let Some(bound) = &entity.spot_fee_budget {
                    return unchanged(if bound == budget {
                        ApplyResult::Duplicate
                    } else {
                        ApplyResult::Conflict
                    });
                }
                if s.status != Status::Created
                    || entity.outcome != "NOT_DISPATCHED"
                    || s.fee_policy_binding.is_some()
                {
                    return unchanged(ApplyResult::Invalid);
                }
                entity.spot_fee_budget = Some(budget.into());
            }
            "BEGIN_SUBMIT" => {
                if s.status != Status::Created
                    || entity.outcome != "NOT_DISPATCHED"
                    || (s.fee_policy_binding.is_none() && entity.spot_fee_budget.is_none())
                {
                    return unchanged(ApplyResult::Invalid);
                }
                if s.expire_time.as_ref().is_some_and(|t| t <= &at) {
                    return unchanged(ApplyResult::Invalid);
                }
                s.status = Status::Submitted;
                s.submitted_at = Some(at.clone());
                entity.outcome = "DISPATCHING".into();
            }
            "SUBMIT_RESULT" => {
                let next = text(r, "outcome")?;
                if !matches!(next, "KNOWN_RESULT" | "UNKNOWN" | "SUPPRESSED") {
                    return Err(err("ORDER_SUBMIT_OUTCOME_INVALID"));
                }
                if next == entity.outcome {
                    return unchanged(ApplyResult::Duplicate);
                }
                if !(entity.outcome == "DISPATCHING" && matches!(next, "KNOWN_RESULT" | "UNKNOWN")
                    || entity.outcome == "NOT_DISPATCHED" && next == "SUPPRESSED")
                {
                    return unchanged(ApplyResult::Invalid);
                }
                entity.outcome = next.into();
                if next == "SUPPRESSED" {
                    s.status = Status::Failed;
                    s.failed_at = Some(at.clone());
                    s.failure = Some(OnlyOrderFailure::from_record(
                        &json!({"schema_version":1,"code":"SUBMISSION_SUPPRESSED","message":"explicitly not dispatched"}),
                    )?);
                }
            }
            "RECONCILE" => {
                if entity.outcome == "RECONCILING" {
                    return unchanged(ApplyResult::Duplicate);
                }
                if entity.outcome != "UNKNOWN" {
                    return unchanged(ApplyResult::Invalid);
                }
                entity.outcome = "RECONCILING".into();
            }
            "CANCEL" => {
                let request = OnlyCancelOrderRequest::from_record(&r["request"])?;
                if request.to_record() != r["request"] || request.order_id() != &s.order_id {
                    return Err(err("ORDER_CANCEL_SCOPE_MISMATCH"));
                }
                let identity = json!({"cluster_id":cluster,"request":request.to_record()});
                if let Some(previous) = self.cancels.get(request.request_id().value()) {
                    return unchanged(if previous == &identity {
                        ApplyResult::Duplicate
                    } else {
                        ApplyResult::Conflict
                    });
                }
                if s.status == Status::PendingCancel {
                    // Pending state proves the original request, not this unseen request's occurrence.
                    return unchanged(ApplyResult::Invalid);
                }
                if !matches!(
                    s.status,
                    Status::Submitted | Status::Accepted | Status::PartiallyFilled
                ) {
                    return unchanged(ApplyResult::Invalid);
                }
                s.status = Status::PendingCancel;
                s.cancel_requested_at = Some(at.clone());
                cancel_identity = Some((request.request_id().to_string(), identity));
            }
            "FAIL" => {
                let failure = OnlyOrderFailure::from_record(&r["failure"])?;
                if s.status != Status::Created || entity.outcome != "NOT_DISPATCHED" {
                    return unchanged(ApplyResult::Invalid);
                }
                s.status = Status::Failed;
                s.failed_at = Some(at.clone());
                s.failure = Some(failure);
                entity.outcome = "SUPPRESSED".into();
            }
            "ACCEPT" => {
                if !matches!(
                    s.status,
                    Status::Submitted
                        | Status::Accepted
                        | Status::PartiallyFilled
                        | Status::PendingCancel
                        | Status::Filled
                        | Status::Cancelled
                ) {
                    return unchanged(ApplyResult::Invalid);
                }
                if s.status != Status::Submitted && s.venue_order_id == venue {
                    return unchanged(ApplyResult::Duplicate);
                }
                if s.status == Status::Submitted {
                    s.status = Status::Accepted;
                    s.accepted_at = Some(at.clone());
                }
            }
            "FILL" => {
                if !matches!(
                    s.status,
                    Status::Submitted
                        | Status::Accepted
                        | Status::PartiallyFilled
                        | Status::PendingCancel
                ) {
                    return unchanged(ApplyResult::Invalid);
                }
                let f = OnlyOrderFill::from_record(&r["fill"])?;
                if f.quantity().precision() != before.fill_quantity_precision() {
                    return unchanged(ApplyResult::Invalid);
                }
                let filled = s.filled_quantity.checked_add(f.quantity())?;
                if s.quantity
                    .as_ref()
                    .is_some_and(|quantity| filled.value() > quantity.value())
                {
                    return unchanged(ApplyResult::Invalid);
                }
                let total = only_add(
                    &s.cumulative_price_quantity,
                    &only_multiply(f.price().value(), f.quantity().value())?,
                )?;
                decimal_bound(&total)?;
                if s.quote_budget
                    .as_ref()
                    .is_some_and(|budget| &total > budget.amount())
                {
                    return unchanged(ApplyResult::Invalid);
                }
                s.remaining_quantity = s
                    .quantity
                    .as_ref()
                    .map(|quantity| quantity.checked_subtract(&filled))
                    .transpose()?;
                let complete = s
                    .remaining_quantity
                    .as_ref()
                    .is_some_and(|q| q.value().is_zero())
                    || s.quote_budget
                        .as_ref()
                        .is_some_and(|budget| &total == budget.amount());
                let precision = f
                    .price()
                    .precision()
                    .max(s.price.as_ref().map_or(0, |p| p.precision()))
                    .max(s.average_fill_price.as_ref().map_or(0, |p| p.precision()));
                s.average_fill_price = Some(average(&total, filled.value(), precision)?);
                s.cumulative_price_quantity = total;
                s.filled_quantity = filled;
                s.fill_count += 1;
                s.last_trade_id = Some(f.trade_id().clone());
                if complete {
                    s.status = Status::Filled;
                    s.filled_at = Some(time(r, "event_at")?);
                } else if s.status != Status::PendingCancel {
                    s.status = Status::PartiallyFilled;
                }
            }
            "CANCELLED" | "REJECTED" | "EXPIRED" | "FILLED" | "FAILED" => {
                let target = match op {
                    "CANCELLED" => Status::Cancelled,
                    "REJECTED" => Status::Rejected,
                    "EXPIRED" => Status::Expired,
                    "FILLED" => Status::Filled,
                    _ => Status::Failed,
                };
                // Parse payload even for terminal/no-op observations; malformed proof cannot certify a duplicate.
                let rejection = if op == "REJECTED" {
                    Some(OnlyOrderRejection::from_record(&r["rejection"])?)
                } else {
                    None
                };
                let failure = if op == "FAILED" {
                    Some(OnlyOrderFailure::from_record(&r["failure"])?)
                } else {
                    None
                };
                if s.status == target {
                    return unchanged(
                        if (op == "REJECTED" && s.rejection != rejection)
                            || (op == "FAILED" && s.failure != failure)
                        {
                            ApplyResult::Conflict
                        } else {
                            ApplyResult::Duplicate
                        },
                    );
                }
                if !matches!(
                    s.status,
                    Status::Submitted
                        | Status::Accepted
                        | Status::PartiallyFilled
                        | Status::PendingCancel
                ) || (op == "EXPIRED"
                    && s.status == Status::Submitted
                    && s.quote_budget.is_none())
                    || (op == "FILLED"
                        && (s.quote_budget.is_none() || s.filled_quantity.value().is_zero()))
                {
                    return unchanged(ApplyResult::Invalid);
                }
                s.status = target;
                match target {
                    Status::Cancelled => s.cancelled_at = Some(at.clone()),
                    Status::Rejected => {
                        s.rejected_at = Some(at.clone());
                        s.rejection = rejection;
                    }
                    Status::Expired => s.expired_at = Some(at.clone()),
                    Status::Filled => s.filled_at = Some(time(r, "event_at")?),
                    Status::Failed => {
                        s.failed_at = Some(at.clone());
                        s.failure = failure;
                    }
                    _ => unreachable!(),
                }
            }
            _ => return Err(err("ORDER_OPERATION_UNKNOWN")),
        }
        if !external && at < s.updated_at {
            return unchanged(ApplyResult::Stale);
        }
        if let Some(v) = &venue {
            s.venue_order_id = Some(v.clone());
        }
        if external {
            if external_sequence.is_some() {
                s.last_external_sequence = external_sequence;
            }
            entity.outcome = "RESOLVED".into();
        }
        s.updated_at = s.updated_at.max(at);
        s.version += 1;
        entity.snapshot = OnlyOrderSnapshot::new(s)?;
        let fingerprint = external_fingerprint.unwrap_or_else(|| hash(value));
        let result = self.prepare_result(op, &entity, value, size, &fingerprint)?;
        let &(ordinal, _) = self
            .clients
            .get(entity.snapshot.client_order_id().value())
            .ok_or_else(|| history_error(HistoryError::InvalidRecord))?;
        // 事件、成交、场所成交和场所订单必须同时生效。先在私有页上完成全部可失败的绑定。
        let indexes = if external {
            let mut receipts = self.receipts.clone();
            for key in receipt_keys {
                receipts
                    .bind(key, fingerprint.clone())
                    .map_err(history_error)?;
            }
            let mut venues = self.venues.clone();
            if let Some(v) = venue {
                let key = (entity.snapshot.account_id().to_string(), v.to_string());
                venues.bind(key, id.into()).map_err(history_error)?;
            }
            Some((receipts, venues))
        } else {
            None
        };
        let page = self.candidate_page(index, entity)?;
        self.commit(value, size)?;
        if let Some((receipts, venues)) = indexes {
            self.receipts = receipts;
            self.venues = venues;
        }
        self.creation[index / ORDERS_PER_PAGE] = page;
        if !is_open(*self.at(index).snapshot.status()) {
            self.active.remove(&ordinal);
        }
        if let Some((key, identity)) = cancel_identity {
            self.cancels.insert(key, identity);
        }
        Ok(result)
    }
    fn capacity(&self, size: usize, snapshot: &Value, increasing: bool) -> Result<(), Error> {
        if (increasing
            && !self.journal.is_segmented()
            && (self.journal.len() >= MAX_JOURNAL
                || self.journal_bytes + size + 1 > MAX_JOURNAL_BYTES
                || self.checkpoint_len() + size > MAX_CHECKPOINT))
            || onlyalpha_json::compact_len(snapshot) > 65536
        {
            return Err(err("ORDER_CAPACITY_EXHAUSTED"));
        }
        Ok(())
    }
    fn commit(&mut self, value: &Value, size: usize) -> Result<(), Error> {
        let sequence = self
            .sequence
            .checked_add(1)
            .ok_or_else(|| err("ORDER_SEQUENCE_EXHAUSTED"))?;
        let bytes = self
            .journal_bytes
            .checked_add(size + 1)
            .ok_or_else(|| err("ORDER_JOURNAL_OVERFLOW"))?;
        self.journal
            .try_push(Arc::new(value.clone()), None, sequence)
            .map_err(history_error)?;
        self.checkpoint_cache = Arc::default();
        self.journal_bytes = bytes;
        self.sequence = sequence;
        Ok(())
    }
    fn prepare_result(
        &self,
        op: &str,
        entity: &Entity,
        input: &Value,
        size: usize,
        fingerprint: &str,
    ) -> Result<Outcome, Error> {
        // 容量计量与事实使用同一份规范快照。创建和更新保留各自的拒绝顺序。
        let record = entity.snapshot.to_record();
        if op == "CREATE" {
            let increasing = input["request"]["execution_intent"]["position_effect"] != "CLOSE";
            self.capacity(size, &record, increasing)?;
        }
        let seq = self
            .sequence
            .checked_add(1)
            .ok_or_else(|| err("ORDER_SEQUENCE_EXHAUSTED"))?;
        let mut fact = json!({
            "schema_version":1, "sequence":seq, "op":op, "config":self.config,
            "input_fingerprint":fingerprint, "cause":entity.creation["cause"],
            "submission_outcome":entity.outcome, "snapshot":null,
        });
        if op != "CREATE" {
            self.capacity(size, &record, false)?;
        }
        fact["snapshot"] = record;
        Ok(Outcome {
            result: ApplyResult::Applied,
            snapshot: Some(entity.snapshot.clone()),
            fact: Some(fact),
        })
    }
    fn create_order(&mut self, value: &Value, size: usize) -> Result<Outcome, Error> {
        let r = row(
            value,
            &["op", "cluster_id", "account_id", "request", "cause", "at"],
        )?;
        let cluster = OnlyClusterId::new(text(r, "cluster_id")?)?;
        let account = OnlyAccountId::new(text(r, "account_id")?)?;
        fingerprint(text(r, "cause")?)?;
        if cluster.value() != text(r, "cluster_id")? || account.value() != text(r, "account_id")? {
            return Err(err("ORDER_NONCANONICAL_SCOPE_ID"));
        }
        let request = OnlyOrderRequest::from_record(&r["request"])?;
        if request.to_record() != r["request"]
            || request.account_id().as_ref().is_some_and(|a| a != &account)
        {
            return Err(err("ORDER_REQUEST_SCOPE_OR_RECORD_INVALID"));
        }
        if let Some(quantity) = request.quantity() {
            decimal_bound(quantity.value())?;
        }
        if let Some(budget) = request.quote_budget() {
            decimal_bound(budget.amount())?;
        }
        if let Some(price) = request.price() {
            decimal_bound(price.value())?;
        }
        let at = time(r, "at")?;
        let mut identity = value.clone();
        identity
            .as_object_mut()
            .ok_or_else(|| err("ORDER_RECORD_REQUIRED"))?
            .remove("at");
        if let Some(id) = self.requests.get(request.request_id().value()) {
            let index = self
                .orders
                .get(id)
                .ok_or_else(|| history_error(HistoryError::InvalidRecord))?;
            let entity = self.at(*index);
            return Ok(Outcome::unchanged(
                if entity.creation == identity {
                    ApplyResult::Duplicate
                } else {
                    ApplyResult::Conflict
                },
                Some(entity.snapshot.clone()),
            ));
        }
        if request
            .expire_time()
            .as_ref()
            .is_some_and(|expiry| expiry <= &at)
        {
            return Err(err("ORDER_EXPIRY_INVALID"));
        }
        if !self.journal.is_segmented()
            && self.orders.len() >= MAX_ORDERS
            && r["request"]["execution_intent"]["position_effect"] != "CLOSE"
        {
            return Err(err("ORDER_CAPACITY_EXHAUSTED"));
        }
        let runtime = OnlyRuntimeId::new(
            self.config["runtime_id"]
                .as_str()
                .ok_or_else(|| err("ORDER_CONFIG_INVALID"))?,
        )?;
        let next = self
            .issued
            .checked_add(1)
            .ok_or_else(|| err("ORDER_SEQUENCE_EXHAUSTED"))?;
        let order = OnlyOrderId::new(&format!("{runtime}-ORDER-{next:06}"))?;
        let client = OnlyClientOrderId::new(&format!("{runtime}-CLIENT-{next:06}"))?;
        let q = OnlyQuantity::new("0".parse()?, request.fill_quantity_precision())?;
        let s = OnlyOrderSnapshot::new(OnlyOrderSnapshotInput {
            order_id: order.clone(),
            request_id: request.request_id().clone(),
            client_order_id: client,
            venue_order_id: None,
            runtime_id: runtime,
            cluster_id: cluster,
            account_id: account,
            instrument_id: request.instrument_id().clone(),
            side: *request.side(),
            offset: *request.offset(),
            order_type: *request.order_type(),
            time_in_force: *request.time_in_force(),
            quantity: request.quantity().clone(),
            quote_budget: request.quote_budget().clone(),
            base_quantity_precision: *request.base_quantity_precision(),
            price: request.price().clone(),
            stop_price: request.stop_price().clone(),
            expire_time: request.expire_time().clone(),
            status: Status::Created,
            filled_quantity: q,
            remaining_quantity: request.quantity().clone(),
            average_fill_price: None,
            created_at: at.clone(),
            updated_at: at,
            submitted_at: None,
            accepted_at: None,
            cancel_requested_at: None,
            cancelled_at: None,
            filled_at: None,
            rejected_at: None,
            expired_at: None,
            failed_at: None,
            version: BigInt::from(1),
            last_external_sequence: None,
            rejection: None,
            failure: None,
            tags: request.tags().clone(),
            metadata: request.metadata().clone(),
            fill_count: BigInt::from(0),
            cumulative_price_quantity: "0".parse()?,
            last_trade_id: None,
            historical_fill_identity_missing: false,
            fee_policy_binding: None,
            fee_estimate: None,
            funding_plan: None,
            execution_intent: request.execution_intent().clone(),
        })?;
        let entity = Entity {
            snapshot: s,
            creation: identity,
            outcome: "NOT_DISPATCHED".into(),
            spot_fee_budget: None,
        };
        let result = self.prepare_result("CREATE", &entity, value, size, &hash(value))?;
        let mut clients = self.clients.clone();
        let mut requests = self.requests.clone();
        clients
            .bind(
                entity.snapshot.client_order_id().to_string(),
                (next, order.to_string()),
            )
            .map_err(history_error)?;
        requests
            .bind(request.request_id().to_string(), order.to_string())
            .map_err(history_error)?;
        let index = self.orders.len();
        let mut orders = self.orders.clone();
        orders
            .bind(order.to_string(), index)
            .map_err(history_error)?;
        let page = self.candidate_page(index, entity)?;
        let page_index = index / ORDERS_PER_PAGE;
        if page_index == self.creation.len() {
            self.creation
                .try_reserve(1)
                .map_err(|_| history_error(HistoryError::Allocation))?;
        }
        self.commit(value, size)?;
        self.clients = clients;
        self.requests = requests;
        self.issued = next;
        self.active.insert(next, order.to_string());
        self.orders = orders;
        if page_index == self.creation.len() {
            self.creation.push(page);
        } else {
            self.creation[page_index] = page;
        }
        Ok(result)
    }
    pub(crate) fn state_record(&self) -> Value {
        let orders = self
            .created()
            .map(|e| {
                let mut record = json!({"submission":e.outcome});
                record["snapshot"] = e.snapshot.to_record();
                record["creation"] = e.creation.clone();
                if let Some(budget) = &e.spot_fee_budget {
                    record["spot_fee_budget"] = json!(budget);
                }
                record
            })
            .collect::<Vec<_>>();
        let mut state = json!({"sequence":self.sequence,"cancels":self.cancels});
        state["receipts"] = Value::Array(
            self.receipts
                .iter()
                .map(|((account, id), fp)| json!([account, id, fp]))
                .collect(),
        );
        state["venues"] = Value::Array(
            self.venues
                .iter()
                .map(|((account, venue), id)| json!([account, venue, id]))
                .collect(),
        );
        state["orders"] = Value::Array(orders);
        state
    }
}
fn is_open(status: Status) -> bool {
    matches!(
        status,
        Status::Created
            | Status::Submitted
            | Status::Accepted
            | Status::PartiallyFilled
            | Status::PendingCancel
    )
}
